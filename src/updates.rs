use crate::{config, process};
use anyhow::{Context, Result, ensure};
use semver::Version;
use serde_json::Value;
use std::{
    fs::{self, File, Metadata},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const REPOSITORY: &str = "https://github.com/StrangeQuark/oxide";
const LATEST: &str = "https://api.github.com/repos/StrangeQuark/oxide/releases/latest";
const PACKAGE_LIMIT: u64 = 128 * 1024 * 1024;

#[derive(Clone)]
pub struct Offer {
    pub version: Version,
    install: Option<(Target, Asset)>,
}

impl Offer {
    pub fn release_page(&self) -> String {
        format!("{REPOSITORY}/releases/tag/v{}", self.version)
    }

    pub fn install_description(&self) -> &'static str {
        match self.install.as_ref().map(|(target, _)| target) {
            Some(Target::Deb) => {
                "Oxide will download and verify the .deb, then ask for administrator approval to install it."
            }
            Some(Target::AppImage(_)) => {
                "Oxide will download and verify the update, then replace this AppImage."
            }
            Some(Target::Tarball(_)) => {
                "Oxide will download and verify the update, then replace the executable in this extracted release."
            }
            None => "Open the release page in your browser to get the new version.",
        }
    }

    pub fn can_install(&self) -> bool {
        self.install.is_some()
    }
}

#[derive(Clone)]
enum Target {
    AppImage(Portable),
    Tarball(Portable),
    Deb,
}

#[derive(Clone)]
struct Portable {
    path: PathBuf,
    original: Metadata,
}

impl Portable {
    fn new(path: PathBuf) -> Option<Self> {
        let original = fs::metadata(&path).ok()?;
        original.is_file().then_some(Self { path, original })
    }
}

#[derive(Clone)]
struct Asset {
    filename: String,
    bytes: u64,
    digest: String,
}

pub enum Installed {
    Restart(Version),
    ManualDeb { path: PathBuf, reason: String },
}

pub async fn check() -> Result<Option<Offer>> {
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        return Ok(None);
    }
    let installed = Version::parse(env!("CARGO_PKG_VERSION"))?;
    offer_for(&installed, install_target().await).await
}

async fn offer_for(installed: &Version, target: Option<Target>) -> Result<Option<Offer>> {
    let output = checked(
        curl().args(["--max-filesize", "262144", LATEST]),
        256 * 1024,
        Duration::from_secs(8),
    )
    .await?;
    let metadata: Value = serde_json::from_slice(&output)?;
    let Some(version) = newer_release(&metadata, installed) else {
        return Ok(None);
    };
    let install = target.and_then(|target| {
        let asset = release_asset(&metadata, &version, &target)?;
        Some((target, asset))
    });
    Ok(Some(Offer { version, install }))
}

fn newer_release(metadata: &Value, installed: &Version) -> Option<Version> {
    if metadata["draft"] != false || metadata["prerelease"] != false {
        return None;
    }
    let version = Version::parse(metadata["tag_name"].as_str()?.strip_prefix('v')?).ok()?;
    (version.pre.is_empty() && version.cmp_precedence(installed).is_gt()).then_some(version)
}

fn archive_root(version: &Version) -> String {
    format!("oxide-{version}-linux-x86_64")
}

fn release_asset(metadata: &Value, version: &Version, target: &Target) -> Option<Asset> {
    let filename = match target {
        Target::AppImage(_) => format!("{}.AppImage", archive_root(version)),
        Target::Tarball(_) => format!("{}.tar.gz", archive_root(version)),
        Target::Deb => format!("oxide_{version}_amd64.deb"),
    };
    let asset = metadata["assets"]
        .as_array()?
        .iter()
        .find(|asset| asset["name"] == filename && asset["state"] == "uploaded")?;
    let bytes = asset["size"]
        .as_u64()
        .filter(|size| (1..=PACKAGE_LIMIT).contains(size))?;
    let digest = asset["digest"].as_str()?.strip_prefix("sha256:")?;
    (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| Asset {
        filename,
        bytes,
        digest: digest.to_ascii_lowercase(),
    })
}

