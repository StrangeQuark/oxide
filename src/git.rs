use crate::{
    process,
    workspace::{TEXT_LIMIT, Workspace},
};
use anyhow::{Context, Result, bail, ensure};
use similar::{ChangeTag, DiffOp, DiffTag, TextDiff};
use std::{
    ffi::{OsStr, OsString},
    fmt::Write as _,
    ops::Range,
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

pub struct ChangeMark {
    pub rows: Range<usize>,
    pub kind: ChangeKind,
    pub staged: bool,
}

pub struct EditorBaseline {
    index: Option<String>,
    head: Option<String>,
}

impl EditorBaseline {
    pub async fn load(root: &Path, relative: &Path, staged: Option<char>) -> Self {
        let index = revision_text(root, ":./", relative).await;
        let head = match (index.is_some(), staged) {
            (true, Some('A')) => Some(String::new()),
            (true, Some('M' | 'T')) => revision_text(root, "HEAD:./", relative).await,
            _ => None,
        };
        Self { index, head }
    }

    pub fn marks(&self, text: &str) -> Vec<ChangeMark> {
        let Some(index) = &self.index else {
            return Vec::new();
        };
        if index == text && self.head.is_none() {
            return Vec::new();
        }
        let diff = line_diff(index, text);
        let mut marks: Vec<_> = diff
            .ops()
            .iter()
            .filter_map(|op| change_mark(op, false))
            .collect();
        if let Some(head) = &self.head {
            let staged_diff = line_diff(head, index);
            let staged: Vec<_> = staged_diff
                .ops()
                .iter()
                .filter_map(|op| change_mark(op, true))
                .collect();
            // Project staged changes through unchanged index lines. Working edits take precedence.
            for op in diff.ops().iter().filter(|op| op.tag() == DiffTag::Equal) {
                let old = op.old_range();
                let new = op.new_range();
                let first = staged.partition_point(|mark| {
                    mark.rows.end < old.start
                        || (mark.rows.end == old.start && !mark.rows.is_empty())
                });
                for mark in staged[first..]
                    .iter()
                    .take_while(|mark| mark.rows.start <= old.end)
                {
                    let start = mark.rows.start.max(old.start);
                    let end = mark.rows.end.min(old.end);
                    if start < end
                        || (mark.rows.is_empty()
                            && (start < old.end || old.end == diff.old_slices().len()))
                    {
                        marks.push(ChangeMark {
                            rows: (new.start + start - old.start)..(new.start + end - old.start),
                            kind: mark.kind,
                            staged: true,
                        });
                    }
                }
            }
            // An entirely deleted staged file with an empty buffer has no equal lines to project.
            if index.is_empty() && text.is_empty() {
                marks.extend(staged);
            }
        }
        marks.sort_by_key(|mark| (mark.rows.start, mark.rows.end));
        marks
    }
}

async fn revision_text(root: &Path, prefix: &str, relative: &Path) -> Option<String> {
    let mut spec = OsString::from(prefix);
    spec.push(relative);
    let args = ["cat-file".into(), "blob".into(), spec];
    let text = String::from_utf8(run(root, &args, TEXT_LIMIT, 5).await.ok()?).ok()?;
    (!text.contains('\0')).then_some(text)
}

fn change_mark(op: &DiffOp, staged: bool) -> Option<ChangeMark> {
    let kind = match op.tag() {
        DiffTag::Equal => return None,
        DiffTag::Insert => ChangeKind::Added,
        DiffTag::Replace => ChangeKind::Modified,
        DiffTag::Delete => ChangeKind::Deleted,
    };
    Some(ChangeMark {
        rows: op.new_range(),
        kind,
        staged,
    })
}

const DIFF_LINE_LIMIT: usize = 5000;

pub struct FileDiff {
    pub patch: Diff,
    pub rows: Vec<DiffRow>,
    pub marks: Vec<ChangeMark>,
    pub context_limited: bool,
    pub truncated: bool,
    pub max_columns: usize,
}

#[derive(Default)]
pub struct DiffRow {
    pub before: Option<DiffLine>,
    pub after: Option<DiffLine>,
}

#[derive(Clone, Copy)]
pub struct DiffLine {
    pub number: usize,
    pub patch_index: usize,
}

impl FileDiff {
    fn marks(patch: &Diff, rows: &[DiffRow]) -> Vec<ChangeMark> {
        let mut marks = Vec::new();
        for (kind, tag) in [
            (ChangeKind::Deleted, ChangeTag::Delete),
            (ChangeKind::Added, ChangeTag::Insert),
        ] {
            let lines = rows.iter().map(|row| match kind {
                ChangeKind::Deleted => row.before,
                _ => row.after,
            });
            let mut start = None;
            for (index, line) in lines.chain(std::iter::once(None)).enumerate() {
                if line.is_some_and(|line| patch[line.patch_index].0 == tag) {
                    start.get_or_insert(index);
                } else if let Some(start) = start.take() {
                    marks.push(ChangeMark {
                        rows: start..index,
                        kind,
                        staged: false,
                    });
                }
            }
        }
        marks
    }

    fn from_patch(text: &str, context_limited: bool) -> Self {
        let mut lines = text.lines();
        let patch: Diff = lines
            .by_ref()
            .take(DIFF_LINE_LIMIT)
            .map(patch_line)
            .collect();
        let truncated = lines.next().is_some();
        let mut rows = Vec::new();
        let mut removed = Vec::new();
        let mut added = Vec::new();
        let mut numbers = None;
        for (index, (_, line)) in patch.iter().enumerate() {
            if let Some(header) = line.strip_prefix("@@ ") {
                align_changes(&mut rows, &mut removed, &mut added);
                numbers = hunk_numbers(header);
                if numbers.is_some_and(|(before, after)| before > 1 || after > 1)
                    || !rows.is_empty()
                {
                    rows.push(DiffRow::default());
                }
                continue;
            }
            let Some((before, after)) = &mut numbers else {
                continue;
            };
            let line_at = |number: &mut usize| {
                let line = DiffLine {
                    number: *number,
                    patch_index: index,
                };
                *number += 1;
                line
            };
            match line.as_bytes().first() {
                Some(b'-') => removed.push(line_at(before)),
                Some(b'+') => added.push(line_at(after)),
                Some(b' ') => {
                    align_changes(&mut rows, &mut removed, &mut added);
                    rows.push(DiffRow {
                        before: Some(line_at(before)),
                        after: Some(line_at(after)),
                    });
                }
                _ => {}
            }
        }
        align_changes(&mut rows, &mut removed, &mut added);
        let max_columns = rows
            .iter()
            .flat_map(|row| [row.before, row.after])
            .flatten()
            .map(|line| {
                patch[line.patch_index].1[1..]
                    .chars()
                    .map(|character| match character {
                        '\t' => 4,
                        character if character.is_ascii() => 1,
                        _ => 2,
                    })
                    .sum()
            })
            .max()
            .unwrap_or(0);
        Self {
            marks: Self::marks(&patch, &rows),
            patch,
            rows,
            context_limited,
            truncated,
            max_columns,
        }
    }
}

fn hunk_numbers(header: &str) -> Option<(usize, usize)> {
    let mut parts = header.split_ascii_whitespace();
    let start = |part: &str, sign| part.strip_prefix(sign)?.split(',').next()?.parse().ok();
    Some((start(parts.next()?, '-')?, start(parts.next()?, '+')?))
}

fn align_changes(rows: &mut Vec<DiffRow>, removed: &mut Vec<DiffLine>, added: &mut Vec<DiffLine>) {
    let count = removed.len().max(added.len());
    let mut before = removed.drain(..);
    let mut after = added.drain(..);
    rows.extend((0..count).map(|_| DiffRow {
        before: before.next(),
        after: after.next(),
    }));
}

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
    capture(command(root).args(args), limit, timeout).await
}

