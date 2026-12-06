use crate::{process, workspace::Workspace};
use anyhow::{Result, bail};
use similar::{ChangeTag, TextDiff};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub struct Change {
    pub path: PathBuf,
    pub index: char,
    pub worktree: char,
}

impl Change {
    pub fn staged(&self) -> bool {
        self.index != ' ' && self.index != '?'
    }
    pub fn unstaged(&self) -> bool {
        self.worktree != ' '
    }
}

#[derive(Default)]
pub struct Status {
    pub branch: String,
    pub changes: Vec<Change>,
    pub branches: Vec<String>,
    pub repository: bool,
}

pub type Diff = Vec<(ChangeTag, String)>;

fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(["-c", "core.fsmonitor=false", "--no-pager"]);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_EXTERNAL_DIFF",
    ] {
        command.env_remove(key);
    }
    command
}

async fn run(root: &Path, args: &[OsString], limit: usize, timeout: u64) -> Result<Vec<u8>> {
    let output = process::capture(
        command(root).args(args),
        limit,
        Duration::from_secs(timeout),
        CancellationToken::new(),
    )
    .await?;
    if !output.success {
        bail!(
            "Git exited with {}: {}",
            output
                .code
                .map_or_else(|| "a signal".into(), |c| c.to_string()),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub async fn status(root: &Path) -> Result<Status> {
    let probe = process::capture(
        command(root).args(["rev-parse", "--show-toplevel"]),
        8192,
        Duration::from_secs(5),
        CancellationToken::new(),
    )
    .await?;
    if !probe.success {
        let stderr = String::from_utf8_lossy(&probe.stderr);
        if stderr.contains("not a git repository") {
            return Ok(Status::default());
        }
        bail!("{}", stderr.trim());
    }
    let output = run(
        root,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--branch",
            "--untracked-files=all",
            "--no-renames",
            "--ignore-submodules=all",
            "--",
            ".",
        ]
        .map(Into::into),
        2 * 1024 * 1024,
        15,
    )
    .await?;
    let git_root =
        PathBuf::from(String::from_utf8_lossy(&probe.stdout).trim_end_matches(['\r', '\n']));
    let mut status = parse_status(&git_root, &output);
    status
        .changes
        .retain(|change| change.path.starts_with(root));
    status.branches = String::from_utf8_lossy(
        &run(
            root,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"].map(Into::into),
            128 * 1024,
            5,
        )
        .await?,
    )
    .lines()
    .take(1000)
    .map(str::to_owned)
    .collect();
    Ok(status)
}

fn parse_status(root: &Path, output: &[u8]) -> Status {
    let mut fields = output.split(|b| *b == 0);
    let branch = String::from_utf8_lossy(fields.next().unwrap_or_default())
        .trim_start_matches("## ")
        .to_owned();
    let mut changes = Vec::new();
    while let Some(record) = fields.next() {
        if record.len() < 4 || record[2] != b' ' {
            continue;
        }
        let index = char::from(record[0]);
        let worktree = char::from(record[1]);
        let path = root.join(path_bytes(&record[3..]));
        if matches!(index, 'R' | 'C') || matches!(worktree, 'R' | 'C') {
            fields.next();
        }
        changes.push(Change {
            path,
            index,
            worktree,
        });
    }
    Status {
        branch,
        changes,
        repository: true,
        ..Default::default()
    }
}

pub fn path_bytes(bytes: &[u8]) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::ffi::OsStr::from_bytes(bytes).to_os_string()
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(bytes).into_owned().into()
}

pub enum Operation {
    Stage(PathBuf),
    Unstage(PathBuf),
    Commit(String),
    Switch(String),
    Pull,
    Push,
}

impl Operation {
    pub async fn execute(self, root: &Path) -> Result<String> {
        let (label, args): (_, Vec<OsString>) = match self {
            Self::Stage(path) => ("Staged", vec!["add".into(), "--".into(), path.into()]),
            Self::Unstage(path) => {
                let head = process::capture(
                    command(root).args(["rev-parse", "--verify", "HEAD"]),
                    2048,
                    Duration::from_secs(5),
                    CancellationToken::new(),
                )
                .await?;
                let cmd = if head.success {
                    vec!["restore", "--staged", "--"]
                } else {
                    vec!["rm", "--cached", "--"]
                };
                (
                    "Unstaged",
                    cmd.into_iter()
                        .map(OsString::from)
                        .chain([path.into()])
                        .collect(),
                )
            }
            Self::Commit(message) => (
                "Committed",
                vec!["commit".into(), "-m".into(), message.into()],
            ),
            Self::Switch(branch) => (
                "Switched branch",
                vec!["switch".into(), "--".into(), branch.into()],
            ),
            Self::Pull => ("Pulled", vec!["pull".into(), "--ff-only".into()]),
            Self::Push => ("Pushed", vec!["push".into()]),
        };
        let output = run(root, &args, 256 * 1024, 120).await?;
        let message = String::from_utf8_lossy(&output);
        Ok(if message.trim().is_empty() {
            label.into()
        } else {
            format!("{label}\n{}", message.trim())
        })
    }
}

pub async fn file_diff(
    workspace: &Workspace,
    path: &Path,
    staged: bool,
    untracked: bool,
) -> Result<Diff> {
    let rel = workspace.relative(path)?;
    if untracked {
        return Ok(text_diff("", &workspace.read(path, 256 * 1024)?));
    }
    let mut args: Vec<OsString> = [
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--ignore-submodules=all",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    if staged {
        args.push("--cached".into());
    }
    args.extend([OsString::from("--"), rel.into()]);
    let output = run(&workspace.root, &args, 512 * 1024, 10).await?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .take(5000)
        .map(|line| {
            let tag = match line.as_bytes().first() {
                Some(b'+') => ChangeTag::Insert,
                Some(b'-') => ChangeTag::Delete,
                _ => ChangeTag::Equal,
            };
            (tag, line.to_owned())
        })
        .collect())
}