async fn install_target() -> Option<Target> {
    let exe = std::env::current_exe().ok()?;
    if let Some(image) = appimage_target(&exe) {
        return Some(Target::AppImage(image));
    }
    if exe == Path::new("/usr/bin/oxide") && installed_deb().await.is_ok() {
        return Some(Target::Deb);
    }
    let dir = exe.parent()?;
    if exe.file_name()? == "oxide"
        && dir.join("third-party/licenses.txt").is_file()
        && dir.join("config.example.toml").is_file()
    {
        return Portable::new(exe).map(Target::Tarball);
    }
    None
}

fn appimage_target(exe: &Path) -> Option<Portable> {
    let dir = PathBuf::from(std::env::var_os("APPDIR")?);
    if dir.join("usr/bin/oxide").canonicalize().ok()? != exe {
        return None;
    }
    let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
    if !image.is_absolute() {
        return None;
    }
    let image = image.canonicalize().ok()?;
    let mut file = File::open(&image).ok()?;
    let original = file.metadata().ok()?;
    if !original.is_file() {
        return None;
    }
    let mut header = [0; 11];
    file.read_exact(&mut header).ok()?;
    (&header[..4] == b"\x7fELF" && &header[8..] == b"AI\x02").then_some(Portable {
        path: image,
        original,
    })
}

async fn installed_deb() -> Result<()> {
    let output = checked(
        tool("/usr/bin/dpkg-query").args([
            "--show",
            "--showformat=${db:Status-Status} ${Version}",
            "oxide",
        ]),
        1024,
        Duration::from_secs(3),
    )
    .await?;
    let installed = std::str::from_utf8(&output)?.strip_prefix("installed ");
    let expected = env!("CARGO_PKG_VERSION").replacen('-', "~", 1);
    ensure!(
        installed == Some(expected.as_str()),
        "The installed Oxide package changed. Reopen Oxide before checking for another update."
    );
    Ok(())
}

pub async fn install(offer: Offer, state: PathBuf) -> Result<Installed> {
    let (target, asset) = offer
        .install
        .context("No verified package for this installation")?;
    let directory = std::path::absolute(state)?.join("updates");
    fs::create_dir_all(&directory)?;
    let stage = tempfile::tempdir_in(directory)?;
    let package = stage.path().join(&asset.filename);
    let url = format!(
        "{REPOSITORY}/releases/download/v{}/{}",
        offer.version, asset.filename
    );
    checked(
        curl()
            .arg("--max-filesize")
            .arg(asset.bytes.to_string())
            .arg("--output")
            .arg(&package)
            .arg(url),
        8192,
        Duration::from_secs(300),
    )
    .await?;
    verify(&package, &asset).await?;

    match target {
        Target::AppImage(image) => {
            replace_portable(image, |destination| {
                std::io::copy(&mut File::open(package)?, destination)?;
                Ok(())
            })?;
        }
        Target::Tarball(binary) => {
            // Write only the executable from the verified archive. Nothing is extracted by path.
            let payload = checked(
                tool("/usr/bin/tar")
                    .args(["--extract", "--gzip", "--to-stdout", "--file"])
                    .arg(package)
                    .arg("--")
                    .arg(format!("{}/oxide", archive_root(&offer.version))),
                PACKAGE_LIMIT as usize,
                Duration::from_secs(30),
            )
            .await?;
            ensure!(
                payload.starts_with(b"\x7fELF"),
                "The release archive has no Oxide executable"
            );
            replace_portable(binary, |destination| Ok(destination.write_all(&payload)?))?;
        }
        Target::Deb => {
            installed_deb().await?;
            // The package must remain available to apt if the Oxide window is closed.
            let dir = stage.keep();
            let outcome = tool("/usr/bin/pkexec")
                .args([
                    "--disable-internal-agent",
                    "/usr/bin/apt-get",
                    "-y",
                    "--no-remove",
                    "install",
                    "--",
                ])
                .arg(&package)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            match outcome {
                Ok(status) if status.success() => {
                    let _ = fs::remove_dir_all(dir);
                }
                outcome => {
                    let reason = match outcome {
                        Ok(status) if status.code() == Some(126) => {
                            "Administrator approval was canceled.".into()
                        }
                        Ok(_) => {
                            "The system package installer could not complete the update.".into()
                        }
                        Err(error) => {
                            format!("The system package installer could not start. {error}")
                        }
                    };
                    return Ok(Installed::ManualDeb {
                        path: package,
                        reason,
                    });
                }
            }
        }
    }
    Ok(Installed::Restart(offer.version))
}

