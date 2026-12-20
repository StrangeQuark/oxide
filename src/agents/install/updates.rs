use super::{Asset, NODE_VERSION, Package, Release, command};
use crate::process;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;
use std::{borrow::Cow, path::Path, time::Duration};
use tokio_util::sync::CancellationToken;

fn stable_version(value: &str) -> Option<[u32; 3]> {
    let mut parts = value.split('.');
    let mut version = [0; 3];
    for number in &mut version {
        let part = parts.next()?;
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

pub fn is_newer(candidate: &str, installed: &str) -> bool {
    stable_version(candidate)
        .zip(stable_version(installed))
        .is_some_and(|(candidate, installed)| candidate > installed)
}

pub async fn check(
    root: &Path,
    installed: Vec<(&'static Package, String)>,
    cancel: CancellationToken,
) -> Vec<Release> {
    let candidates = installed.into_iter().map(|(package, version)| {
        let cancel = cancel.clone();
        async move {
            let floor = if is_newer(package.version, &version) {
                package.version
            } else {
                &version
            };
            let upstream = match package.id {
                "codex" => github(package, "openai/codex", "rust-v", floor, &cancel).await,
                "claude" => {
                    github(
                        package,
                        "agentclientprotocol/claude-agent-acp",
                        "v",
                        floor,
                        &cancel,
                    )
                    .await
                }
                "opencode" => github(package, "anomalyco/opencode", "v", floor, &cancel).await,
                "gemini" => gemini(package, floor, &cancel).await,
                "grok" => grok(package, floor, &cancel).await,
                _ => Ok(None),
            };
            upstream
                .ok()
                .flatten()
                .or_else(|| package.catalog_update(root, &version))
        }
    });
    futures::future::join_all(candidates)
        .await
        .into_iter()
        .flatten()
        .collect()
}

async fn response(
    url: &str,
    head: bool,
    limit: usize,
    cancel: &CancellationToken,
) -> Result<Vec<u8>> {
    let mut curl = command("/usr/bin/curl");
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
        "--connect-timeout",
        "3",
        "--max-redirs",
        "5",
    ]);
    if head {
        curl.arg("--head");
    } else {
        curl.arg("--max-filesize").arg(limit.to_string());
    }
    let output =
        process::capture(curl.arg(url), limit, Duration::from_secs(8), cancel.clone()).await?;
    ensure!(output.success, "Could not retrieve agent release metadata");
    Ok(output.stdout)
}

async fn json(url: &str, cancel: &CancellationToken) -> Result<Value> {
    Ok(serde_json::from_slice(
        &response(url, false, 2 * 1024 * 1024, cancel).await?,
    )?)
}

async fn size(url: &str, cancel: &CancellationToken) -> Result<u64> {
    let headers = response(url, true, 16 * 1024, cancel).await?;
    let last = std::str::from_utf8(&headers)?
        .trim_end()
        .rsplit("\r\n\r\n")
        .next()
        .unwrap_or("");
    let size = last.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse::<u64>().ok())
            .flatten()
    });
    valid_size(size)
}

fn valid_size(size: Option<u64>) -> Result<u64> {
    size.filter(|value| (1..=2 * 1024 * 1024 * 1024).contains(value))
        .context("Missing or invalid agent download size")
}

fn sha256(digest: &str) -> Result<String> {
    ensure!(
        digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "Invalid release checksum"
    );
    Ok(digest.to_ascii_lowercase())
}

async fn github(
    package: &'static Package,
    repo: &str,
    prefix: &str,
    installed: &str,
    cancel: &CancellationToken,
) -> Result<Option<Release>> {
    let metadata = json(
        &format!("https://api.github.com/repos/{repo}/releases/latest"),
        cancel,
    )
    .await?;
    github_release(package, repo, prefix, installed, &metadata)
}

