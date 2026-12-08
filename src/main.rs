use anyhow::{Context, Result, bail};
use oxide_ide::{app, config, workspace};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new("--auth-terminal")) {
        let profile = args.next().context("Missing login profile")?;
        let root = PathBuf::from(args.next().context("Missing login workspace")?);
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--")) {
            bail!("Missing login argument separator");
        }
        return auth_terminal(profile, root, args);
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--version")) {
        println!("Oxide {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if first.as_deref() == Some(std::ffi::OsStr::new("--help")) {
        println!("Usage: oxide [WORKSPACE_FOLDER]");
        return Ok(());
    }
    if args.next().is_some() {
        bail!("Usage: oxide [WORKSPACE_FOLDER]");
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Oxide")
            .with_decorations(false)
            .with_inner_size([1310.0, 822.0])
            .with_min_inner_size([860.0, 540.0]),
        ..Default::default()
    };
    eframe::run_native(
        "Oxide",
        options,
        Box::new(move |cc| Ok(Box::new(app::Ide::new(cc, first.map(PathBuf::from))?))),
    )
    .map_err(|error| anyhow::anyhow!("{error}"))
}

fn auth_terminal(
    profile: std::ffi::OsString,
    root: PathBuf,
    args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<()> {
    let locations = config::Locations::discover()?;
    let config = config::Config::load(&locations.config)?;
    let workspace = workspace::Workspace::open(&root)?;
    let id = profile.to_str().context("Invalid agent profile")?;
    let (spec, _) =
        oxide_ide::agents::install::resolve(&config, &locations, id, &workspace.root, None)?;
    let prefs: config::Preferences =
        config::load_json(&locations.state.join("preferences.json"), 512 * 1024)?;
    if !prefs.trusted.contains(&workspace.root) || !app::safe_auth_target(&spec.executable) {
        bail!("This workspace or executable is unavailable for terminal login");
    }
    let cwd = workspace.directory(spec.cwd.as_deref().unwrap_or(&workspace.root))?;
    let mut command = std::process::Command::new(spec.executable_path(&workspace.root)?);
    command
        .current_dir(cwd)
        .env_clear()
        .envs(spec.environment())
        .args(&spec.args)
        .args(args);
    command.envs(std::env::vars_os().filter_map(|(key, value)| {
        Some((
            key.to_str()?
                .strip_prefix("OXIDE_AUTH_OVERRIDE_")?
                .to_owned(),
            value,
        ))
    }));
    command.envs([("TERM", "xterm-256color"), ("COLORTERM", "truecolor")]);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec().into())
    }
    #[cfg(not(unix))]
    {
        std::process::exit(command.status()?.code().unwrap_or(1))
    }
}
