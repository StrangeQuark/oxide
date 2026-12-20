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

pub(crate) const NODE_VERSION: &str = "24.24.0";
const PREVIOUS_NODE_DIR: &str = "node-24.23.0";

const NODE: Asset = Asset {
    url: Cow::Borrowed("https://nodejs.org/dist/v24.24.0/node-v24.24.0-linux-x64.tar.xz"),
    digest: Some(Cow::Borrowed(
        "e18f625c59096773a08eabc889e41a9b44a265478ca3ad36441b66f8216dde17",
    )),
    bytes: Some(32_331_820),
    dir: "",
    strip: "1",
};

const PACKAGES: &[Package] = &[
    Package {
        id: "codex",
        version: "0.179.0",
        executable: "bin/codex-app-server",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/openai/codex/releases/download/rust-v0.179.0/codex-app-server-package-x86_64-unknown-linux-musl.tar.zst",
            ),
            digest: Some(Cow::Borrowed(
                "1b2a7c1d1d4bec09425691d9bf3aaf5f44e81d712f599fd333264fe03a2ef6ca",
            )),
            bytes: Some(110_214_709),
            dir: "",
            strip: "0",
        }],
    },
    Package {
        id: "claude",
        version: "0.118.1",
        executable: "claude-agent-acp",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/agentclientprotocol/claude-agent-acp/releases/download/v0.118.1/claude-agent-acp-linux-x64.tar.gz",
            ),
            digest: Some(Cow::Borrowed(
                "803c87cf98d0b4e2b2ac14bf7d29b8c95618df77f6be6bf6b6d1170ec6b568d3",
            )),
            bytes: Some(208_881_296),
            dir: "",
            strip: "0",
        }],
    },
    Package {
        id: "gemini",
        version: "0.74.1",
        executable: "bundle/gemini.js",
        node: true,
        assets: &[
            Asset {
                url: Cow::Borrowed(
                    "https://registry.npmjs.org/@google/gemini-cli/-/gemini-cli-0.74.1.tgz",
                ),
                digest: Some(Cow::Borrowed(
                    "41e044b53faa87fd67aaff8cc55ea01a518dce2b49d17e41d9ccbbeef980cf7e6f95cc316181ae6b51fb2ac4a7dfc314b0471e2fb22a57b3a4fe482801bfd926",
                )),
                bytes: Some(25_074_423),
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
        version: "2.0.25",
        executable: "grok",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://storage.googleapis.com/grok-build-public-artifacts/cli/unified/agent-host-2.0.25-linux-x86_64.zst",
            ),
            digest: Some(Cow::Borrowed(
                "c5f054dd3010f244443a85b5638295385ea873b24fe53cab0247bb0fd6665f9f",
            )),
            bytes: Some(165_408_425),
            dir: "",
            strip: "",
        }],
    },
    Package {
        id: "opencode",
        version: "2.6.5",
        executable: "opencode",
        node: false,
        assets: &[Asset {
            url: Cow::Borrowed(
                "https://github.com/anomalyco/opencode/releases/download/v2.6.5/opencode-linux-x64-baseline.tar.gz",
            ),
            digest: Some(Cow::Borrowed(
                "cf5c94301005eb2691aa526a1fb5f2295ad87cea960b8c10af1efa3e0857c668",
            )),
            bytes: Some(129_894_868),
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
        if !dir.symlink_metadata().ok()?.is_dir() || !dir.join(self.executable).is_file() {
            return None;
        }
        let mut installed =
            config::load_json::<Option<Installed>>(&dir.join("installed.json"), 4096)
                .ok()
                .flatten()?;
        if self.node {
            for dir in [node_dir(root), root.join(PREVIOUS_NODE_DIR)] {
                installed.bytes += [dir.join("bin/node"), dir.join("LICENSE")]
                    .iter()
                    .filter_map(|file| file.metadata().ok())
                    .map(|meta| meta.len())
                    .sum::<u64>();
            }
        }
        Some(installed)
    }

    pub fn release(&'static self) -> Release {
        Release {
            package: self,
            version: Cow::Borrowed(self.version),
            assets: Cow::Borrowed(self.assets),
            expanded: (self.id == "grok").then_some((
                339_821_208,
                Cow::Borrowed("beab55874d800d0c12946f349f2508e83c64cf4773c03f377611dafcf30e6f6f"),
            )),
        }
    }

    pub(crate) fn needs_runtime(&self, root: &Path) -> bool {
        self.node && !node_path(root).is_file()
    }

    pub fn catalog_update(&'static self, root: &Path, installed: &str) -> Option<Release> {
        if updates::is_newer(self.version, installed) {
            Some(self.release())
        } else if self.needs_runtime(root) {
            Some(Release {
                package: self,
                version: Cow::Owned(installed.to_owned()),
                assets: Cow::Borrowed(&[]),
                expanded: None,
            })
        } else {
            None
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
    pub(crate) fn runtime_only(&self) -> bool {
        self.assets.is_empty()
    }

    pub(crate) fn applies_to(&self, root: &Path, installed: &str) -> bool {
        if self.runtime_only() {
            self.version == installed && self.package.needs_runtime(root)
        } else {
            updates::is_newer(&self.version, installed)
        }
    }

    pub fn assets(&self, root: &Path) -> impl Iterator<Item = &Asset> {
        self.package
            .needs_runtime(root)
            .then_some(&NODE)
            .into_iter()
            .chain(self.assets.iter())
    }

    pub fn download_size(&self, root: &Path) -> Option<u64> {
        self.assets(root).map(|asset| asset.bytes).sum()
    }
}

fn node_dir(root: &Path) -> PathBuf {
    root.join(format!("node-{NODE_VERSION}"))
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
                && release.applies_to(root, expected),
            "The installed agent changed. Reopen Agents to review the update."
        );
    } else {
        ensure!(
            !release.runtime_only() && package.installed(root).is_none(),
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
                    format!("node-v{NODE_VERSION}-linux-x64/bin/node"),
                    format!("node-v{NODE_VERSION}-linux-x64/LICENSE"),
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
    if release.runtime_only() {
        let node = new_node.context("Missing Node runtime")?;
        publish_node(root, &stage, node)?;
        return Ok(());
    }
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
            publish_node(root, &stage, node)?;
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

fn publish_node(root: &Path, stage: &tempfile::TempDir, node: PathBuf) -> Result<()> {
    ensure!(node.join("bin/node").is_file(), "Missing Node executable");
    let destination = node_dir(root);
    let backup = match destination.symlink_metadata() {
        Ok(meta) => {
            ensure!(meta.is_dir(), "The Node runtime directory was replaced");
            let backup = tempfile::tempdir_in(root)?;
            fs::rename(&destination, backup.path().join("runtime"))?;
            Some(backup)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if let Err(error) = fs::rename(node, &destination) {
        if let Some(backup) = backup
            && fs::rename(backup.path().join("runtime"), destination).is_err()
        {
            let recovery = backup.keep();
            bail!(
                "Could not restore the Node runtime. It is preserved in {}",
                recovery.display()
            );
        }
        return Err(error.into());
    }
    let previous = root.join(PREVIOUS_NODE_DIR);
    if previous.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
        let _ = fs::rename(previous, stage.path().join("retired-runtime"));
    }
    Ok(())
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
    {
        for (dir, name) in [
            (node_dir(root), "runtime"),
            (root.join(PREVIOUS_NODE_DIR), "retired-runtime"),
        ] {
            if dir.symlink_metadata().is_ok_and(|meta| meta.is_dir()) {
                fs::rename(dir, trash.path().join(name))?;
            }
        }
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
        ensure!(
            !package.needs_runtime(&root),
            "Update this agent to install its Node {NODE_VERSION} runtime"
        );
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

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn installed_gemini_can_upgrade_only_its_runtime() -> Result<()> {
        let folder = tempfile::tempdir()?;
        let locations = config::Locations {
            config: folder.path().join("config.toml"),
            state: folder.path().join("state"),
        };
        let config = config::Config::load(&locations.config)?;
        let package = package("gemini").unwrap();
        let root = managed_root(&locations);
        let script = package.install_path(&root).join(package.executable);
        fs::create_dir_all(script.parent().unwrap())?;
        fs::write(&script, "Gemini fixture")?;
        let legacy = root.join(PREVIOUS_NODE_DIR);
        fs::create_dir_all(legacy.join("bin"))?;
        fs::write(legacy.join("bin/node"), "Old fixture runtime")?;
        config::save_json(
            &package.install_path(&root).join("installed.json"),
            &Installed {
                version: package.version.into(),
                bytes: 14,
            },
        )?;

        assert!(package.installed(&root).is_some());
        let release = package.catalog_update(&root, package.version).unwrap();
        assert!(release.runtime_only() && release.applies_to(&root, package.version));
        let urls: Vec<_> = release.assets(&root).map(|asset| &asset.url).collect();
        assert_eq!(urls, [&NODE.url]);
        assert!(resolve(&config, &locations, "gemini", folder.path(), None).is_err());

        let stage = tempfile::tempdir_in(&root)?;
        let staged = stage.path().join("node");
        fs::create_dir_all(staged.join("bin"))?;
        fs::write(staged.join("bin/node"), "Updated fixture runtime")?;
        publish_node(&root, &stage, staged)?;
        let (spec, native) = resolve(&config, &locations, "gemini", folder.path(), None)?;
        assert!(!native);
        assert_eq!(spec.executable, node_path(&root));
        assert_eq!(fs::read_to_string(script)?, "Gemini fixture");
        assert!(!legacy.exists());
        assert!(package.catalog_update(&root, package.version).is_none());
        Ok(())
    }
}