fn github_release(
    package: &'static Package,
    repo: &str,
    prefix: &str,
    installed: &str,
    metadata: &Value,
) -> Result<Option<Release>> {
    let tag = metadata["tag_name"]
        .as_str()
        .context("Missing release tag")?;
    let version = tag.strip_prefix(prefix).context("Unexpected release tag")?;
    if metadata["prerelease"] != false
        || metadata["draft"] != false
        || !is_newer(version, installed)
    {
        return Ok(None);
    }
    let mut asset = package.assets[0].clone();
    let filename = asset
        .url
        .rsplit('/')
        .next()
        .context("Missing package filename")?;
    let metadata = metadata["assets"]
        .as_array()
        .and_then(|assets| {
            assets
                .iter()
                .find(|candidate| candidate["name"] == filename && candidate["state"] == "uploaded")
        })
        .context("This release has no matching Linux package")?;
    let url = format!("https://github.com/{repo}/releases/download/{tag}/{filename}");
    ensure!(
        metadata["browser_download_url"] == url,
        "Unexpected package URL"
    );
    asset.bytes = Some(valid_size(metadata["size"].as_u64())?);
    let digest = metadata["digest"]
        .as_str()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .context("This release has no SHA-256 checksum")?;
    asset.digest = Some(Cow::Owned(sha256(digest)?));
    asset.url = Cow::Owned(url);
    Ok(Some(Release {
        package,
        version: Cow::Owned(version.into()),
        assets: Cow::Owned(vec![asset]),
        expanded: None,
    }))
}

async fn gemini(
    package: &'static Package,
    installed: &str,
    cancel: &CancellationToken,
) -> Result<Option<Release>> {
    let metadata = json(
        "https://registry.npmjs.org/@google%2fgemini-cli/latest",
        cancel,
    )
    .await?;
    let version = metadata["version"]
        .as_str()
        .context("Missing Gemini CLI version")?;
    if !is_newer(version, installed) {
        return Ok(None);
    }
    ensure!(
        metadata["bin"]["gemini"] == package.executable,
        "Unexpected Gemini CLI layout"
    );
    let node = metadata["engines"]["node"]
        .as_str()
        .and_then(|value| value.strip_prefix(">="))
        .map(str::trim);
    ensure!(
        node.and_then(|value| stable_version(value)
            .or_else(|| value.parse::<u32>().ok().map(|major| [major, 0, 0])))
            .zip(stable_version(NODE_VERSION))
            .is_some_and(|(minimum, bundled)| minimum <= bundled),
        "Gemini CLI requires a different Node version"
    );
    let dependencies = &metadata["optionalDependencies"];
    let pty_version = dependencies["@lydell/node-pty"]
        .as_str()
        .context("Missing Gemini PTY dependency")?;
    let native_version = dependencies["@lydell/node-pty-linux-x64"]
        .as_str()
        .context("Missing Gemini Linux PTY dependency")?;
    ensure!(
        stable_version(pty_version).is_some() && stable_version(native_version).is_some(),
        "Unsupported Gemini PTY dependency range"
    );
    let pty_url = format!("https://registry.npmjs.org/@lydell%2fnode-pty/{pty_version}");
    let native_url =
        format!("https://registry.npmjs.org/@lydell%2fnode-pty-linux-x64/{native_version}");
    let (pty, native) = tokio::try_join!(json(&pty_url, cancel), json(&native_url, cancel))?;
    let assets = vec![
        npm_asset(&metadata, "@google/gemini-cli", version, "")?,
        npm_asset(
            &pty,
            "@lydell/node-pty",
            pty_version,
            "node_modules/@lydell/node-pty",
        )?,
        npm_asset(
            &native,
            "@lydell/node-pty-linux-x64",
            native_version,
            "node_modules/@lydell/node-pty-linux-x64",
        )?,
    ];
    Ok(Some(Release {
        package,
        version: Cow::Owned(version.into()),
        assets: Cow::Owned(assets),
        expanded: None,
    }))
}

fn npm_asset(metadata: &Value, name: &str, version: &str, dir: &'static str) -> Result<Asset> {
    let basename = name
        .rsplit('/')
        .next()
        .context("Missing npm package name")?;
    let url = format!("https://registry.npmjs.org/{name}/-/{basename}-{version}.tgz");
    ensure!(
        metadata["name"] == name
            && metadata["version"] == version
            && metadata["dist"]["tarball"] == url,
        "Unexpected npm package"
    );
    let digest = metadata["dist"]["integrity"]
        .as_str()
        .and_then(|value| value.strip_prefix("sha512-"))
        .context("This npm package has no SHA-512 checksum")?;
    let bytes = STANDARD.decode(digest)?;
    ensure!(bytes.len() == 64, "Invalid npm checksum");
    let digest = bytes
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Ok(Asset {
        url: Cow::Owned(url),
        digest: Some(Cow::Owned(digest)),
        bytes: None,
        dir,
        strip: "1",
    })
}