async fn capture(command: &mut Command, limit: usize, timeout: u64) -> Result<Vec<u8>> {
    let output = process::capture(
        command,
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

const REVIEW_LIMIT: usize = 32 * 1024;

pub(crate) async fn review_diff(workspace: Workspace, branch: Option<&str>) -> Result<String> {
    let root = &workspace.root;
    let args = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--submodule=short",
    ];
    let mut args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let base = if let Some(name) = branch {
        format!("refs/heads/{name}...HEAD")
    } else {
        let head = process::capture(
            command(root).args(["rev-parse", "--verify", "--quiet", "HEAD"]),
            1024,
            Duration::from_secs(5),
            CancellationToken::new(),
        )
        .await?;
        if head.code == Some(1) {
            let empty_tree = run(
                root,
                &["hash-object", "-t", "tree", "--stdin"].map(Into::into),
                1024,
                5,
            )
            .await?;
            String::from_utf8(empty_tree)?.trim().to_owned()
        } else {
            "HEAD".to_owned()
        }
    };
    args.extend([base.into(), "--".into(), ".".into()]);
    let patch = run(root, &args, REVIEW_LIMIT, 10).await?;
    let mut patch = String::from_utf8_lossy(&patch).into_owned();
    ensure!(
        patch.len() <= REVIEW_LIMIT,
        "Review exceeds the 32 KiB limit"
    );
    if branch.is_none() {
        let paths = run(
            root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                ".",
            ]
            .map(Into::into),
            REVIEW_LIMIT,
            5,
        )
        .await?;
        patch = tokio::task::spawn_blocking(move || untracked_review(&workspace, &paths, patch))
            .await??;
    }
    ensure!(!patch.trim().is_empty(), "There are no changes to review");
    Ok(patch)
}

