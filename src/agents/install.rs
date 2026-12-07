use crate::{config, process};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub struct Asset {
    pub url: Cow<'static, str>,
    pub digest: Option<Cow<'static, str>>,
    pub bytes: Option<u64>,
    pub dir: &'static str,
    pub strip: &'static str,
}

impl Asset {
    pub fn install_steps(&self) -> String {
        let first = format!(
            "curl --disable --fail --silent --show-error --location --proto =https --proto-redir =https --connect-timeout 20 --max-filesize {} --output <staged-file> {}",
            self.download_limit(),
            self.url
        );
        let unpack = if self.strip.is_empty() {
            "zstd --decompress --quiet -o <staged-executable> <staged-file>".into()
        } else {
            format!(
                "tar --extract --no-same-owner --file <staged-file> --directory <staging> --strip-components {}",
                self.strip
            )
        };
        if let Some(digest) = &self.digest {
            format!(
                "{first}\n{} --zero <staged-file>\n{unpack}",
                checksum_tool(digest)
            )
        } else {
            format!("{first}\n{unpack}\n/usr/bin/sha256sum --zero <staged-executable>")
        }
    }

    fn download_limit(&self) -> u64 {
        self.bytes.unwrap_or(256 * 1024 * 1024)
    }
}

fn checksum_tool(digest: &str) -> &'static str {
    if digest.len() == 128 {
        "/usr/bin/sha512sum"
    } else {
        "/usr/bin/sha256sum"
    }
}

pub struct Package {
    pub id: &'static str,
    pub version: &'static str,
    pub assets: &'static [Asset],
    executable: &'static str,
    pub node: bool,
}

const NODE: Asset = Asset {
    url: Cow::Borrowed("https://nodejs.org/dist/v24.23.0/node-v24.23.0-linux-x64.tar.xz"),
    digest: Some(Cow::Borrowed(
        "2fc22187ff0f84142061112bb34fa8e1f5161172f0735b8aa98ba45917fa2369",
    )),
    bytes: Some(32_290_768),
    dir: "",
    strip: "1",
};

