use crate::{config::baseline_env, process::ProcessGroup, workspace::append_tail};
use acp::v1::schema::{CreateTerminalRequest, TerminalExitStatus, TerminalOutputResponse};
use anyhow::{Context, Result, bail};
use std::{
    path::Path,
    process::{ExitStatus, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::watch,
};
use tokio_util::sync::CancellationToken;

pub struct Terminal {
    data: Arc<Mutex<Output>>,
    exit: watch::Receiver<Option<ExitStatus>>,
    stop: CancellationToken,
}

#[derive(Default)]
struct Output {
    bytes: std::collections::VecDeque<u8>,
    truncated: bool,
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Terminal {
    pub fn start(
        request: CreateTerminalRequest,
        cwd: &Path,
        lifetime: CancellationToken,
    ) -> Result<Self> {
        let limit = request
            .output_byte_limit
            .unwrap_or(64 * 1024)
            .min(128 * 1024) as usize;
        let mut command = Command::new(&request.command);
        command
            .current_dir(cwd)
            .args(request.args)
            .env_clear()
            .envs(baseline_env())
            .envs(request.env.iter().map(|var| (&var.name, &var.value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let (mut child, mut group) =
            ProcessGroup::spawn(&mut command).context("Could not start the requested command")?;
        let stdout = child.stdout.take().context("Missing stdout")?;
        let stderr = child.stderr.take().context("Missing stderr")?;
        let (done, exit) = watch::channel(None);
        let stop = lifetime.child_token();
        let stop_on_request = stop.clone();
        let data: Arc<Mutex<Output>> = Arc::default();
        let output = data.clone();
        tokio::spawn(async move {
            let drain = async {
                tokio::join!(read(stdout, &output, limit), read(stderr, &output, limit));
            };
            tokio::pin!(drain);
            let mut drained = false;
            let status = tokio::select! {
                status = child.wait() => status.ok(),
                _ = &mut drain => {
                    drained = true;
                    tokio::select! {
                        status = child.wait() => status.ok(),
                        _ = stop_on_request.cancelled() => {
                            group.kill();
                            let _ = child.start_kill();
                            child.wait().await.ok()
                        }
                    }
                }
                _ = stop_on_request.cancelled() => {
                    group.kill();
                    let _ = child.start_kill();
                    child.wait().await.ok()
                }
            };
            group.kill();
            if !drained {
                let _ = tokio::time::timeout(Duration::from_secs(1), drain).await;
            }
            let _ = done.send(status);
        });
        Ok(Self { data, exit, stop })
    }

    pub fn output(&self) -> TerminalOutputResponse {
        let mut data = self.data.lock().unwrap();
        let bytes = data.bytes.make_contiguous();
        // Starting mid-sequence is possible when truncating; strip leading
        // continuation bytes and keep the normalized UTF-8 result under the limit.
        let first = bytes
            .iter()
            .position(|byte| byte & 0xc0 != 0x80)
            .unwrap_or(bytes.len());
        let mut output = String::from_utf8_lossy(&bytes[first..]).into_owned();
        let mut trim = output.len().saturating_sub(bytes.len());
        while !output.is_char_boundary(trim) {
            trim += 1;
        }
        output.drain(..trim);
        TerminalOutputResponse::new(output, data.truncated || first > 0 || trim > 0)
            .exit_status(self.exit.borrow().map(exit_status))
    }

    pub fn kill(&self) {
        self.stop.cancel();
    }

    pub async fn wait(mut exit: watch::Receiver<Option<ExitStatus>>) -> Result<TerminalExitStatus> {
        loop {
            if let Some(status) = *exit.borrow() {
                return Ok(exit_status(status));
            }
            if exit.changed().await.is_err() {
                bail!("Command exited without a status");
            }
        }
    }

    pub fn wait_handle(&self) -> watch::Receiver<Option<ExitStatus>> {
        self.exit.clone()
    }
}

async fn read(mut pipe: impl AsyncRead + Unpin, data: &Mutex<Output>, limit: usize) {
    let mut buffer = [0_u8; 8192];
    while let Ok(n) = pipe.read(&mut buffer).await {
        if n == 0 {
            break;
        }
        let mut output = data.lock().unwrap();
        output.truncated |= append_tail(&mut output.bytes, &buffer[..n], limit);
    }
}

fn exit_status(status: ExitStatus) -> TerminalExitStatus {
    let code = status.code().and_then(|code| u32::try_from(code).ok());
    #[cfg(unix)]
    let signal = {
        use std::os::unix::process::ExitStatusExt;
        status.signal().map(|signal| match signal {
            libc::SIGKILL => "SIGKILL".into(),
            libc::SIGTERM => "SIGTERM".into(),
            libc::SIGINT => "SIGINT".into(),
            libc::SIGABRT => "SIGABRT".into(),
            libc::SIGSEGV => "SIGSEGV".into(),
            libc::SIGHUP => "SIGHUP".into(),
            signal => signal.to_string(),
        })
    };
    #[cfg(not(unix))]
    let signal: Option<String> = None;
    TerminalExitStatus::new().exit_code(code).signal(signal)
}