fn untracked_review(workspace: &Workspace, paths: &[u8], mut patch: String) -> Result<String> {
    for path in paths
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
    {
        #[cfg(unix)]
        let relative = {
            use std::os::unix::ffi::OsStrExt;
            OsStr::from_bytes(path)
        };
        #[cfg(not(unix))]
        let relative = OsStr::new(std::str::from_utf8(path)?);
        let file = workspace.root.join(relative);
        if workspace.agent_path(&file, false).is_err() {
            continue;
        }
        let remaining = REVIEW_LIMIT.saturating_sub(patch.len());
        let _ = writeln!(patch, "\nNew untracked file {relative:?}");
        match workspace.read(&file, remaining) {
            Ok(text) => patch.push_str(&unified_diff("", &text)),
            Err(error) => {
                let _ = writeln!(patch, "File contents unavailable: {error:#}");
            }
        }
        ensure!(
            patch.len() <= REVIEW_LIMIT,
            "Review exceeds the 32 KiB limit"
        );
    }
    Ok(patch)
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
            "--ignore-submodules=dirty",
            "--",
            ".",
        ]
        .map(Into::into),
        2 * 1024 * 1024,
        15,
    )
    .await?;
    let git_root = output_path(&probe.stdout);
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

fn output_path(bytes: &[u8]) -> PathBuf {
    PathBuf::from(path_bytes(bytes.strip_suffix(b"\n").unwrap_or(bytes)))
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
                    vec!["rm", "--cached", "--force", "--"]
                };
                (
                    "Unstaged",
                    cmd.into_iter()
                        .map(OsString::from)
                        .chain([path.into()])
                        .collect(),
                )
            }
            Self::Commit(message) => {
                return commit_staged(root, &message)
                    .await
                    .map(|output| git_message("Committed", &output));
            }
            Self::Switch(branch) => (
                "Switched branch",
                vec!["switch".into(), "--".into(), branch.into()],
            ),
            Self::Pull => ("Pulled", vec!["pull".into(), "--ff-only".into()]),
            Self::Push => ("Pushed", vec!["push".into()]),
        };
        let output = run(root, &args, 256 * 1024, 120).await?;
        Ok(git_message(label, &output))
    }
}

