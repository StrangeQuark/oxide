use crate::git::path_bytes;
use crate::process::ProcessGroup;
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use ignore::WalkBuilder;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::Command,
};
use tokio_util::sync::CancellationToken;

pub const MAX_FILES: usize = 60_000;
pub(crate) const MAX_HITS: usize = 1000;

pub fn files(root: &Path, abort: &CancellationToken) -> Vec<PathBuf> {
    WalkBuilder::new(root)
        .require_git(false)
        .hidden(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .filter_map(Result::ok)
        .take_while(|_| !abort.is_cancelled())
        .filter(|entry| entry.file_type().is_some_and(|ty| ty.is_file()))
        .take(MAX_FILES)
        .map(|entry| entry.into_path())
        .collect()
}

#[derive(Default)]
pub struct FileIndex {
    pub paths: Vec<PathBuf>,
    normalized: Vec<String>,
    query: Option<String>,
    ranked: Vec<usize>,
}

impl FileIndex {
    pub fn build(root: &Path, abort: &CancellationToken) -> Self {
        let paths = files(root, abort);
        let normalized = paths
            .iter()
            .map(|p| {
                p.strip_prefix(root)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .to_lowercase()
            })
            .collect();
        Self {
            paths,
            normalized,
            ..Default::default()
        }
    }

    pub fn rank(&mut self, query: &str) {
        if self.query.as_deref() == Some(query) {
            return;
        }
        self.query = Some(query.to_owned());
        let needle = query.to_lowercase();
        if needle.is_empty() {
            self.ranked = (0..self.paths.len()).collect();
            return;
        }
        let mut hits: Vec<_> = self
            .normalized
            .iter()
            .enumerate()
            .filter_map(|(i, path)| {
                let pos = path.find(&needle)?;
                let name = path.rsplit(std::path::MAIN_SEPARATOR).next()?;
                Some((!name.starts_with(&needle), pos, path, i))
            })
            .collect();
        hits.sort_unstable();
        self.ranked = hits.into_iter().map(|hit| hit.3).collect();
    }
    pub fn matches(&self) -> &[usize] {
        &self.ranked
    }
}

pub struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub text: String,
}

#[derive(Default, Deserialize)]
struct RgData {
    text: Option<String>,
    bytes: Option<String>,
}

impl RgData {
    fn path(self) -> Option<PathBuf> {
        self.text.map(PathBuf::from).or_else(|| {
            Some(PathBuf::from(path_bytes(
                &STANDARD.decode(self.bytes?).ok()?,
            )))
        })
    }
}

#[derive(Deserialize)]
struct RgEvent<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    data: RgRecord,
}

#[derive(Deserialize)]
struct RgRecord {
    path: Option<RgData>,
    lines: Option<RgData>,
    line_number: Option<usize>,
}

pub async fn query(
    root: &Path,
    search: &str,
    regex: bool,
    abort: CancellationToken,
) -> Result<Vec<Hit>> {
    let mut command = Command::new("rg");
    command.current_dir(root).args([
        "--json",
        "--no-config",
        "--hidden",
        "--glob",
        "!.git",
        "--max-filesize",
        "1M",
        "--smart-case",
    ]);
    if !regex {
        command.arg("--fixed-strings");
    }
    command
        .arg("-e")
        .arg(search)
        .arg(".")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    let (mut child, _group) =
        ProcessGroup::spawn(&mut command).context("Install ripgrep (rg) to search project text")?;
    let stdout = child.stdout.take().context("Missing ripgrep stdout")?;
    let stderr = child.stderr.take().context("Missing ripgrep stderr")?;
    let collect = async {
        let mut output = BufReader::new(stdout);
        let mut line = String::new();
        let mut results = Vec::new();
        while output.read_line(&mut line).await? != 0 {
            // Deserialize only the fields the UI uses. A long line can have
            // thousands of submatches, which serde skips without allocating.
            let event: RgEvent<'_> = serde_json::from_str(&line)?;
            if event.kind == "match"
                && let (Some(path), Some(number)) = (
                    event.data.path.and_then(RgData::path),
                    event.data.line_number,
                )
            {
                results.push(Hit {
                    path: root.join(path.strip_prefix(".").unwrap_or(&path)),
                    line: number,
                    text: event
                        .data
                        .lines
                        .and_then(|line| line.text)
                        .map_or_else(String::new, |text| text.trim().chars().take(360).collect()),
                });
            }
            if results.len() == MAX_HITS {
                break;
            }
            line.clear();
        }
        Ok::<_, anyhow::Error>(results)
    };
    let errors = async {
        let mut message = String::new();
        stderr.take(8192).read_to_string(&mut message).await?;
        Ok::<_, anyhow::Error>(message)
    };
    tokio::select! {
        _ = abort.cancelled() => bail!("Search cancelled"),
        result = async {
            tokio::pin!(collect);
            tokio::pin!(errors);
            // Drain stderr concurrently with matches. Once the result cap is reached,
            // terminate the old search without waiting for it to walk the workspace.
            let mut stderr = None;
            let matches = tokio::select! {
                result = &mut collect => result?,
                result = &mut errors => {
                    stderr = Some(result?);
                    collect.await?
                }
            };
            if matches.len() == MAX_HITS {
                return Ok(matches);
            }
            let message = match stderr { Some(message) => message, None => errors.await? };
            let status = child.wait().await?;
            if !status.success() && status.code() != Some(1) {
                bail!("{}", message.trim());
            }
            Ok(matches)
        } => result,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    #[test]
    fn quick_open_ranks_prefixes_and_reuses_results() -> Result<()> {
        let root = tempfile::tempdir()?;
        std::fs::write(root.path().join("prefixFoo"), "")?;
        std::fs::write(root.path().join("Foo.rs"), "")?;
        let mut index = FileIndex::build(root.path(), &CancellationToken::new());
        index.rank("FOO");
        assert_eq!(index.paths[index.matches()[0]], root.path().join("Foo.rs"));
        let cached = index.matches().as_ptr();
        index.rank("FOO");
        assert_eq!(cached, index.matches().as_ptr());
        index.rank("missing");
        assert!(index.matches().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn search_reads_one_hit_per_line_and_preserves_raw_filenames() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root
            .path()
            .join(OsStr::from_bytes(b"colon:\nname-\xff.txt"));
        std::fs::write(
            &path,
            format!("unmatched\n{}:\nneedle: tail\n", "needle".repeat(18_000)),
        )?;
        let hits = query(root.path(), "needle", false, CancellationToken::new()).await?;
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].path, path);
        assert_eq!((hits[0].line, hits[0].text.len()), (2, 360));
        assert_eq!(hits[1].line, 3);
        assert_eq!(hits[1].text, "needle: tail");
        std::fs::write(
            root.path().join("binary"),
            format!(
                "needle before NUL\n{}\n\0needle after NUL\n",
                "a".repeat(100_000)
            ),
        )?;
        let hits = query(root.path(), "needle", false, CancellationToken::new()).await?;
        assert_eq!(hits.iter().filter(|hit| hit.path == path).count(), 2);
        assert!(!hits.iter().any(|hit| hit.text.contains("after NUL")));
        let hits = query(root.path(), "^needle: ", true, CancellationToken::new()).await?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 3);
        Ok(())
    }
}