const PACKAGES: &[Package] = &[
    Package {
        id: "codex",
        version: "0.174.0",
        executable: "bin/codex-app-server",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/openai/codex/releases/download/rust-v0.174.0/codex-app-server-package-x86_64-unknown-linux-musl.tar.zst",
            ),
            digest: Some(Cow::Borrowed(
                "1c0929d0ec635802e110870cc79e781146bc9e3b0c1232e5d0c2bd8b2859e9d8",
            )),
            bytes: Some(105_727_548),
            dir: "",
            strip: "0",
        }],
    },
    Package {
        id: "claude",
        version: "0.115.0",
        executable: "claude-agent-acp",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.115.0/claude-agent-acp-linux-x64.tar.gz",
            ),
            digest: Some(Cow::Borrowed(
                "1548a88e466df76b3db429c3da0cb68fd39148ad55a5e8d857a20ab809076a81",
            )),
            bytes: Some(240_836_909),
            dir: "",
            strip: "0",
        }],
    },
    Package {
        id: "gemini",
        version: "0.72.0",
        executable: "bundle/gemini.js",
        node: true,
        assets: &[
            Asset {
                url: Cow::Borrowed(
                    "https://registry.npmjs.org/@google/gemini-cli/-/gemini-cli-0.72.0.tgz",
                ),
                digest: Some(Cow::Borrowed(
                    "c4f9b1446af902eaf8fcaaeef2a74b358c695e073af147077908aee0ab7de87a87fb948c537d8d0faead642b604e461e082dae2ab18fe8ccc87a93a4ff2979c3",
                )),
                bytes: Some(20_922_816),
                dir: "",
                strip: "1",
            },
            Asset {
                url: Cow::Borrowed(
                    "https://registry.npmjs.org/@lydell/node-pty/-/node-pty-1.1.0.tgz",
                ),
                digest: Some(Cow::Borrowed(
                    "5430fc2ed94c4ceacf296317500701f7e2d392dceeba7aab3309184750cc441912e8b42b0adfb4fd6b35a36acc9a5fe7de0b9e3e94bb73184717b366e4ae2233",
                )),
                bytes: Some(14_504),
                dir: "node_modules/@lydell/node-pty",
                strip: "1",
            },
            Asset {
                url: Cow::Borrowed(
                    "https://registry.npmjs.org/@lydell/node-pty-linux-x64/-/node-pty-linux-x64-1.1.0.tgz",
                ),
                digest: Some(Cow::Borrowed(
                    "35c36a4530f5e104febd7704baa492be6598fb4f965019f6b9113c10dd332ad0e9204afd77e622163d7a52a76ce907dc2c21df6660be2eced8cf04daa839da9c",
                )),
                bytes: Some(27_201),
                dir: "node_modules/@lydell/node-pty-linux-x64",
                strip: "1",
            },
        ],
    },
    Package {
        id: "grok",
        version: "2.0.13",
        executable: "grok",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://storage.googleapis.com/grok-build-public-artifacts/cli/unified/agent-host-2.0.13-linux-x86_64.zst",
            ),
            digest: Some(Cow::Borrowed(
                "3ccdb9b34f90214cded924cf1b3f5f91282668a09c76ca729af09c3099d2b4c6",
            )),
            bytes: Some(159_260_606),
            dir: "",
            strip: "",
        }],
    },
    Package {
        id: "opencode",
        version: "2.4.5",
        executable: "opencode",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/anomalyco/opencode/releases/download/v2.4.5/opencode-linux-x64-baseline.tar.gz",
            ),
            digest: Some(Cow::Borrowed(
                "51a439e5522d4dd05c2ac8e97cf3cfddeffdc3d4116f644acb901741d940fdff",
            )),
            bytes: Some(133_365_866),
            dir: "",
            strip: "0",
        }],
    },
];

pub fn package(id: &str) -> Option<&'static Package> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        PACKAGES.iter().find(|package| package.id == id)
    } else {
        None
    }
}

#[derive(Deserialize, Serialize)]
pub struct Installed {
    pub version: String,
    pub bytes: u64,
}

impl Package {
    pub fn install_path(&self, root: &Path) -> PathBuf {
        root.join(self.id)
    }

    pub fn installed(&self, root: &Path) -> Option<Installed> {
        let dir = self.install_path(root);
        if !dir.symlink_metadata().ok()?.is_dir()
            || !dir.join(self.executable).is_file()
            || (self.node && !node_path(root).is_file())
        {
            return None;
        }
        let mut installed =
            config::load_json::<Option<Installed>>(&dir.join("installed.json"), 4096)
                .ok()
                .flatten()?;
        if self.node {
            installed.bytes += [node_path(root), node_dir(root).join("LICENSE")]
                .iter()
                .filter_map(|file| file.metadata().ok())
                .map(|meta| meta.len())
                .sum::<u64>();
        }
        Some(installed)
    }

    pub fn release(&'static self) -> Release {
        Release {
            package: self,
            version: Cow::Borrowed(self.version),
            assets: Cow::Borrowed(self.assets),
            expanded: (self.id == "grok").then_some((
                323_479_032,
                Cow::Borrowed("1f7bb5405f8f23ccaa306f0333b5f2320edbd36177f6954befb5236f6d59879d"),
            )),
        }
    }

