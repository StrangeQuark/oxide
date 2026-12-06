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
const MAX_HITS: usize = 1000;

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
struct RgMatch {
    path: RgData,
    lines: RgData,
    line_number: usize,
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
        let mut lines = BufReader::new(stdout).lines();
        let mut results = Vec::new();
        while let Some(line) = lines.next_line().await? {
            let event: serde_json::Value = serde_json::from_str(&line)?;
            if event["type"] == "match" {
                let hit: RgMatch = serde_json::from_value(event["data"].clone())?;
                if let Some(path) = hit.path.path() {
                    let path = path.strip_prefix(".").unwrap_or(&path);
                    let text = hit
                        .lines
                        .text
                        .unwrap_or_default()
                        .trim()
                        .chars()
                        .take(360)
                        .collect();
                    results.push(Hit {
                        path: root.join(path),
                        line: hit.line_number,
                        text,
                    });
                }
                if results.len() == MAX_HITS {
                    break;
                }
            }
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