pub fn text_diff(before: &str, after: &str) -> Diff {
    TextDiff::configure()
        .timeout(Duration::from_millis(120))
        .diff_lines(before, after)
        .unified_diff()
        .context_radius(3)
        .to_string()
        .lines()
        .take(5000)
        .map(|line| {
            let tag = match line.as_bytes().first() {
                Some(b'+') => ChangeTag::Insert,
                Some(b'-') => ChangeTag::Delete,
                _ => ChangeTag::Equal,
            };
            (tag, line.to_owned())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stage_diff_unstage_commit_and_switch() {
        let folder = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(folder.path()).unwrap();
        let root = workspace.root.as_path();
        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "fixture@example.invalid"],
            vec!["config", "user.name", "Oxide Fixture"],
        ] {
            run(
                root,
                &args.into_iter().map(OsString::from).collect::<Vec<_>>(),
                32768,
                10,
            )
            .await
            .unwrap();
        }
        let file = root.join("with space.txt");
        workspace.atomic_write(&file, "first line\n", true).unwrap();
        assert!(status(root).await.unwrap().changes[0].unstaged());
        Operation::Stage(file.clone()).execute(root).await.unwrap();
        let patch = file_diff(&workspace, &file, true, false).await.unwrap();
        assert!(
            patch
                .iter()
                .any(|(tag, line)| *tag == ChangeTag::Insert && line == "+first line")
        );
        Operation::Unstage(file.clone())
            .execute(root)
            .await
            .unwrap();
        assert!(!status(root).await.unwrap().changes[0].staged());
        Operation::Stage(file.clone()).execute(root).await.unwrap();
        Operation::Commit("Initial fixture".into())
            .execute(root)
            .await
            .unwrap();
        assert!(status(root).await.unwrap().changes.is_empty());
        run(root, &["branch", "review"].map(Into::into), 32768, 10)
            .await
            .unwrap();
        Operation::Switch("review".into())
            .execute(root)
            .await
            .unwrap();
        assert!(status(root).await.unwrap().branch.starts_with("review"));
    }
}