async fn verify(package: &Path, asset: &Asset) -> Result<()> {
    ensure!(
        fs::metadata(package)?.len() == asset.bytes,
        "The downloaded package size does not match the release"
    );
    let output = checked(
        tool("/usr/bin/sha256sum")
            .args(["--zero", "--"])
            .arg(package),
        8192,
        Duration::from_secs(20),
    )
    .await?;
    ensure!(
        output.split(|byte| *byte == b' ').next() == Some(asset.digest.as_bytes()),
        "The downloaded package checksum does not match the release"
    );
    Ok(())
}

#[cfg(unix)]
fn replace_portable(target: Portable, write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    let old = File::open(&target.path)?;
    old.try_lock()
        .context("Another Oxide window is updating this installation")?;
    let result = replace_locked_portable(target, &old, write);
    // A concurrently spawned subprocess can briefly inherit the descriptor before exec.
    let unlocked = old.unlock();
    result?;
    unlocked.context("Could not release the Oxide installation lock")
}

#[cfg(unix)]
fn replace_locked_portable(
    target: Portable,
    old: &File,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let current = old.metadata()?;
    ensure!(
        (current.dev(), current.ino()) == (target.original.dev(), target.original.ino())
            && current.len() == target.original.len()
            && current.modified()? == target.original.modified()?,
        "The Oxide installation changed. Reopen Oxide before checking for another update."
    );
    let parent = target
        .path
        .parent()
        .context("Missing installation directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)
        .context("Could not write to the Oxide installation directory")?;
    write(staged.as_file_mut())?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(current.mode() & 0o777))?;
    staged.as_file().sync_all()?;
    let on_disk = fs::symlink_metadata(&target.path)?;
    ensure!(
        (on_disk.dev(), on_disk.ino()) == (current.dev(), current.ino()),
        "Another Oxide window already updated this installation"
    );
    staged
        .persist(target.path)
        .context("Could not replace the Oxide installation")?;
    Ok(())
}

#[cfg(not(unix))]
fn replace_portable(_target: Portable, _write: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    anyhow::bail!("Portable installation updates require Linux")
}

fn tool(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .env_clear()
        .envs(config::baseline_env())
        .env("PATH", "/usr/bin:/bin")
        .current_dir("/");
    command
}

fn curl() -> Command {
    let mut curl = tool("/usr/bin/curl");
    curl.args([
        "--disable",
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "5",
        "--connect-timeout",
        "4",
    ]);
    curl
}

