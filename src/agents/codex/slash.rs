use super::{Settings, Wire, bounded, field, usage};
use crate::agents::{
    backend::Launch,
    events::{Event, HistoryItem, Update},
    session::conversation_title,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

pub(crate) const SLASH_COMMANDS: &[(&str, &str)] = &[
    ("fork", "Branch this conversation"),
    ("review", "Review edits or compare with a branch"),
    ("compact", "Summarize older context"),
    ("fast", "Toggle faster responses when available"),
    ("feedback", "Open the Codex feedback form"),
    ("goal", "Set or view a persistent goal"),
    ("ide-context", "Toggle automatic editor context"),
    ("init", "Create project guidance in AGENTS.md"),
    ("mcp", "Show connected MCP servers"),
    ("model", "Choose a model"),
    ("plan", "Toggle Codex Plan mode"),
    ("reasoning", "Choose a reasoning effort"),
    ("rename", "Rename this conversation"),
    ("status", "Show session, context, and usage limits"),
];

pub(crate) fn slash_command(text: &str) -> Option<(&'static str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (name, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    let (name, _) = SLASH_COMMANDS
        .iter()
        .find(|(command, _)| command.eq_ignore_ascii_case(name))?;
    Some((name, argument.trim()))
}

pub(crate) fn allowed_during_turn(command: &str) -> bool {
    matches!(command, "goal" | "mcp" | "status")
}

pub(super) async fn run(
    wire: &mut Wire,
    launch: &Launch,
    config: &mut Settings,
    text: &str,
) -> Result<bool> {
    let Some((command, argument)) = slash_command(text) else {
        return Ok(false);
    };
    let thread = wire.thread.clone().context("No active Codex thread")?;
    let (title, text) = match command {
        "compact" | "review" => {
            let (method, params) = if command == "compact" {
                ensure!(argument.is_empty(), "Usage is /compact");
                ("thread/compact/start", json!({"threadId":thread}))
            } else {
                let target = if argument.is_empty() {
                    json!({"type":"uncommittedChanges"})
                } else {
                    json!({"type":"baseBranch","branch":argument})
                };
                ("review/start", json!({"threadId":thread,"target":target}))
            };
            wire.events.send(Event::PromptStarted(text.into())).await;
            wire.starting_turn = true;
            let result = wire.request(method, params).await;
            if wire.starting_turn {
                if let Ok(response) = &result {
                    if let Some(id) = field(&response["turn"], "id") {
                        wire.turn = Some(id);
                    }
                } else {
                    wire.starting_turn = false;
                }
            }
            result?;
            return Ok(true);
        }
        "fork" => {
            ensure!(argument.is_empty(), "Usage is /fork");
            let result = wire
                .request(
                    "thread/fork",
                    json!({"threadId":thread,"cwd":launch.workspace.root,
                    "excludeTurns":true,"approvalPolicy":"on-request","sandbox":"workspace-write"}),
                )
                .await?;
            let fork = &result["thread"];
            wire.events
                .send(Event::AgentFork(HistoryItem {
                    agent: launch.spec.id.clone(),
                    workspace: launch.workspace.root.clone(),
                    id: field(fork, "id").context("Codex did not return a thread ID")?,
                    title: conversation_title(
                        fork["name"].as_str().unwrap_or("Branched conversation"),
                    ),
                    native_codex: true,
                    local_title: false,
                    resumable: true,
                    messages: Default::default(),
                }))
                .await;
            (None, "Branched conversation".into())
        }
        "fast" => {
            ensure!(argument.is_empty(), "Usage is /fast");
            let enabled = config.fast != Some(true);
            config.set("fast", json!(enabled))?;
            wire.update(Update::Settings(config.choices())).await;
            (
                None,
                if enabled {
                    "Fast mode on"
                } else {
                    "Fast mode off"
                }
                .into(),
            )
        }
        "goal" => {
            let message = match argument {
                "" => {
                    let result = wire
                        .request("thread/goal/get", json!({"threadId":thread}))
                        .await?;
                    let goal = &result["goal"];
                    wire.events
                        .send(Event::CodexGoal {
                            objective: goal["objective"]
                                .as_str()
                                .unwrap_or_default()
                                .chars()
                                .take(4000)
                                .collect(),
                            status: field(goal, "status"),
                        })
                        .await;
                    return Ok(true);
                }
                "clear" => {
                    wire.request("thread/goal/clear", json!({"threadId":thread}))
                        .await?;
                    "Goal cleared"
                }
                "pause" | "resume" => {
                    let status = if argument == "pause" {
                        "paused"
                    } else {
                        "active"
                    };
                    wire.request(
                        "thread/goal/set",
                        json!({"threadId":thread,"status":status}),
                    )
                    .await?;
                    if argument == "pause" {
                        "Goal paused"
                    } else {
                        "Goal resumed"
                    }
                }
                _ => {
                    let argument = argument.strip_prefix("set ").unwrap_or(argument);
                    ensure!(
                        argument.chars().count() <= 4000,
                        "Goals are limited to 4,000 characters"
                    );
                    wire.request(
                        "thread/goal/set",
                        json!({"threadId":thread,"objective":argument,"status":"active"}),
                    )
                    .await?;
                    "Goal set"
                }
            };
            (None, message.into())
        }
        "init" => {
            ensure!(argument.is_empty(), "Usage is /init");
            return Ok(false);
        }
        "mcp" => {
            ensure!(argument.is_empty(), "Usage is /mcp");
            let result = wire
                .request(
                    "mcpServerStatus/list",
                    json!({
                        "threadId":thread,"limit":40,"detail":"toolsAndAuthOnly"
                    }),
                )
                .await?;
            let mut servers = result["data"]
                .as_array()
                .into_iter()
                .flatten()
                .take(40)
                .filter_map(|server| {
                    use std::fmt::Write as _;
                    let name = bounded(server["name"].as_str()?, 256);
                    let state = match server["authStatus"].as_str() {
                        Some("notLoggedIn") => " · Sign-in required",
                        Some("bearerToken" | "oAuth") => " · Signed in",
                        _ => "",
                    };
                    let mut line = format!("{name}{state}");
                    if let Some(error) = server["toolsError"].as_str() {
                        let _ = write!(line, "\n{}", bounded(error, 512));
                    } else if let Some(tools) = server["tools"].as_object() {
                        let _ = write!(line, " · {} tools", tools.len());
                        for name in tools.keys().take(8) {
                            let _ = write!(line, "\n  {}", bounded(name, 128));
                        }
                    }
                    Some(line)
                })
                .collect::<Vec<_>>();
            if result["nextCursor"].is_string() {
                servers.push("More servers are configured.".into());
            }
            let text = if servers.is_empty() {
                "No MCP servers are configured.".into()
            } else {
                servers.join("\n\n")
            };
            (Some("Codex MCP servers"), text)
        }
        "model" | "reasoning" => {
            let setting = if command == "model" {
                "model"
            } else {
                "thought_level"
            };
            let selected = config
                .choices()
                .into_iter()
                .find(|item| item.id == setting)
                .context("This setting is unavailable")?;
            if argument.is_empty() {
                let options = selected
                    .choices
                    .iter()
                    .filter_map(|choice| choice.value.as_str())
                    .collect::<Vec<_>>();
                wire.events
                    .send(Event::CodexCommandFinished {
                        title: Some("Codex settings"),
                        text: format!(
                            "Use /{command} followed by a value.\n\n{}",
                            options.join("\n")
                        ),
                    })
                    .await;
                return Ok(true);
            }
            let choice = selected
                .choices
                .into_iter()
                .find(|choice| {
                    choice
                        .value
                        .as_str()
                        .is_some_and(|value| value.eq_ignore_ascii_case(argument))
                        || choice.label.eq_ignore_ascii_case(argument)
                })
                .context("Choose a value offered by Codex")?;
            config.set(setting, choice.value)?;
            wire.update(Update::Settings(config.choices())).await;
            (
                None,
                if command == "model" {
                    "Codex model updated"
                } else {
                    "Reasoning effort updated"
                }
                .into(),
            )
        }
        "plan" => {
            let setting = argument.to_ascii_lowercase();
            let plan = match setting.as_str() {
                "" => !config.plan,
                "on" => true,
                "off" => false,
                _ => true,
            };
            wire.request(
                "thread/settings/update",
                json!({
                    "threadId":thread, "collaborationMode":config.collaboration_mode(plan)
                }),
            )
            .await?;
            config.plan = plan;
            wire.update(Update::Settings(config.choices())).await;
            if !matches!(setting.as_str(), "" | "on" | "off") {
                return Ok(false);
            }
            (
                None,
                if config.plan {
                    "Planning mode on · Read-only"
                } else {
                    "Planning mode off"
                }
                .into(),
            )
        }
        "rename" => {
            ensure!(
                !argument.is_empty() && argument.chars().count() <= 160,
                "Enter a conversation name of up to 160 characters after /rename"
            );
            wire.cancel_title().await?;
            wire.request(
                "thread/name/set",
                json!({"threadId":thread,"name":argument}),
            )
            .await?;
            wire.update(Update::Title(argument.into())).await;
            (None, "Conversation renamed".into())
        }
        "status" => {
            ensure!(argument.is_empty(), "Usage is /status");
            let settings = config
                .choices()
                .into_iter()
                .filter_map(|item| {
                    let value = item
                        .choices
                        .iter()
                        .find(|choice| choice.value == item.current)?;
                    Some(format!("{} · {}", item.label, value.label))
                })
                .collect::<Vec<_>>()
                .join("\n");
            let plan = if config.plan {
                "\nPlanning mode · Read-only"
            } else {
                ""
            };
            let fast = if config.fast == Some(true) {
                "\nSpeed · Fast"
            } else {
                ""
            };
            let mut text = format!(
                "Thread · {thread}\nWorkspace · {}\n{settings}{plan}{fast}",
                launch.workspace.root.display()
            );
            let limits = wire.request("account/rateLimits/read", Value::Null).await;
            usage::append_status(&mut text, wire.context_usage, limits.as_ref().ok());
            (Some("Codex session"), text)
        }
        _ => bail!("Use the Oxide command menu to run /{command}"),
    };
    wire.events
        .send(Event::CodexCommandFinished { title, text })
        .await;
    Ok(true)
}

pub(super) async fn feedback(
    wire: &mut Wire,
    text: String,
    classification: &'static str,
    include_logs: bool,
) -> Result<()> {
    wire.request(
        "feedback/upload",
        json!({
            "classification":classification,"reason":text,"threadId":wire.thread,"includeLogs":include_logs
        }),
    )
    .await?;
    wire.events
        .send(Event::Notice("Codex feedback sent".into()))
        .await;
    Ok(())
}