    pub fn launch(&self, root: &Path, mut spec: config::AgentSpec) -> config::AgentSpec {
        let executable = self.install_path(root).join(self.executable);
        if self.node {
            spec.args
                .insert(0, executable.to_string_lossy().into_owned());
            spec.executable = node_path(root);
        } else {
            spec.executable = executable;
        }
        if self.id == "codex" {
            let dir = self.install_path(root);
            let paths = std::env::var_os("PATH").unwrap_or_default();
            if let Ok(path) = std::env::join_paths(
                std::iter::once(dir.join("codex-path")).chain(std::env::split_paths(&paths)),
            ) {
                spec.env
                    .insert("PATH".into(), path.to_string_lossy().into_owned());
            }
            spec.args = vec!["--listen".into(), "stdio://".into()];
        }
        if self.id == "grok" {
            spec.args.insert(0, "--no-auto-update".into());
        }
        if self.id == "claude" {
            spec.env.insert(
                "CLAUDE_CODE_EXECUTABLE".into(),
                self.install_path(root)
                    .join("claude")
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        spec
    }
}

#[derive(Clone)]
pub struct Release {
    pub package: &'static Package,
    pub version: Cow<'static, str>,
    assets: Cow<'static, [Asset]>,
    expanded: Option<(u64, Cow<'static, str>)>,
}

impl Release {
    pub fn assets(&self, root: &Path) -> impl Iterator<Item = &Asset> {
        (self.package.node && !node_path(root).is_file())
            .then_some(&NODE)
            .into_iter()
            .chain(self.assets.iter())
    }

    pub fn download_size(&self, root: &Path) -> Option<u64> {
        self.assets(root).map(|asset| asset.bytes).sum()
    }
}

fn node_dir(root: &Path) -> PathBuf {
    root.join("node-24.23.0")
}
fn node_path(root: &Path) -> PathBuf {
    node_dir(root).join("bin/node")
}

fn command(name: &'static str) -> Command {
    let mut cmd = Command::new(name);
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C");
    cmd
}

async fn checked(cmd: &mut Command, cancel: &CancellationToken) -> Result<Vec<u8>> {
    let program = cmd.as_std().get_program().to_string_lossy().into_owned();
    let output = process::capture(cmd, 8192, Duration::from_secs(600), cancel.clone()).await?;
    if !output.success {
        let error: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(750)
            .collect();
        bail!("{program} failed. {error}");
    }
    Ok(output.stdout)
}

fn lock_file(root: &Path, name: &str) -> Result<fs::File> {
    fs::create_dir_all(root)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(name))?;
    Ok(file)
}

fn mutation_locks(root: &Path, package: &Package) -> Result<(fs::File, fs::File)> {
    let global = lock_file(root, "install.lock")?;
    global
        .try_lock()
        .context("Another Oxide window is changing installed agents")?;
    let profile = lock_file(root, &format!("{}.lock", package.id))?;
    profile
        .try_lock()
        .context("This agent is in use by another Oxide window")?;
    Ok((global, profile))
}

pub fn launch_lease(
    locations: &config::Locations,
    spec: &config::AgentSpec,
) -> Result<Option<fs::File>> {
    let root = managed_root(locations);
    if !spec.executable.starts_with(&root) {
        return Ok(None);
    }
    let package = package(&spec.id).context("Unknown managed agent")?;
    let lease = lock_file(&root, &format!("{}.lock", package.id))?;
    lease
        .try_lock_shared()
        .context("This agent is being updated or removed")?;
    ensure!(spec.executable.is_file(), "The installed agent changed");
    Ok(Some(lease))
}

async fn verify_digest(path: &Path, expected: &str, cancel: &CancellationToken) -> Result<()> {
    let digest = checked(
        command(checksum_tool(expected)).arg("--zero").arg(path),
        cancel,
    )
    .await?;
    ensure!(
        digest.split(|byte| *byte == b' ').next() == Some(expected.as_bytes()),
        "Download checksum does not match the catalog"
    );
    Ok(())
}

pub mod updates;

pub async fn install(
    root: &Path,
    release: &Release,
    expected: Option<&str>,
    cancel: CancellationToken,
    report: impl Fn(u64, u64) + Send,
) -> Result<()> {
    ensure!(!cancel.is_cancelled(), "Installation cancelled");
    let package = release.package;
    let _locks = mutation_locks(root, package)?;
    if let Some(expected) = expected {
        ensure!(
            package
                .installed(root)
                .is_some_and(|installed| installed.version == expected)
                && updates::is_newer(&release.version, expected),
            "The installed agent changed. Reopen Agents to review the update."
        );
    } else {
        ensure!(
            package.installed(root).is_none(),
            "This agent is already installed. Reopen Agents to review it."
        );
    }
    let stage = tempfile::tempdir_in(root)?;
    let payload = stage.path().join("payload");
    fs::create_dir(&payload)?;
    let total = release.download_size(root).unwrap_or(0);
    let mut completed = 0;
    let mut new_node = None;
    for (index, asset) in release.assets(root).enumerate() {
        let archive = stage.path().join(format!("asset-{index}"));
        let download = async {
            checked(
                command("/usr/bin/curl")
                    .args([
                        "--disable",
                        "--fail",
                        "--silent",
                        "--show-error",
                        "--location",
                        "--proto",
                        "=https",
                        "--proto-redir",
                        "=https",
                        "--connect-timeout",
                        "20",
                        "--max-filesize",
                    ])
                    .arg(asset.download_limit().to_string())
                    .arg("--output")
                    .arg(&archive)
                    .arg(asset.url.as_ref()),
                &cancel,
            )
            .await
        };
        tokio::pin!(download);
        loop {
            tokio::select! {
                result = &mut download => { result?; break; }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    let bytes = fs::metadata(&archive).map_or(0, |meta| meta.len());
                    report(completed + bytes.min(asset.download_limit()), total);
                }
            }
        }
        let bytes = fs::metadata(&archive)?.len();
        ensure!(
            bytes > 0
                && bytes <= asset.download_limit()
                && asset.bytes.is_none_or(|expected| bytes == expected),
            "Downloaded size does not match the catalog"
        );
        if let Some(expected) = &asset.digest {
            verify_digest(&archive, expected, &cancel).await?;
        }
        let is_node = asset.url == NODE.url;
        let dir = if is_node {
            stage.path().join("node")
        } else {
            payload.join(asset.dir)
        };
        fs::create_dir_all(&dir)?;
        if asset.strip.is_empty() {
            let executable = dir.join(package.executable);
            checked(
                command("/usr/bin/zstd")
                    .args(["--decompress", "--quiet", "-o"])
                    .arg(&executable)
                    .arg(&archive),
                &cancel,
            )
            .await?;
            let (bytes, digest) = release
                .expanded
                .as_ref()
                .context("Missing unpacked checksum")?;
            ensure!(
                fs::metadata(&executable)?.len() == *bytes,
                "Unexpected Grok executable size"
            );
            verify_digest(&executable, digest, &cancel).await?;
            fs::remove_file(&archive)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(executable, fs::Permissions::from_mode(0o755))?;
            }
        } else {
            // The archive is an exact, pinned upstream asset and extraction occurs
            // in a fresh staging directory before any files are published.
            let mut tar = command("/usr/bin/tar");
            tar.args(["--extract", "--no-same-owner", "--file"])
                .arg(&archive)
                .arg("--directory")
                .arg(&dir)
                .arg("--strip-components")
                .arg(asset.strip);
            if is_node {
                tar.args([
                    "node-v24.23.0-linux-x64/bin/node",
                    "node-v24.23.0-linux-x64/LICENSE",
                ]);
            }
            checked(&mut tar, &cancel).await?;
            fs::remove_file(&archive)?;
        }
        if is_node {
            new_node = Some(dir);
        }
        completed += bytes;
        report(completed, total);
    }
    ensure!(!cancel.is_cancelled(), "Installation cancelled");
    ensure!(
        payload.join(package.executable).is_file(),
        "Package is missing its executable"
    );
    let bytes = tree_size(&payload)?;
    config::save_json(
        &payload.join("installed.json"),
        &Installed {
            version: release.version.to_string(),
            bytes,
        },
    )?;
    let installed = package.install_path(root);
    let backup = stage.path().join("previous");
    let replacing = installed.exists();
    if replacing {
        ensure!(
            installed.symlink_metadata()?.is_dir(),
            "The installed agent directory was replaced"
        );
        fs::rename(&installed, &backup)?;
    }
    let result = (|| -> Result<()> {
        if let Some(node) = new_node {
            fs::rename(node, node_dir(root))?;
        }
        fs::rename(&payload, &installed)?;
        Ok(())
    })();
    if result.is_err() && replacing && fs::rename(&backup, installed).is_err() {
        let recovery = stage.keep();
        bail!(
            "Could not restore the previous installation. It is preserved in {}",
            recovery.display()
        );
    }
    result
}

