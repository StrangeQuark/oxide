use anyhow::{Context, Result, bail};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
};
use tokio_util::sync::CancellationToken;

pub struct ProcessGroup {
    pid: Option<u32>,
}

impl ProcessGroup {
    pub fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
        command.kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let child = command.spawn()?;
        let group = Self::identify(&child);
        Ok((child, group))
    }

    fn identify(child: &Child) -> Self {
        Self { pid: child.id() }
    }

    pub fn id(&self) -> Option<u32> {
        self.pid
    }

    pub fn kill(&mut self) {
        if let Some(pid) = self.pid.take() {
            #[cfg(unix)]
            // This ID came from a child explicitly started as a process-group leader.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
            #[cfg(not(unix))]
            let _ = pid;
        }
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub success: bool,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

async fn read_max(mut pipe: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>> {
    let mut result = Vec::new();
    (&mut pipe)
        .take(limit as u64 + 1)
        .read_to_end(&mut result)
        .await?;
    if result.len() > limit {
        bail!("Command output exceeds {} KiB", limit / 1024);
    }
    Ok(result)
}

pub async fn capture(
    command: &mut Command,
    limit: usize,
    timeout: Duration,
    abort: CancellationToken,
) -> Result<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, mut group) = ProcessGroup::spawn(command).with_context(|| {
        format!(
            "Could not start {}",
            command.as_std().get_program().to_string_lossy()
        )
    })?;
    let stdout = child.stdout.take().context("Missing command stdout")?;
    let stderr = child.stderr.take().context("Missing command stderr")?;
    let result = tokio::select! {
        result = tokio::time::timeout(timeout, async {
            let (stdout, stderr) = tokio::try_join!(read_max(stdout, limit), read_max(stderr, 32 * 1024))?;
            let status = child.wait().await?;
            Ok(Output { code: status.code(), success: status.success(), stdout, stderr })
        }) => result.context("Command timed out").and_then(|result| result),
        _ = abort.cancelled() => Err(anyhow::anyhow!("Command cancelled")),
    };
    if result.is_err() {
        group.kill();
        let _ = child.kill().await;
    }
    result
}