async fn grok(
    package: &'static Package,
    installed: &str,
    cancel: &CancellationToken,
) -> Result<Option<Release>> {
    const FEED: &str = "https://storage.googleapis.com/grok-build-public-artifacts/cli/unified";
    let latest = response(&format!("{FEED}/latest"), false, 256, cancel).await?;
    let version = std::str::from_utf8(&latest)?.trim();
    if !is_newer(version, installed) {
        return Ok(None);
    }
    let object = format!("agent-host-{version}-linux-x86_64");
    let plain = format!("{FEED}/{object}");
    let archive = format!("{plain}.zst");
    let checksum = format!("{plain}.sha256");
    let (bytes, expanded, checksum) = tokio::try_join!(
        size(&archive, cancel),
        size(&plain, cancel),
        response(&checksum, false, 512, cancel),
    )?;
    let mut fields = std::str::from_utf8(&checksum)?.split_ascii_whitespace();
    let digest = sha256(fields.next().context("Missing Grok checksum")?)?;
    ensure!(
        fields.next() == Some(object.as_str()),
        "Unexpected Grok checksum filename"
    );
    Ok(Some(Release {
        package,
        version: Cow::Owned(version.into()),
        assets: Cow::Owned(vec![Asset {
            url: Cow::Owned(archive),
            digest: None,
            bytes: Some(bytes),
            dir: "",
            strip: "",
        }]),
        expanded: Some((expanded, Cow::Owned(digest))),
    }))
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn stable_updates_compare_numerically_and_reject_prereleases() {
        assert!(is_newer("0.174.0", "0.9.0"));
        assert!(!is_newer("0.174.0", "0.174.0"));
        assert!(!is_newer("0.174.0", "0.175.0"));
        assert!(!is_newer("0.176.0-alpha.26", "0.174.0"));
    }

    #[test]
    fn github_update_requires_the_expected_asset_and_publisher_digest() -> Result<()> {
        let package = super::super::package("codex").unwrap();
        let filename = "codex-app-server-package-x86_64-unknown-linux-musl.tar.zst";
        let url =
            format!("https://github.com/openai/codex/releases/download/rust-v0.175.0/{filename}");
        let mut metadata = json!({
            "tag_name": "rust-v0.175.0", "draft": false, "prerelease": false,
            "assets": [{"name": filename, "state":"uploaded", "size": 1234, "browser_download_url": url,
                "digest": format!("sha256:{}", "a".repeat(64))}]
        });
        let select = |metadata: &Value| {
            github_release(package, "openai/codex", "rust-v", "0.174.0", metadata)
        };
        let release = select(&metadata)?.context("Expected a stable update")?;
        assert_eq!(release.version, "0.175.0");
        assert_eq!(release.assets[0].bytes, Some(1234));
        let digest = metadata["assets"][0]["digest"].take();
        assert!(select(&metadata).is_err());
        metadata["assets"][0]["digest"] = digest;
        metadata["assets"][0]["browser_download_url"] =
            json!("https://example.invalid/archive.tar.zst");
        assert!(select(&metadata).is_err());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "checks the five official release feeds over HTTPS"]
    async fn official_update_feeds_offer_compatible_packages() -> Result<()> {
        let cancel = CancellationToken::new();
        let get = |id| super::super::package(id).unwrap();
        let (codex, claude, opencode, gemini, grok) = tokio::try_join!(
            github(get("codex"), "openai/codex", "rust-v", "0.0.0", &cancel),
            github(
                get("claude"),
                "agentclientprotocol/claude-agent-acp",
                "v",
                "0.0.0",
                &cancel
            ),
            github(get("opencode"), "anomalyco/opencode", "v", "0.0.0", &cancel),
            gemini(get("gemini"), "0.0.0", &cancel),
            grok(get("grok"), "0.0.0", &cancel),
        )?;
        for candidate in [codex, claude, opencode, gemini, grok] {
            let release = candidate.context("No stable release was reported")?;
            println!("{} {}", release.package.id, release.version);
        }
        Ok(())
    }
}