async fn checked(command: &mut Command, limit: usize, timeout: Duration) -> Result<Vec<u8>> {
    let output = process::capture(command, limit, timeout, CancellationToken::new()).await?;
    ensure!(
        output.success,
        "{} failed. {}",
        command.as_std().get_program().to_string_lossy(),
        String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(400)
            .collect::<String>()
    );
    Ok(output.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_offers_a_newer_stable_release() -> Result<()> {
        let installed = Version::parse("0.9.0")?;
        let mut metadata = json!({"tag_name": "v0.10.0", "draft": false, "prerelease": false});
        let select = |metadata: &Value| newer_release(metadata, &installed);
        assert_eq!(select(&metadata), Some(Version::parse("0.10.0")?));
        metadata["draft"] = true.into();
        assert!(select(&metadata).is_none());
        metadata["draft"] = false.into();
        metadata["prerelease"] = true.into();
        assert!(select(&metadata).is_none());
        metadata["prerelease"] = false.into();
        for tag in ["v0.10.0-rc.1", "v0.9.0+rebuilt", "v0.8.0", "v../../latest"] {
            metadata["tag_name"] = tag.into();
            assert!(select(&metadata).is_none(), "{tag}");
        }
        Ok(())
    }

    #[test]
    fn matches_only_verified_assets_for_the_installation_format() -> Result<()> {
        let staging = tempfile::NamedTempFile::new()?;
        let portable = Portable::new(staging.path().to_owned()).unwrap();
        let version = Version::parse("0.10.0")?;
        let targets = [
            (
                Target::AppImage(portable.clone()),
                "oxide-0.10.0-linux-x86_64.AppImage",
            ),
            (
                Target::Tarball(portable),
                "oxide-0.10.0-linux-x86_64.tar.gz",
            ),
            (Target::Deb, "oxide_0.10.0_amd64.deb"),
        ];
        for (target, filename) in targets {
            let mut metadata = json!({"assets": [
                {"name": filename, "state": "uploaded", "size": 100, "digest": format!("sha256:{}", "a".repeat(64))},
                {"name": "wrong-package", "state": "uploaded", "size": 100, "digest": format!("sha256:{}", "b".repeat(64))}
            ]});
            assert_eq!(
                release_asset(&metadata, &version, &target)
                    .unwrap()
                    .filename,
                filename
            );
            metadata["assets"][0]["digest"] = Value::Null;
            assert!(release_asset(&metadata, &version, &target).is_none());
        }
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn portable_install_leaves_the_current_version_intact_until_replacement() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("oxide");
        fs::write(&path, b"original")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
        let target = Portable::new(path.clone()).unwrap();
        let opened = File::open(&path)?;
        let failed = replace_portable(target.clone(), |file| {
            file.write_all(b"partial update")?;
            anyhow::bail!("interrupted")
        });
        assert!(failed.is_err());
        assert_eq!(fs::read(&path)?, b"original");
        replace_portable(target.clone(), |file| Ok(file.write_all(b"new release")?))?;
        assert_eq!(fs::read(&path)?, b"new release");
        assert_eq!(opened.metadata()?.len(), 8);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o755);
        assert!(replace_portable(target, |file| Ok(file.write_all(b"stale")?)).is_err());
        assert_eq!(fs::read(&path)?, b"new release");
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn rejects_a_truncated_or_modified_package() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let asset = Asset {
            filename: "oxide-test-package".into(),
            bytes: 3,
            digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        };
        fs::write(file.path(), b"abc")?;
        verify(file.path(), &asset).await?;
        fs::write(file.path(), b"ab")?;
        assert!(verify(file.path(), &asset).await.is_err());
        fs::write(file.path(), b"bad")?;
        assert!(verify(file.path(), &asset).await.is_err());
        Ok(())
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[tokio::test]
    #[ignore = "downloads official Oxide packages into disposable installations"]
    async fn published_portable_packages_update_in_place() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir()?;
        for appimage in [true, false] {
            let path = dir
                .path()
                .join(if appimage { "Oxide.AppImage" } else { "oxide" });
            fs::write(&path, b"fixture executable")?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755))?;
            let portable = Portable::new(path.clone()).unwrap();
            let target = if appimage {
                Target::AppImage(portable)
            } else {
                Target::Tarball(portable)
            };
            let offer = offer_for(&Version::new(0, 0, 0), Some(target))
                .await?
                .context("Expected a published Oxide release")?;
            let expected = format!("Oxide {}", offer.version);
            let result = install(offer, dir.path().to_owned()).await?;
            assert!(matches!(result, Installed::Restart(_)));
            let mut version = Command::new(&path);
            if appimage {
                version.arg("--appimage-extract-and-run");
            }
            let installed =
                checked(version.arg("--version"), 1024, Duration::from_secs(20)).await?;
            assert_eq!(std::str::from_utf8(&installed)?.trim(), expected);
        }
        Ok(())
    }
}