fn tree_size(root: &Path) -> std::io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            total += tree_size(&entry.path())?;
        }
        if kind.is_file() {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

pub fn remove(root: &Path, package: &'static Package) -> Result<()> {
    let _locks = mutation_locks(root, package)?;
    let path = package.install_path(root);
    ensure!(
        path.symlink_metadata()?.is_dir(),
        "The installed agent directory was replaced"
    );
    let trash = tempfile::tempdir_in(root)?;
    fs::rename(path, trash.path().join("agent"))?;
    if package.node
        && PACKAGES
            .iter()
            .filter(|other| other.node)
            .all(|other| !other.install_path(root).exists())
        && node_dir(root)
            .symlink_metadata()
            .is_ok_and(|meta| meta.is_dir())
    {
        fs::rename(node_dir(root), trash.path().join("runtime"))?;
    }
    trash.close()?;
    Ok(())
}

pub fn managed_root(locations: &config::Locations) -> PathBuf {
    let path = locations.state.join("agents");
    std::path::absolute(&path).unwrap_or(path)
}

pub fn for_profile(config: &config::Config, id: &str) -> Option<&'static Package> {
    (!config.overrides.contains(id))
        .then(|| package(id))
        .flatten()
}

fn native_codex(mut spec: config::AgentSpec, locations: &config::Locations) -> config::AgentSpec {
    let home = locations.state.join("codex-home");
    let home = std::path::absolute(&home).unwrap_or(home);
    spec.env
        .insert("CODEX_HOME".into(), home.to_string_lossy().into_owned());
    for key in ["CODEX_HOME", "OPENAI_API_KEY", "CODEX_API_KEY"] {
        spec.env_from.remove(key);
    }
    spec.args
        .extend(["-c".into(), "cli_auth_credentials_store=\"file\"".into()]);
    spec
}

pub fn resolve(
    config: &config::Config,
    locations: &config::Locations,
    id: &str,
    workspace: &Path,
    native: Option<bool>,
) -> Result<(config::AgentSpec, bool)> {
    let mut spec = config
        .agents
        .iter()
        .find(|agent| agent.id == id)
        .context("Agent profile is missing from configuration")?
        .clone();
    let root = managed_root(locations);
    if let Some(package) = for_profile(config, id)
        && (id != "codex" || native != Some(false))
        && package.installed(&root).is_some()
    {
        let spec = package.launch(&root, spec);
        return Ok(if id == "codex" {
            (native_codex(spec, locations), true)
        } else {
            (spec, false)
        });
    }
    if id == "codex" && native != Some(false) && !config.overrides.contains(id) {
        let mut native = spec.clone();
        native.executable = "codex".into();
        if let Ok(path) = native.executable_path(workspace) {
            native.executable = path;
            native.args = vec!["app-server".into(), "--listen".into(), "stdio://".into()];
            return Ok((native_codex(native, locations), true));
        }
    }
    ensure!(
        native != Some(true),
        "Install or reconnect native Codex to restore this conversation"
    );
    spec.executable = spec.executable_path(workspace)?;
    Ok((spec, false))
}
