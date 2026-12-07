//! Opt-in smoke runner for the five external agents. The default test suite is
//! deterministic and never starts a provider or submits a billable prompt.
use oxide_ide::{
    agents::{
        backend::{Command, Launch},
        events::{Decision, Event, Interaction, Role, Update},
        manager::AgentManager,
    },
    config::Config,
    workspace::Workspace,
};
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

#[tokio::test]
#[ignore = "requires explicit agent selection and action; a prompt can consume provider credits"]
async fn live_provider() -> anyhow::Result<()> {
    let profile = std::env::var("OXIDE_LIVE_AGENT")?;
    let action = std::env::var("OXIDE_LIVE_ACTION")?;
    anyhow::ensure!(
        matches!(action.as_str(), "handshake" | "prompt" | "cancel" | "edit"),
        "Invalid live action"
    );
    if action != "handshake" {
        anyhow::ensure!(
            std::env::var("OXIDE_LIVE_ALLOW_CHARGES").as_deref() == Ok("yes"),
            "Set OXIDE_LIVE_ALLOW_CHARGES=yes to submit an external prompt"
        );
    }
    let folder = tempfile::tempdir()?;
    let mut workspace = Workspace::open(folder.path())?;
    let config_path = std::env::var_os("OXIDE_LIVE_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(|| folder.path().join("config.toml"));
    let config = Config::load(&config_path)?;
    let mut spec = config
        .agents
        .into_iter()
        .find(|spec| spec.id == profile)
        .ok_or_else(|| anyhow::anyhow!("Unknown agent profile {profile}"))?;
    if action == "handshake" && std::env::var_os("OXIDE_LIVE_CONFIG").is_none() {
        // Start with a disposable provider home and forward no credential environment.
        for key in [
            "HOME",
            "USERPROFILE",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "GROK_HOME",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
        ] {
            spec.env
                .insert(key.into(), folder.path().display().to_string());
        }
        spec.env_from.clear();
        if profile == "grok" {
            spec.args.insert(0, "--no-auto-update".into());
        }
    }
    if let Some(path) = std::env::var_os("OXIDE_LIVE_WORKSPACE") {
        workspace = Workspace::open(&PathBuf::from(path))?;
    } else {
        std::fs::write(workspace.root.join("fixture.txt"), "Original fixture\n")?;
    }
    println!(
        "Provider {profile} executable {}",
        spec.executable_path(&workspace.root)?.display()
    );
    println!("Workspace {}", workspace.root.display());
    let restore = std::env::var("OXIDE_LIVE_RESTORE").ok();
    let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
    manager.start(
        1,
        Launch {
            spec,
            workspace: workspace.clone(),
            restore,
            idle: None,
            terminal_auth: false,
        },
    )?;
    let exercise = async {
        let mut chunks = 0;
        let mut cancelled = false;
        loop {
            let (_, event) = manager
                .rx
                .recv()
                .await
                .ok_or_else(|| anyhow::anyhow!("Agent event channel closed"))?;
            match event {
                Event::Connected {
                    version,
                    capabilities,
                    auth,
                } => {
                    println!(
                        "ACP v1 {version}; load={} list={} image={} authentication methods={}",
                        capabilities.load,
                        capabilities.list,
                        capabilities.image,
                        auth.len()
                    );
                    if action == "handshake" {
                        return Ok(());
                    }
                }
                Event::Ready { id, settings, .. } => {
                    println!("Session {id}");
                    for option in settings {
                        println!("{} · {} options", option.label, option.choices.len());
                    }
                    let prompt = match action.as_str() {
                        "edit" => {
                            "With my approval, update fixture.txt to contain 'Edited by agent', and run pwd to verify the working directory."
                        }
                        "cancel" => {
                            "Write a long numbered list in the conversation only. Do not use tools or edit files."
                        }
                        _ => {
                            "Reply with the word 'oxide' in this conversation only. Do not use tools or edit files."
                        }
                    };
                    manager.send(
                        1,
                        Command::Prompt {
                            text: prompt.into(),
                            attachments: Vec::new(),
                        },
                    )?;
                }
                Event::Update(Update::Message(message)) if message.role == Role::Agent => {
                    chunks += 1;
                    if action == "cancel" && !cancelled {
                        manager.send(1, Command::Stop)?;
                        cancelled = true;
                    }
                }
                Event::Question(question) => {
                    let offered = match question.request {
                        Interaction::Permission {
                            title,
                            options,
                            details,
                        } => {
                            println!("{title}\n{details}");
                            for (i, option) in options.iter().enumerate() {
                                println!("{i} · {}", option.label);
                            }
                            options
                        }
                        Interaction::Terminal {
                            command,
                            args,
                            cwd,
                            env,
                        } => {
                            println!(
                                "{command:?} {args:?} in {} (environment overrides: {:?})",
                                cwd.display(),
                                env.keys().collect::<Vec<_>>()
                            );
                            Vec::new()
                        }
                        Interaction::Form { message, .. } => {
                            println!("Form requires the desktop UI · {message}");
                            let _ = question.answer.send(Decision::Cancel);
                            continue;
                        }
                    };
                    let decision = if action != "edit" {
                        Decision::Cancel
                    } else {
                        print!(
                            "Type the offered option number, 'run' for a terminal, or press Enter to deny: "
                        );
                        io::stdout().flush()?;
                        let mut choice = String::new();
                        io::stdin().read_line(&mut choice)?;
                        if choice.trim() == "run" && offered.is_empty() {
                            Decision::Allow
                        } else {
                            choice
                                .trim()
                                .parse::<usize>()
                                .ok()
                                .and_then(|index| offered.get(index))
                                .and_then(|option| option.value.as_str())
                                .map_or(Decision::Deny, |id| Decision::Selected(id.into()))
                        }
                    };
                    let _ = question.answer.send(decision);
                }
                Event::PromptFinished(reason) => {
                    println!("{chunks} assistant chunks; stop reason {reason}");
                    if action == "edit" {
                        let file = std::fs::read_to_string(workspace.root.join("fixture.txt"))?;
                        anyhow::ensure!(
                            file.contains("Edited by agent"),
                            "Expected fixture edit was absent"
                        );
                    } else if action == "cancel" {
                        anyhow::ensure!(reason == "cancelled", "Cancellation was not confirmed");
                    } else {
                        anyhow::ensure!(
                            chunks > 0 && reason == "end turn",
                            "No successful streamed response"
                        );
                    }
                    return Ok(());
                }
                Event::Error {
                    message,
                    auth_required,
                } => anyhow::bail!(
                    "Agent error (authentication required {auth_required}): {message}"
                ),
                Event::Disconnected(reason) => {
                    anyhow::bail!("{}", reason.as_deref().unwrap_or("Agent disconnected"))
                }
                _ => {}
            }
        }
    };
    let result = tokio::time::timeout(Duration::from_secs(150), exercise).await;
    manager.close(1);
    let _ = tokio::time::timeout(Duration::from_secs(3), async {
        while let Some((_, event)) = manager.rx.recv().await {
            if matches!(event, Event::Disconnected(_)) {
                break;
            }
        }
    })
    .await;
    result?
}