fn git_message(label: &str, output: &[u8]) -> String {
    let message = String::from_utf8_lossy(output);
    if message.trim().is_empty() {
        label.into()
    } else {
        format!("{label}\n{}", message.trim())
    }
}

async fn commit_staged(root: &Path, message: &str) -> Result<Vec<u8>> {
    let repository = output_path(
        &run(
            root,
            &["rev-parse", "--show-toplevel"].map(Into::into),
            8192,
            5,
        )
        .await?,
    );
    let mut commit = command(root);
    commit.args(["commit", "-m", message]);
    if repository == root {
        return capture(&mut commit, 256 * 1024, 120).await;
    }
    let index = output_path(
        &run(
            root,
            &["rev-parse", "--path-format=absolute", "--git-path", "index"].map(Into::into),
            8192,
            5,
        )
        .await?,
    );
    // Lock the real index while Git checks and commits the same snapshot.
    // Standard Git writers respect this lock, including other Oxide windows.
    let mut lock_path = index.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .context("Could not lock the Git index")?;
    let _lock = IndexLock(lock_path);
    let snapshot =
        tempfile::NamedTempFile::new_in(index.parent().context("Missing Git index directory")?)?
            .into_temp_path();
    std::fs::copy(&index, &snapshot).context("Could not read the staged Git index")?;
    let staged = capture(
        command(&repository).env("GIT_INDEX_FILE", &snapshot).args([
            "diff",
            "--cached",
            "--name-only",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "--no-renames",
            "-z",
        ]),
        2 * 1024 * 1024,
        15,
    )
    .await?;
    ensure!(
        staged
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .all(|path| { repository.join(path_bytes(path)).starts_with(root) }),
        "Changes are staged outside this workspace. Unstage those files or open the repository root to commit them."
    );
    let output = capture(commit.env("GIT_INDEX_FILE", &snapshot), 256 * 1024, 120).await?;
    snapshot
        .persist(&index)
        .context("Commit succeeded, but Oxide could not refresh the Git index")?;
    Ok(output)
}

struct IndexLock(PathBuf);

