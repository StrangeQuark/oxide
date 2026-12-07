use oxide_ide::{
    agents::{backend::Launch, events::Event, install, manager::AgentManager},
    config::{Config, Locations},
    workspace::Workspace,
};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

#[tokio::test]
#[ignore = "downloads the selected official agent into disposable storage; needs internet"]
async fn official_managed_download_and_handshake() -> anyhow::Result<()> {
    let id = std::env::var("OXIDE_VERIFY_MANAGED_AGENT")?;
    let package =
        install::package(&id).ok_or_else(|| anyhow::anyhow!("Unsupported managed agent"))?;
    let home = tempfile::tempdir()?;
    let workspace_dir = home.path().join("workspace");
    std::fs::create_dir(&workspace_dir)?;
    let workspace = Workspace::open(&workspace_dir)?;
    let locations = Locations {
        config: home.path().join("config.toml"),
        state: home.path().join("state"),
    };
    let config = Config::load(&locations.config)?;
    let root = install::managed_root(&locations);
    install::install(
        &root,
        &package.release(),
        None,
        CancellationToken::new(),
        |_, _| {},
    )
    .await?;
    let installed = package
        .installed(&root)
        .ok_or_else(|| anyhow::anyhow!("Agent was not installed"))?;
    assert_eq!(installed.version, package.version);
    let (mut spec, native) = install::resolve(&config, &locations, &id, &workspace.root, None)?;
    if native {
        assert_eq!(
            spec.environment().get(std::ffi::OsStr::new("CODEX_HOME")),
            Some(&locations.state.join("codex-home").into_os_string())
        );
    }
    spec.env_from.clear();
    for key in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "CLAUDE_CONFIG_DIR",
        "GROK_HOME",
    ] {
        spec.env
            .insert(key.into(), home.path().display().to_string());
    }
    let lease = install::launch_lease(&locations, &spec)?;
    assert!(
        install::remove(&root, package).is_err(),
        "Removal must wait for a live launch lease"
    );
    let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
    manager.start_backend(
        1,
        Launch {
            spec,
            workspace,
            restore: None,
            idle: None,
            terminal_auth: true,
        },
        native,
        lease,
    )?;
    let outcome = tokio::time::timeout(Duration::from_secs(45), async {
        while let Some((_, event)) = manager.rx.recv().await {
            match event {
                Event::Connected { version, auth, .. } => {
                    println!("{id} {} handshake · {version} · {} advertised authentication methods · {} installed bytes", installed.version, auth.len(), installed.bytes);
                    return Ok(());
                }
                Event::Disconnected(reason) => anyhow::bail!("{}", reason.as_deref().unwrap_or("Agent disconnected")),
                _ => {}
            }
        }
        anyhow::bail!("Agent event channel closed")
    }).await;
    manager.close(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some((_, event)) = manager.rx.recv().await {
            if matches!(event, Event::Disconnected(_)) {
                break;
            }
        }
    })
    .await?;
    while manager.profile_running(&id) {
        tokio::task::yield_now().await;
    }
    install::remove(&root, package)?;
    assert!(package.installed(&root).is_none());
    outcome?
}