impl Drop for IndexLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub async fn file_diff(
    workspace: &Workspace,
    path: &Path,
    staged: bool,
    untracked: bool,
) -> Result<FileDiff> {
    let rel = workspace.relative(path)?;
    if untracked {
        let text = workspace.read(path, 256 * 1024)?;
        let patch = unified_diff("", &text);
        return Ok(FileDiff::from_patch(&patch, false));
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
    args.extend([
        OsString::from("--unified=5000"),
        OsString::from("--"),
        rel.into(),
    ]);
    match run(&workspace.root, &args, 512 * 1024, 10).await {
        Ok(output) => {
            let patch = String::from_utf8_lossy(&output);
            if patch.lines().take(DIFF_LINE_LIMIT + 1).count() <= DIFF_LINE_LIMIT {
                return Ok(FileDiff::from_patch(&patch, false));
            }
        }
        Err(error) if error.to_string().starts_with("Command output exceeds ") => {}
        Err(error) => return Err(error),
    }
    let context = args.len() - 3;
    args[context] = "--unified=3".into();
    let output = run(&workspace.root, &args, 512 * 1024, 10).await?;
    Ok(FileDiff::from_patch(
        &String::from_utf8_lossy(&output),
        true,
    ))
}

pub fn text_diff(before: &str, after: &str) -> Diff {
    let patch = unified_diff(before, after);
    let mut lines = patch.lines();
    let mut diff: Diff = lines
        .by_ref()
        .take(DIFF_LINE_LIMIT)
        .map(patch_line)
        .collect();
    if lines.next().is_some() {
        diff.insert(
            0,
            (
                ChangeTag::Equal,
                format!("[Diff truncated to the first {DIFF_LINE_LIMIT} lines]"),
            ),
        );
    }
    diff
}

fn unified_diff(before: &str, after: &str) -> String {
    line_diff(before, after)
        .unified_diff()
        .context_radius(3)
        .to_string()
}

fn line_diff<'a>(before: &'a str, after: &'a str) -> TextDiff<'a, 'a, 'a, str> {
    TextDiff::configure()
        .timeout(Duration::from_millis(120))
        .diff_lines(before, after)
}

fn patch_line(line: &str) -> (ChangeTag, String) {
    let tag = match line.as_bytes().first() {
        Some(b'+') => ChangeTag::Insert,
        Some(b'-') => ChangeTag::Delete,
        _ => ChangeTag::Equal,
    };
    (tag, line.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn nested_commit_rejects_hidden_staged_changes_and_commits_only_the_index() -> Result<()>
    {
        let folder = tempfile::tempdir()?;
        let root = folder.path();
        let nested = root.join("nested");
        std::fs::create_dir(&nested)?;
        run(root, &["init"].map(Into::into), 32768, 5).await?;
        for args in [
            ["config", "user.email", "fixture@example.invalid"],
            ["config", "user.name", "Oxide Fixture"],
        ] {
            run(root, &args.map(Into::into), 32768, 5).await?;
        }
        let inside = nested.join("inside.txt");
        let outside = root.join("outside.txt");
        std::fs::write(&inside, "staged\n")?;
        std::fs::write(&outside, "outside\n")?;
        Operation::Stage(inside.clone()).execute(&nested).await?;
        Operation::Stage(outside.clone()).execute(root).await?;
        std::fs::write(&inside, "unstaged\n")?;
        std::fs::write(&outside, "edited after staging\n")?;
        assert_eq!(status(&nested).await?.changes.len(), 1);
        let error = Operation::Commit("Rejected".into())
            .execute(&nested)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("outside this workspace"));
        assert!(!root.join(".git/index.lock").exists());
        assert_eq!(
            status(root)
                .await?
                .changes
                .iter()
                .filter(|change| change.staged())
                .count(),
            2
        );

        // Unstage both safely on an unborn branch, even with a newer worktree.
        Operation::Unstage(outside.clone()).execute(root).await?;
        Operation::Unstage(inside.clone()).execute(&nested).await?;
        assert_eq!(std::fs::read_to_string(&outside)?, "edited after staging\n");
        assert_eq!(std::fs::read_to_string(&inside)?, "unstaged\n");
        std::fs::write(&inside, "staged\n")?;
        Operation::Stage(inside.clone()).execute(&nested).await?;
        std::fs::write(&inside, "unstaged\n")?;
        Operation::Commit("Workspace only".into())
            .execute(&nested)
            .await?;
        let committed = run(
            root,
            &["ls-tree", "-r", "--name-only", "HEAD"].map(Into::into),
            32768,
            5,
        )
        .await?;
        assert_eq!(committed, b"nested/inside.txt\n");
        let contents = run(
            root,
            &["show", "HEAD:nested/inside.txt"].map(Into::into),
            32768,
            5,
        )
        .await?;
        assert_eq!(contents, b"staged\n");
        assert_eq!(std::fs::read_to_string(&inside)?, "unstaged\n");
        Ok(())
    }

    #[tokio::test]
    async fn workspace_review_includes_untracked_files_without_staging_them() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let workspace = Workspace::open(folder.path())?;
        let root = &workspace.root;
        run(root, &["init"].map(Into::into), 32768, 5).await?;
        std::fs::write(root.join(".git/info/exclude"), "ignored.txt\n")?;

        workspace.atomic_write(&root.join("new file.txt"), "new code\n", true)?;
        workspace.atomic_write(&root.join(".env"), "private fixture\n", true)?;
        workspace.atomic_write(&root.join("ignored.txt"), "ignored fixture\n", true)?;
        let patch = review_diff(workspace.clone(), None).await?;
        assert!(patch.contains("new file.txt") && patch.contains("+new code"));
        assert!(!patch.contains(".env") && !patch.contains("private fixture"));
        assert!(!patch.contains("ignored.txt"));

        let tracked = root.join("staged.txt");
        workspace.atomic_write(&tracked, "index version\n", true)?;
        Operation::Stage(tracked.clone()).execute(root).await?;
        workspace.atomic_write(&tracked, "worktree version\n", false)?;
        let patch = review_diff(workspace.clone(), None).await?;
        assert!(patch.contains("+worktree version") && patch.contains("+new code"));
        assert!(!patch.contains("index version"));
        assert!(
            status(root)
                .await?
                .changes
                .iter()
                .any(|change| { change.path == root.join("new file.txt") && change.index == '?' })
        );
        Ok(())
    }

    #[test]
    fn side_by_side_rows_align_changes_and_preserve_hunk_line_numbers() {
        let diff = FileDiff::from_patch(
            "--- a/path\n+++ b/path\n@@ -7,3 +7,2 @@\n keep\n-before\n-remove\n+after\n@@ -21 +20,2 @@\n same\n+append\n",
            true,
        );
        let sides: Vec<_> = diff
            .rows
            .iter()
            .map(|row| {
                let line = |line: DiffLine| (line.number, diff.patch[line.patch_index].1.as_str());
                (row.before.map(line), row.after.map(line))
            })
            .collect();
        assert_eq!(
            sides,
            [
                (None, None),
                (Some((7, " keep")), Some((7, " keep"))),
                (Some((8, "-before")), Some((8, "+after"))),
                (Some((9, "-remove")), None),
                (None, None),
                (Some((21, " same")), Some((20, " same"))),
                (None, Some((21, "+append"))),
            ]
        );
        let marks: Vec<_> = diff
            .marks
            .iter()
            .map(|mark| (mark.kind, mark.rows.clone()))
            .collect();
        assert_eq!(
            marks,
            [
                (ChangeKind::Deleted, 2..4),
                (ChangeKind::Added, 2..3),
                (ChangeKind::Added, 6..7)
            ]
        );
    }

    #[test]
    fn editor_marks_project_staged_changes_through_buffer_edits() {
        let baseline = EditorBaseline {
            head: Some("header\noriginal\ncontext\nremoved\ntail\nfooter\n".into()),
            index: Some("header\nstaged\ncontext\ntail\nfooter\n".into()),
        };
        let marks: Vec<_> = baseline
            .marks("unsaved\nheader\nstaged\ncontext\ntail\nchanged\n")
            .into_iter()
            .map(|mark| (mark.kind, mark.rows, mark.staged))
            .collect();
        assert_eq!(
            marks,
            [
                (ChangeKind::Added, 0..1, false),
                (ChangeKind::Modified, 2..3, true),
                (ChangeKind::Deleted, 4..4, true),
                (ChangeKind::Modified, 5..6, false),
            ]
        );
    }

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
        let baseline = EditorBaseline::load(root, Path::new("with space.txt"), Some('A')).await;
        let marks = baseline.marks("first line\n");
        assert_eq!(marks.len(), 1);
        assert!(marks[0].staged);
        assert_eq!(marks[0].kind, ChangeKind::Added);
        assert!(
            patch
                .patch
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
        workspace
            .atomic_write(&file, "staged line\n", false)
            .unwrap();
        Operation::Stage(file.clone()).execute(root).await.unwrap();
        workspace
            .atomic_write(&file, "working line\n", false)
            .unwrap();
        let baseline = EditorBaseline::load(root, Path::new("with space.txt"), Some('M')).await;
        let marks = baseline.marks("unsaved buffer\n");
        assert_eq!(marks.len(), 1);
        assert!(!marks[0].staged);
        assert_eq!(marks[0].kind, ChangeKind::Modified);
        for (staged, left, right) in [
            (true, "-first line", "+staged line"),
            (false, "-staged line", "+working line"),
        ] {
            let diff = file_diff(&workspace, &file, staged, false).await.unwrap();
            let row = &diff.rows[0];
            assert_eq!(diff.patch[row.before.unwrap().patch_index].1, left);
            assert_eq!(diff.patch[row.after.unwrap().patch_index].1, right);
        }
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
