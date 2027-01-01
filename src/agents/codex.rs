use super::{
    backend::{AgentBackend, Attachment, Command, Emitter, Handle, Launch},
    changes::{self, FileChange},
    events::{
        Auth, Capabilities, Choice, Decision, Event, HistoryItem, Interaction, Message,
        MessagePhase, Question, Role, Setting, Update,
    },
    session::conversation_title,
};
use crate::process::ProcessGroup;
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, future::BoxFuture, stream::FuturesUnordered};
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncWriteExt, BufWriter},
    process::{ChildStdin, ChildStdout, Command as Process},
    sync::oneshot,
};
use tokio_util::codec::{FramedRead, LinesCodec};

mod slash;
mod title;
mod usage;
pub(crate) use slash::{SLASH_COMMANDS, allowed_during_turn, slash_command};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CodexMode {
    Conversation,
    CheckAccount,
    SignIn,
    SignOut,
}

pub struct CodexBackend(pub CodexMode, pub Vec<(String, Value)>);

impl AgentBackend for CodexBackend {
    fn run(&self, launch: Launch, handle: Handle) -> BoxFuture<'static, ()> {
        let mode = self.0;
        let initial_settings = self.1.clone();
        Box::pin(async move {
            let events = handle.events.clone();
            let reason = match run(launch, handle, mode, initial_settings).await {
                Ok(settings) => {
                    if mode != CodexMode::Conversation {
                        events.send(Event::CodexAccount(settings)).await;
                    }
                    None
                }
                Err(error) if mode != CodexMode::Conversation => {
                    events
                        .send(Event::Error {
                            message: error.to_string(),
                            auth_required: false,
                        })
                        .await;
                    None
                }
                Err(error) => Some(error.to_string()),
            };
            events.send(Event::Disconnected(reason)).await;
        })
    }
}

async fn run(
    launch: Launch,
    handle: Handle,
    mode: CodexMode,
    initial_settings: Vec<(String, Value)>,
) -> Result<Option<CodexDraftSettings>> {
    let executable = launch.spec.executable_path(&launch.workspace.root)?;
    let home = launch.spec.env.get("CODEX_HOME");
    ensure!(
        home.is_some() || mode != CodexMode::SignOut,
        "Oxide's Codex data directory is unavailable"
    );
    let account_lock = if let Some(home) = home {
        let mut directory = std::fs::DirBuilder::new();
        directory.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut directory, 0o700);
        directory
            .create(home)
            .context("Could not create the Codex data directory")?;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(Path::new(home).join("oxide-account.lock"))
            .context("Could not open the Codex account lock")?;
        if matches!(mode, CodexMode::SignIn | CodexMode::SignOut) {
            lock.try_lock()
                .context("Disconnect Codex in any other Oxide window before changing accounts")?;
        } else {
            lock.try_lock_shared()
                .context("Another Oxide window is changing the Codex account")?;
        }
        Some(lock)
    } else {
        None
    };
    let mut cmd = Process::new(executable);
    cmd.args(&launch.spec.args)
        .current_dir(&launch.workspace.root)
        .env_clear()
        .envs(launch.spec.environment())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, mut group) =
        ProcessGroup::spawn(&mut cmd).context("Could not launch Codex App Server")?;
    if let Some(pid) = group.id() {
        handle.events.send(Event::Process(pid)).await;
    }
    let cancel = handle.cancel.clone();
    let mut wire = Wire {
        reader: FramedRead::new(
            child.stdout.take().context("Missing Codex stdout")?,
            LinesCodec::new_with_max_length(8 * 1024 * 1024),
        ),
        writer: BufWriter::new(child.stdin.take().context("Missing Codex stdin")?),
        events: handle.events.clone(),
        id: 0,
        approvals: FuturesUnordered::new(),
        thread: launch.restore.clone(),
        turn: None,
        login: None,
        starting_turn: false,
        images: None,
        context_usage: None,
        titles: title::Titles::new(launch.restore.is_none()),
    };
    let result = tokio::select! {
        result = drive(&mut wire, launch, handle, mode, &initial_settings) => result,
        _ = cancel.cancelled() => Ok(None),
    };
    if let Some(login) = wire.login.take() {
        let _ = tokio::time::timeout(
            Duration::from_millis(250),
            wire.request("account/login/cancel", json!({"loginId":login})),
        )
        .await;
    }
    group.kill();
    let _ = child.kill().await;
    if let Some(lock) = account_lock {
        lock.unlock()
            .context("Could not release the Codex account lock")?;
    }
    result
}

type Approval = BoxFuture<'static, (Value, Option<String>, Value)>;

enum Incoming {
    Frame(Value),
    Reply(Value),
}

struct Wire {
    reader: FramedRead<ChildStdout, LinesCodec>,
    writer: BufWriter<ChildStdin>,
    events: Emitter,
    id: u64,
    approvals: FuturesUnordered<Approval>,
    thread: Option<String>,
    turn: Option<String>,
    login: Option<String>,
    starting_turn: bool,
    images: Option<tempfile::TempDir>,
    context_usage: Option<usage::ContextUsage>,
    titles: title::Titles,
}

impl Wire {
    async fn send(&mut self, message: Value) -> Result<()> {
        let bytes = serde_json::to_vec(&message)?;
        self.writer.write_all(&bytes).await?;
        self.writer.write_all(b"\n").await?;
        self.writer.flush().await?;
        Ok(())
    }

    async fn next(&mut self) -> Result<Incoming> {
        loop {
            tokio::select! {
                frame = self.reader.next() => {
                    let frame = frame.context("Codex closed its output")??;
                    if let Ok(value) = serde_json::from_str(&frame) { return Ok(Incoming::Frame(value)); }
                }
                Some((id, turn, response)) = self.approvals.next(), if !self.approvals.is_empty() => {
                    let result = if turn.is_none() || self.turn == turn { response } else { json!({"decision":"cancel"}) };
                    return Ok(Incoming::Reply(json!({"id":id,"result":result})));
                }
            }
        }
    }

    async fn send_request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.id += 1;
        let id = self.id;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        Ok(id)
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send_request(method, params).await?;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let response = match self.next().await? {
                    Incoming::Frame(response) => response,
                    Incoming::Reply(reply) => {
                        self.send(reply).await?;
                        continue;
                    }
                };
                if response.get("method").is_none() && response["id"].as_u64() == Some(id) {
                    if let Some(error) = response.get("error") {
                        bail!("Codex {method} failed. {}", clean_error(&error["message"]));
                    }
                    return Ok(response["result"].clone());
                }
                self.dispatch(response).await?;
            }
        })
        .await
        .with_context(|| format!("Codex {method} timed out"))?
    }

    async fn dispatch(&mut self, frame: Value) -> Result<()> {
        if self.dispatch_title(&frame).await? {
            return Ok(());
        }
        let Some(method) = frame["method"].as_str() else {
            return Ok(());
        };
        let params = &frame["params"];
        if let Some(id) = frame.get("id") {
            return self.approval(id.clone(), method, params).await;
        }
        if params.get("threadId").is_some() && params["threadId"].as_str() != self.thread.as_deref()
        {
            return Ok(());
        }
        match method {
            "thread/tokenUsage/updated"
                if self.thread.is_some()
                    && params["threadId"].as_str() == self.thread.as_deref() =>
            {
                self.context_usage = usage::ContextUsage::read(&params["tokenUsage"]);
            }
            "thread/name/updated"
                if self.thread.is_some()
                    && params["threadId"].as_str() == self.thread.as_deref() =>
            {
                if let Some(name) =
                    field(params, "threadName").filter(|name| !name.trim().is_empty())
                {
                    self.cancel_title().await?;
                    self.update(Update::Title(name)).await;
                }
            }
            "turn/started" if self.thread.is_some() => {
                if let Some(turn) = field(&params["turn"], "id") {
                    if !self.starting_turn && self.turn.is_none() {
                        self.events.send(Event::AgentTurnStarted).await;
                    }
                    self.turn = Some(turn);
                }
            }
            "turn/completed" if self.starting_turn || self.turn.is_some() => {
                self.turn = None;
                self.starting_turn = false;
                self.images = None;
                self.approvals.clear();
                let turn = &params["turn"];
                self.titles.complete_prompt(turn["status"] == "completed");
                self.events
                    .send(Event::PromptFinished(
                        turn["status"].as_str().unwrap_or("finished").into(),
                    ))
                    .await;
                if turn["status"] == "failed" {
                    self.events
                        .send(Event::Error {
                            message: clean_error(&turn["error"]["message"]),
                            auth_required: turn["error"]["codexErrorInfo"] == "unauthorized",
                        })
                        .await;
                }
            }
            "item/agentMessage/delta" | "item/plan/delta" | "item/reasoning/summaryTextDelta" => {
                let role = if method == "item/reasoning/summaryTextDelta" {
                    Role::Thought
                } else {
                    Role::Agent
                };
                self.update(Update::Message(Message::new(
                    role,
                    bounded(params["delta"].as_str().unwrap_or_default(), 48 * 1024),
                    field(params, "itemId"),
                )))
                .await;
            }
            "item/started" | "item/completed" => {
                if params["item"]["type"] == "fileChange"
                    && !self.is_current_turn(&params["turnId"])
                {
                    return Ok(());
                }
                self.item(&params["item"], method == "item/completed", false, None)
                    .await
            }
            "turn/diff/updated" if self.is_current_turn(&params["turnId"]) => {
                if let Some(diff) = params["diff"].as_str() {
                    self.update(Update::TurnDiff(changes::turn_diff(diff)))
                        .await;
                }
            }
            "turn/plan/updated" => {
                let plan: Vec<_> = params["plan"].as_array().into_iter().flatten().take(40).map(|step| json!({
                    "content":bounded(step["step"].as_str().unwrap_or_default(), 512),
                    "status": if step["status"] == "inProgress" { "in_progress" } else { step["status"].as_str().unwrap_or("pending") },
                })).collect();
                self.update(Update::Plan(json!(plan))).await;
            }
            _ => {}
        }
        Ok(())
    }

    async fn update(&mut self, update: Update) {
        self.events.send(Event::Update(update)).await;
    }

    fn is_current_turn(&self, id: &Value) -> bool {
        self.turn
            .as_deref()
            .map_or(self.starting_turn, |turn| id.as_str() == Some(turn))
    }

    async fn item(&mut self, item: &Value, completed: bool, replay: bool, started_at: Option<u64>) {
        let Some(id) = field(item, "id") else {
            return;
        };
        let kind = item["type"].as_str().unwrap_or_default();
        match kind {
            "userMessage" if replay => {
                let text = item["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|input| input["text"].as_str())
                    .take(20)
                    .collect::<Vec<_>>()
                    .join("\n");
                let text = if text.is_empty()
                    && item["content"].as_array().is_some_and(|content| {
                        content.iter().any(|input| {
                            matches!(input["type"].as_str(), Some("image" | "localImage"))
                        })
                    }) {
                    "[Image]".into()
                } else {
                    text
                };
                let mut message = Message::new(Role::User, bounded(&text, 48 * 1024), Some(id));
                message.sent_at = item["startedAt"].as_u64().or(started_at);
                self.update(Update::Message(message)).await;
            }
            "agentMessage" => {
                let text = if completed {
                    item["text"].as_str().unwrap_or_default()
                } else {
                    ""
                };
                let mut message = Message::new(Role::Agent, bounded(text, 48 * 1024), Some(id));
                message.phase = match item["phase"].as_str() {
                    Some("commentary") => MessagePhase::Commentary,
                    Some("partial_answer") => MessagePhase::PartialAnswer,
                    Some("final_answer") => MessagePhase::FinalAnswer,
                    _ => MessagePhase::Unknown,
                };
                if completed && !replay {
                    self.update(Update::MessageComplete(message)).await;
                } else if completed || message.phase != MessagePhase::Unknown {
                    self.update(Update::Message(message)).await;
                }
            }
            "reasoning" if completed => {
                let summary = item["summary"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .take(24)
                    .map(|section| bounded(section, 4096))
                    .collect::<Vec<_>>()
                    .join("\n\n");
                if !summary.is_empty() {
                    let message =
                        Message::new(Role::Thought, bounded(&summary, 48 * 1024), Some(id));
                    self.update(if replay {
                        Update::Message(message)
                    } else {
                        Update::MessageComplete(message)
                    })
                    .await;
                }
            }
            "exitedReviewMode" | "plan" if completed => {
                let content = if kind == "plan" { "text" } else { "review" };
                if let Some(text) = item[content].as_str() {
                    let mut message = Message::new(Role::Agent, bounded(text, 48 * 1024), Some(id));
                    message.phase = MessagePhase::FinalAnswer;
                    self.update(if replay {
                        Update::Message(message)
                    } else {
                        Update::MessageComplete(message)
                    })
                    .await;
                }
            }
            "commandExecution" | "fileChange" | "mcpToolCall" | "webSearch" => {
                let title = match kind {
                    "commandExecution" => item["command"].as_str().unwrap_or("Command"),
                    "fileChange" => "File changes",
                    "mcpToolCall" => item["tool"].as_str().unwrap_or("MCP tool"),
                    _ => "Web search",
                };
                let changes = item["changes"].as_array().into_iter().flatten().take(32);
                let locations: Vec<_> = changes
                    .clone()
                    .filter_map(|change| field(change, "path").map(|path| json!({"path":path})))
                    .collect();
                if kind == "fileChange" && completed && item["status"] == "completed" {
                    let files = item["changes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(changes::MAX_FILES)
                        .filter_map(|change| {
                            let kind = &change["kind"];
                            let moved = kind["movePath"]
                                .as_str()
                                .or_else(|| kind["move_path"].as_str());
                            FileChange::from_item(
                                Path::new(moved.or_else(|| change["path"].as_str())?).into(),
                                change["diff"].as_str().unwrap_or_default(),
                                kind["type"]
                                    .as_str()
                                    .or_else(|| kind.as_str())
                                    .unwrap_or_default(),
                                moved.is_some(),
                            )
                        })
                        .collect::<Vec<_>>();
                    if !files.is_empty() {
                        self.update(Update::FileChanges(files)).await;
                    }
                }
                let output = item["aggregatedOutput"].as_str().map(|text| {
                    bounded(text, 48 * 1024)
                        .chars()
                        .filter(|ch| !ch.is_control() || matches!(ch, '\t' | '\n'))
                        .collect::<String>()
                });
                self.update(Update::Tool { id, fields: json!({
                    "title": bounded(title, 220),
                    "status": item["status"].as_str().unwrap_or(if completed { "completed" } else { "in progress" }),
                    "query": item["query"].as_str().map(|query| bounded(query, 512)),
                    "locations": locations,
                    "rawOutput": if let Some(exit) = item["exitCode"].as_i64() { Some(format!("{}\nExit {exit}", output.as_deref().unwrap_or_default())) } else { output },
                }) }).await;
            }
            _ => {}
        }
    }

    async fn approval(&mut self, id: Value, method: &str, params: &Value) -> Result<()> {
        let in_thread =
            self.thread.is_some() && params["threadId"].as_str() == self.thread.as_deref();
        let in_turn = (self.turn.is_some() && params["turnId"].as_str() == self.turn.as_deref())
            || self.starting_turn;
        if matches!(
            method,
            "item/tool/requestUserInput" | "tool/requestUserInput"
        ) {
            if in_thread && in_turn && self.approvals.len() < 6 {
                return self.form(id, params).await;
            }
            return self.send(json!({"id":id,"result":{"answers":{}}})).await;
        }
        let is_approval = matches!(
            method,
            "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
        );
        if !is_approval {
            return self
                .send(
                    json!({"id":id,"error":{"code":-32601,"message":"Unsupported client request"}}),
                )
                .await;
        }
        if !in_thread || !in_turn || self.approvals.len() >= 6 {
            return self
                .send(json!({"id":id,"result":{"decision":"cancel"}}))
                .await;
        }
        let offered = params["availableDecisions"].as_array();
        let options = [
            ("accept", "Allow once"),
            ("decline", "Decline"),
            ("cancel", "Cancel"),
        ]
        .into_iter()
        .filter(|(id, _)| offered.is_none_or(|list| list.iter().any(|value| value == *id)))
        .map(|(id, label)| Choice {
            value: json!(id),
            label: label.into(),
            description: String::new(),
        })
        .collect();
        let network = &params["networkApprovalContext"];
        let title = if !network.is_null() {
            "Codex network access"
        } else if method == "item/fileChange/requestApproval" {
            "Codex file changes"
        } else {
            "Codex command execution"
        };
        let details = bounded(
            &json!({
                "command":params["command"],"cwd":params["cwd"],"reason":params["reason"],
                "network":network,"grantRoot":params["grantRoot"],
            })
            .to_string(),
            8192,
        );
        let (answer, response) = oneshot::channel();
        self.events
            .send(Event::Question(Question {
                request: Interaction::Permission {
                    title: title.into(),
                    details,
                    options,
                },
                answer,
            }))
            .await;
        let allowed = offered.cloned();
        let turn = self.turn.clone().or_else(|| field(params, "turnId"));
        self.approvals.push(Box::pin(async move {
            let decision = match response.await {
                Ok(Decision::Selected(value))
                    if matches!(value.as_str(), "accept" | "decline" | "cancel")
                        && allowed
                            .as_ref()
                            .is_none_or(|list| list.iter().any(|allowed| *allowed == value)) =>
                {
                    value
                }
                _ => "cancel".into(),
            };
            (id, turn, json!({"decision":decision}))
        }));
        Ok(())
    }
    async fn form(&mut self, id: Value, params: &Value) -> Result<()> {
        let mut properties = serde_json::Map::new();
        let mut required = Vec::new();
        for question in params["questions"].as_array().into_iter().flatten().take(6) {
            let Some(key) = field(question, "id") else {
                continue;
            };
            let mut property = json!({"type":"string","title":question["header"],"description":question["question"]});
            if let Some(options) = question["options"]
                .as_array()
                .filter(|options| !options.is_empty())
                && question["isOther"] != true
            {
                property["enum"] = json!(
                    options
                        .iter()
                        .take(30)
                        .filter_map(|option| field(option, "label"))
                        .collect::<Vec<_>>()
                );
            }
            if question["isSecret"] == true {
                return self.send(json!({"id":id,"result":{"answers":{}}})).await;
            }
            required.push(key.clone());
            properties.insert(key, property);
        }
        if required.is_empty() {
            return self.send(json!({"id":id,"result":{"answers":{}}})).await;
        }
        let (answer, response) = oneshot::channel();
        self.events
            .send(Event::Question(Question {
                request: Interaction::Form {
                    message: "Codex needs input to continue.".into(),
                    schema: json!({"type":"object","properties":properties,"required":required}),
                },
                answer,
            }))
            .await;
        let turn = self.turn.clone().or_else(|| field(params, "turnId"));
        self.approvals.push(Box::pin(async move {
            let answers = if let Ok(Decision::Form(values)) = response.await {
                values
                    .into_iter()
                    .filter(|(key, _)| required.contains(key))
                    .map(|(key, value)| (key, json!({"answers":[value]})))
                    .collect::<serde_json::Map<_, _>>()
            } else {
                Default::default()
            };
            (id, turn, json!({"answers":answers}))
        }));
        Ok(())
    }
}

async fn drive(
    wire: &mut Wire,
    launch: Launch,
    mut handle: Handle,
    mode: CodexMode,
    initial_settings: &[(String, Value)],
) -> Result<Option<CodexDraftSettings>> {
    let init = wire
        .request(
            "initialize",
            json!({
                "clientInfo":{"name":"oxide","title":"Oxide","version":env!("CARGO_PKG_VERSION")},
                "capabilities":{"experimentalApi":mode == CodexMode::Conversation}
            }),
        )
        .await?;
    wire.send(json!({"method":"initialized"})).await?;
    wire.events
        .send(Event::Connected {
            version: bounded(
                init["userAgent"].as_str().unwrap_or("Codex App Server"),
                100,
            ),
            capabilities: Capabilities {
                load: true,
                list: true,
                delete: false,
                image: true,
                embedded: false,
                logout: false,
                fork: true,
            },
            auth: vec![Auth {
                id: "chatgpt".into(),
                label: "Sign in with ChatGPT".into(),
                description: "Open the official sign-in page in your browser".into(),
                terminal: None,
            }],
        })
        .await;
    if mode == CodexMode::SignOut {
        wire.request("account/logout", Value::Null).await?;
        let account = wire
            .request("account/read", json!({"refreshToken":false}))
            .await?;
        ensure!(
            account.get("account").is_some_and(Value::is_null),
            "Codex did not confirm sign-out"
        );
        return Ok(None);
    }
    let mut config = Settings::default();
    let mut ready = false;
    let account_ready = if chatgpt_account(wire).await? {
        match models(wire).await {
            Ok(models) => {
                config.models = models;
                true
            }
            Err(error) if mode != CodexMode::SignIn => return Err(error),
            Err(_) => false,
        }
    } else {
        false
    };
    if account_ready || mode == CodexMode::CheckAccount {
        if mode != CodexMode::Conversation {
            return if account_ready {
                draft_settings(wire, &launch, config).await.map(Some)
            } else {
                Ok(None)
            };
        }
        setup(wire, &launch, &mut config, initial_settings).await?;
        ready = true;
    } else if mode == CodexMode::SignIn {
        login(wire).await?;
    } else {
        wire.events
            .send(Event::Error {
                message: "Sign in to start using Codex".into(),
                auth_required: true,
            })
            .await;
    }
    let mut deadline = tokio::time::Instant::now();
    loop {
        wire.start_title_if_ready(&launch.workspace.root, &config)
            .await?;
        let idle = launch.idle.unwrap_or(Duration::from_secs(365 * 86400));
        let title_deadline = wire.titles.deadline;
        let event = tokio::select! {
            message = wire.next() => {
                let message = match message? {
                    Incoming::Frame(message) => message,
                    Incoming::Reply(reply) => { wire.send(reply).await?; continue; }
                };
                if message["method"] == "account/login/completed" && wire.login.is_some()
                    && message["params"]["loginId"].as_str() == wire.login.as_deref()
                {
                    wire.login = None;
                    if message["params"]["success"] == true {
                        if mode == CodexMode::SignIn {
                            wire.events.send(Event::CodexFinishingSignIn).await;
                        }
                        wait_for_chatgpt_account(wire).await?;
                        config.models = models(wire).await?;
                        if mode == CodexMode::SignIn {
                            return draft_settings(wire, &launch, config).await.map(Some);
                        }
                        if ready {
                            let id = wire.thread.clone().context("Codex session is missing")?;
                            wire.events.send(Event::Ready { id, replace_history: false, settings: config.choices() }).await;
                        } else {
                            setup(wire, &launch, &mut config, initial_settings).await?;
                            ready = true;
                        }
                    } else {
                        ensure!(mode != CodexMode::SignIn, "ChatGPT sign-in did not complete. Try again.");
                        wire.events.send(Event::Error { message: "ChatGPT sign-in did not complete. Try again.".into(), auth_required: true }).await;
                    }
                } else {
                    wire.dispatch(message).await?;
                }
                deadline = tokio::time::Instant::now();
                continue;
            }
            command = handle.commands.recv() => command,
            _ = tokio::time::sleep_until(title_deadline.unwrap_or(deadline)), if title_deadline.is_some() => {
                wire.cancel_title().await?;
                continue;
            }
            _ = tokio::time::sleep_until(deadline + idle), if wire.turn.is_none() && !wire.starting_turn && wire.login.is_none() => return Ok(None),
            _ = tokio::time::sleep_until(deadline + Duration::from_secs(300)), if wire.login.is_some() => {
                if let Some(id) = wire.login.take() {
                    let _ = wire.request("account/login/cancel", json!({"loginId":id})).await;
                }
                ensure!(mode != CodexMode::SignIn, "ChatGPT sign-in timed out");
                wire.events.send(Event::Error { message: "ChatGPT sign-in timed out".into(), auth_required: true }).await;
                deadline = tokio::time::Instant::now();
                continue;
            }
        };
        let Some(command) = event else {
            return Ok(None);
        };
        deadline = tokio::time::Instant::now();
        let result = match command {
            Command::Authenticate(method) if method == "chatgpt" && wire.login.is_none() => {
                login(wire).await
            }
            Command::Prompt { text, attachments }
                if ready && wire.turn.is_none() && !wire.starting_turn =>
            {
                match slash::run(wire, &launch, &mut config, &text).await {
                    Ok(false) => prompt(wire, &launch, &config, text, attachments).await,
                    Ok(true) => Ok(()),
                    Err(error) => Err(error),
                }
            }
            Command::CodexCommand(text)
                if ready
                    && slash_command(&text)
                        .is_some_and(|(command, _)| allowed_during_turn(command)) =>
            {
                if let Err(error) = slash::run(wire, &launch, &mut config, &text).await {
                    wire.events
                        .send(Event::CodexCommandFinished {
                            title: None,
                            text: error.to_string(),
                        })
                        .await;
                }
                Ok(())
            }
            Command::CodexFeedback {
                text,
                classification,
                include_logs,
            } if ready && wire.turn.is_none() && !wire.starting_turn => {
                slash::feedback(wire, text, classification, include_logs).await
            }
            Command::Stop if wire.turn.is_some() => wire
                .request(
                    "turn/interrupt",
                    json!({"threadId":wire.thread,"turnId":wire.turn}),
                )
                .await
                .map(|_| ()),
            Command::Stop if wire.starting_turn => {
                wire.events
                    .send(Event::Notice("Waiting for Codex to start the turn".into()))
                    .await;
                Ok(())
            }
            Command::Setting { id, value } if ready && wire.turn.is_none() => {
                let result = config.set(&id, value);
                if result.is_ok() {
                    wire.update(Update::Settings(config.choices())).await;
                }
                result
            }
            Command::History(cursor) if ready => history(wire, &launch, cursor).await,
            _ => Err(anyhow::anyhow!(
                "This action is unavailable in the current Codex session"
            )),
        };
        if let Err(error) = result {
            wire.events
                .send(Event::Error {
                    message: error.to_string(),
                    auth_required: !ready,
                })
                .await;
        }
    }
}

async fn chatgpt_account(wire: &mut Wire) -> Result<bool> {
    let result = wire
        .request("account/read", json!({"refreshToken":false}))
        .await?;
    Ok(result["account"]["type"] == "chatgpt")
}

async fn wait_for_chatgpt_account(wire: &mut Wire) -> Result<()> {
    // Older App Servers notify the client before reloading the account from disk.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !chatgpt_account(wire).await? {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        Ok(())
    })
    .await
    .context("Browser sign-in finished, but Codex did not load the account in time")?
}

async fn models(wire: &mut Wire) -> Result<Vec<Value>> {
    let result = wire
        .request("model/list", json!({"limit":50,"includeHidden":false}))
        .await?;
    let models: Vec<_> = result["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|model| model["model"].as_str().is_some_and(|name| !name.is_empty()))
        .cloned()
        .collect();
    ensure!(!models.is_empty(), "Codex did not return any usable models");
    Ok(models)
}

async fn draft_settings(
    wire: &mut Wire,
    launch: &Launch,
    mut settings: Settings,
) -> Result<CodexDraftSettings> {
    let response = wire
        .request(
            "config/read",
            json!({"cwd":launch.workspace.root,"includeLayers":false}),
        )
        .await
        .unwrap_or_default();
    let config = &response["config"];
    settings.adopt_thread_model(&json!({
        "model":config["model"],
        "serviceTier": config["service_tier"],
    }))?;
    if let Some(effort) = field(config, "model_reasoning_effort")
        && settings
            .efforts()
            .any(|choice| choice["reasoningEffort"] == effort.as_str())
    {
        settings.effort = Some(effort);
    }
    Ok(CodexDraftSettings {
        choices: settings.choices(),
        settings,
    })
}

async fn login(wire: &mut Wire) -> Result<()> {
    let response = wire
        .request(
            "account/login/start",
            json!({"type":"chatgpt","useHostedLoginSuccessPage":false}),
        )
        .await?;
    wire.login = field(&response, "loginId");
    let url = response["authUrl"]
        .as_str()
        .context("Codex did not provide a sign-in URL")?;
    if !["https://auth.openai.com/", "https://chatgpt.com/"]
        .iter()
        .any(|prefix| url.starts_with(prefix))
        || wire.login.is_none()
        || url.chars().any(char::is_control)
    {
        if let Some(id) = wire.login.take() {
            let _ = wire
                .request("account/login/cancel", json!({"loginId":id}))
                .await;
        }
        bail!("Codex returned an unexpected sign-in destination");
    }
    wire.events.send(Event::OpenLogin(url.to_owned())).await;
    Ok(())
}

async fn setup(
    wire: &mut Wire,
    launch: &Launch,
    settings: &mut Settings,
    initial_settings: &[(String, Value)],
) -> Result<()> {
    let response = if let Some(id) = &launch.restore {
        wire.request(
            "thread/resume",
            json!({"threadId":id,"excludeTurns":true,"cwd":launch.workspace.root,
            "approvalPolicy":"on-request","sandbox":"workspace-write"}),
        )
        .await?
    } else {
        wire.request("thread/start", json!({"cwd":launch.workspace.root,"approvalPolicy":"on-request","sandbox":"workspace-write"})).await?
    };
    let id = field(&response["thread"], "id").context("Codex did not return a thread ID")?;
    wire.thread = Some(id.clone());
    if let Some(name) = field(&response["thread"], "name").filter(|name| !name.trim().is_empty()) {
        wire.cancel_title().await?;
        wire.update(Update::Title(name)).await;
    }
    settings.adopt_thread_model(&response)?;
    if launch.restore.is_none() && !initial_settings.is_empty() {
        settings.fast = Some(false);
        for (id, value) in initial_settings {
            settings
                .set(id, value.clone())
                .context("The selected settings for the new Codex conversation are unavailable")?;
        }
    }
    let mut replay = false;
    if launch.restore.is_some()
        && let Ok(history) = wire
            .request(
                "thread/turns/list",
                json!({"threadId":id,"limit":8,"sortDirection":"desc"}),
            )
            .await
        && let Some(turns) = history["data"].as_array()
    {
        let mut pages = Vec::new();
        for turn in turns.iter().rev().take(8) {
            let items: Vec<_> =
                if let Some(items) = turn["items"].as_array().filter(|items| !items.is_empty()) {
                    items.iter().rev().take(48).rev().cloned().collect()
                } else if let Some(turn_id) = field(turn, "id")
                    && let Ok(page) = wire
                        .request(
                            "thread/items/list",
                            json!({
                                "threadId":id,"turnId":turn_id,"limit":36,"sortDirection":"desc"
                            }),
                        )
                        .await
                    && let Some(items) = page["data"].as_array()
                {
                    items.iter().rev().cloned().collect()
                } else {
                    continue;
                };
            if !items.is_empty() {
                pages.push((turn["startedAt"].as_u64(), items));
            }
        }
        if !pages.is_empty() {
            wire.events.send(Event::ReplayStarted).await;
            for (index, (started_at, items)) in pages.into_iter().enumerate() {
                if index != 0 {
                    wire.update(Update::ReplayTurn).await;
                }
                for item in items {
                    wire.item(&item, true, true, started_at).await;
                }
            }
            replay = true;
        }
    }
    wire.events
        .send(Event::Ready {
            id,
            replace_history: replay,
            settings: settings.choices(),
        })
        .await;
    Ok(())
}

async fn prompt(
    wire: &mut Wire,
    launch: &Launch,
    config: &Settings,
    text: String,
    attachments: Vec<Attachment>,
) -> Result<()> {
    let input_text = match slash_command(&text) {
        Some(("init", "")) => {
            "Create an AGENTS.md scaffold with project-specific guidance for future coding agents. Inspect the repository first. If AGENTS.md already exists, leave it unchanged and report that it exists."
        }
        Some(("plan", instruction)) => instruction,
        _ => &text,
    };
    let mut input = Vec::new();
    if !input_text.is_empty() {
        input.push(json!({"type":"text","text":input_text}));
    }
    let mut images = None;
    for (index, attachment) in attachments.into_iter().enumerate() {
        match attachment {
            Attachment::Text { label, text, .. } => {
                input.push(json!({"type":"text","text":format!("{label}\n{text}")}))
            }
            Attachment::Image { mime, data, .. } => {
                let extension = if mime == "image/png" { "png" } else { "jpg" };
                if images.is_none() {
                    images = Some(tempfile::tempdir()?);
                }
                let path = images
                    .as_ref()
                    .context("Could not stage images")?
                    .path()
                    .join(format!("{index}.{extension}"));
                std::fs::write(&path, data)?;
                input.push(json!({"type":"localImage","path":path}));
            }
        }
    }
    wire.titles.note_prompt(input_text);
    let display = if text.is_empty() {
        "[Image]".into()
    } else {
        text
    };
    wire.events.send(Event::PromptStarted(display)).await;
    wire.starting_turn = true;
    wire.images = images;
    let (approval, sandbox) = match config.access {
        _ if config.plan => ("never", json!({"type":"readOnly","networkAccess":false})),
        Access::ReadOnly => (
            "on-request",
            json!({"type":"readOnly","networkAccess":false}),
        ),
        Access::WorkspaceWrite => (
            "on-request",
            json!({"type":"workspaceWrite","writableRoots":[launch.workspace.root],"networkAccess":false}),
        ),
        Access::Full => ("never", json!({"type":"dangerFullAccess"})),
    };
    let mut params = json!({"threadId":wire.thread,"input":input,"cwd":launch.workspace.root,
        "approvalPolicy":approval,"sandboxPolicy":sandbox
    });
    if let Some(model) = &config.model {
        params["model"] = json!(model);
    }
    if let Some(effort) = &config.effort {
        params["effort"] = json!(effort);
    }
    if config.plan {
        params["collaborationMode"] = config.collaboration_mode(true);
    }
    if let Some(fast) = config.fast {
        let tier = if fast {
            config.fast_tier().map(|(id, _)| id)
        } else {
            Some("default")
        };
        if let Some(tier) = tier {
            params["serviceTierForTurn"] = json!(tier);
        }
    }
    let result = wire.request("turn/start", params).await;
    if result.is_err() {
        wire.titles.complete_prompt(false);
    }
    if wire.starting_turn {
        wire.starting_turn = false;
        if let Ok(response) = &result {
            wire.turn = field(&response["turn"], "id");
        } else {
            wire.images = None;
        }
    }
    result.map(|_| ())
}

async fn history(wire: &mut Wire, launch: &Launch, cursor: Option<String>) -> Result<()> {
    let response = wire
        .request(
            "thread/list",
            json!({"cwd":launch.workspace.root,"limit":30,
        "cursor":cursor,"sourceKinds":["appServer","vscode","cli"]}),
        )
        .await?;
    let mut named = std::collections::HashSet::new();
    let items = response["data"]
        .as_array()
        .into_iter()
        .flatten()
        .take(30)
        .filter(|thread| {
            thread["cwd"]
                .as_str()
                .is_some_and(|cwd| Path::new(cwd) == launch.workspace.root)
        })
        .filter_map(|thread| {
            let id = field(thread, "id")?;
            let name = thread["name"]
                .as_str()
                .filter(|name| !name.trim().is_empty());
            if name.is_some() {
                named.insert(id.clone());
            }
            Some(HistoryItem {
                agent: launch.spec.id.clone(),
                workspace: launch.workspace.root.clone(),
                id,
                title: conversation_title(
                    name.or_else(|| {
                        thread["preview"]
                            .as_str()
                            .filter(|preview| !preview.trim().is_empty())
                    })
                    .unwrap_or("Codex conversation"),
                ),
                native_codex: true,
                local_title: false,
                resumable: true,
                messages: Default::default(),
            })
        })
        .collect();
    wire.events
        .send(Event::History {
            items,
            next: field(&response, "nextCursor"),
            named,
        })
        .await;
    Ok(())
}

#[derive(Debug, Default)]
enum Access {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    Full,
}

#[derive(Debug, Default)]
struct Settings {
    model: Option<String>,
    effort: Option<String>,
    models: Vec<Value>,
    access: Access,
    fast: Option<bool>,
    plan: bool,
}

#[derive(Debug)]
pub struct CodexDraftSettings {
    settings: Settings,
    pub choices: Vec<Setting>,
}

impl CodexDraftSettings {
    pub fn set(&mut self, id: &str, value: Value) -> Result<()> {
        self.settings.set(id, value)?;
        self.choices = self.settings.choices();
        Ok(())
    }

    pub fn initial_values(&self) -> Vec<(String, Value)> {
        self.choices
            .iter()
            .filter(|setting| !setting.current.is_null())
            .map(|setting| (setting.id.clone(), setting.current.clone()))
            .collect()
    }
}

impl Settings {
    fn adopt_thread_model(&mut self, response: &Value) -> Result<()> {
        let model = self
            .models
            .iter()
            .find(|model| model["model"] == response["model"])
            .or_else(|| self.models.iter().find(|model| model["isDefault"] == true))
            .or_else(|| self.models.first())
            .context("Codex did not return any usable models")?;
        self.model = field(model, "model");
        self.plan = response["collaborationMode"]["mode"] == "plan";
        self.fast = response.get("serviceTier").map(|tier| {
            tier.as_str().is_some_and(|tier| {
                is_fast_tier(tier) || self.fast_tier().is_some_and(|(id, _)| tier == id)
            })
        });
        self.effort = if model["model"] == response["model"]
            && self
                .efforts()
                .any(|effort| effort["reasoningEffort"] == response["reasoningEffort"])
        {
            field(response, "reasoningEffort")
        } else {
            field(model, "defaultReasoningEffort")
        };
        Ok(())
    }

    fn efforts(&self) -> impl Iterator<Item = &Value> {
        self.models
            .iter()
            .find(|model| model["model"].as_str() == self.model.as_deref())
            .and_then(|model| model["supportedReasoningEfforts"].as_array())
            .into_iter()
            .flatten()
    }

    fn collaboration_mode(&self, plan: bool) -> Value {
        json!({
            "mode": if plan { "plan" } else { "default" },
            "settings": {
                "model": self.model,
                "reasoning_effort": self.effort,
                "developer_instructions": null
            }
        })
    }

    fn set(&mut self, id: &str, value: Value) -> Result<()> {
        match id {
            "model" => {
                let model = self
                    .models
                    .iter()
                    .find(|model| model["model"] == value)
                    .context("Unknown Codex model")?;
                let previous_effort = self.effort.clone();
                self.model = field(model, "model");
                self.effort = previous_effort
                    .filter(|effort| {
                        self.efforts()
                            .any(|item| item["reasoningEffort"] == effort.as_str())
                    })
                    .or_else(|| field(model, "defaultReasoningEffort"));
                if self.fast == Some(true) && self.fast_tier().is_none() {
                    self.fast = Some(false);
                }
            }
            "thought_level" => {
                ensure!(
                    self.efforts()
                        .any(|effort| effort["reasoningEffort"] == value),
                    "Unsupported reasoning effort"
                );
                self.effort = value.as_str().map(str::to_owned);
            }
            "fast" => {
                let enabled = value.as_bool().context("Invalid Fast mode setting")?;
                ensure!(
                    !enabled || self.fast_tier().is_some(),
                    "Fast mode is unavailable for this model"
                );
                self.fast = Some(enabled);
            }
            "mode" => {
                self.access = match value.as_str() {
                    Some("read-only") => Access::ReadOnly,
                    Some("workspace-write") => Access::WorkspaceWrite,
                    Some("full-access") => Access::Full,
                    _ => bail!("Unknown Codex access mode"),
                }
            }
            _ => bail!("Unknown Codex setting"),
        }
        Ok(())
    }

    fn choices(&self) -> Vec<Setting> {
        let choice = |value: String, label: String| Choice {
            value: json!(value),
            label,
            description: String::new(),
        };
        let mut result = vec![Setting {
            id: "mode".into(),
            label: "Access".into(),
            description: "Codex workspace access".into(),
            category: "mode".into(),
            current: json!(match self.access {
                Access::ReadOnly => "read-only",
                Access::WorkspaceWrite => "workspace-write",
                Access::Full => "full-access",
            }),
            choices: [
                ("read-only", "Read only", "Read files with sandboxed network access disabled"),
                ("workspace-write", "Workspace write", "Edit the workspace and ask before escalating access"),
                ("full-access", "Full access", "Use your account’s filesystem and network access without Codex approval prompts"),
            ].into_iter().map(|(id, label, description)| Choice {
                value: json!(id), label: label.into(), description: description.into(),
            }).collect(),
        }];
        for (id, label, current, options) in [
            (
                "model",
                "Model",
                &self.model,
                self.models
                    .iter()
                    .filter_map(|model| {
                        let id = field(model, "model")?;
                        let name = field(model, "displayName").unwrap_or_else(|| id.clone());
                        Some(choice(id, name))
                    })
                    .collect::<Vec<_>>(),
            ),
            (
                "thought_level",
                "Reasoning effort",
                &self.effort,
                self.efforts()
                    .filter_map(|item| {
                        let value = field(item, "reasoningEffort")?;
                        Some(choice(value.clone(), value))
                    })
                    .collect(),
            ),
        ] {
            if !options.is_empty() {
                result.push(Setting {
                    id: id.into(),
                    label: label.into(),
                    description: String::new(),
                    category: id.into(),
                    current: json!(current),
                    choices: options,
                });
            }
        }
        if let Some((_, description)) = self.fast_tier() {
            result.push(Setting {
                id: "fast".into(),
                label: if description.contains("1.5x") || description.contains("1.5×") {
                    "Fast · 1.5×"
                } else {
                    "Fast speed"
                }
                .into(),
                description: description.into(),
                category: "speed".into(),
                current: json!(self.fast == Some(true)),
                choices: Vec::new(),
            });
        }
        if self.plan {
            result.push(Setting {
                id: "plan".into(),
                label: "Plan mode".into(),
                description: String::new(),
                category: "collaboration_mode".into(),
                current: json!(true),
                choices: Vec::new(),
            });
        }
        result
    }

    fn fast_tier(&self) -> Option<(&str, &str)> {
        const FAST_DESCRIPTION: &str = "Faster responses use more of your allowance";
        let model = self
            .models
            .iter()
            .find(|model| model["model"].as_str() == self.model.as_deref())?;
        model["serviceTiers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tier| {
                let id = tier["id"].as_str()?;
                let fast = is_fast_tier(id)
                    || tier["name"]
                        .as_str()
                        .is_some_and(|name| name.eq_ignore_ascii_case("fast"));
                fast.then_some((id, tier["description"].as_str().unwrap_or(FAST_DESCRIPTION)))
            })
            .next()
            .or_else(|| {
                model["additionalSpeedTiers"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|tier| tier == "fast")
                    .then_some(("priority", FAST_DESCRIPTION))
            })
    }
}

fn is_fast_tier(tier: &str) -> bool {
    matches!(tier, "fast" | "priority")
}

fn field(value: &Value, name: &str) -> Option<String> {
    value[name].as_str().map(str::to_owned)
}

fn bounded(text: &str, max: usize) -> String {
    text[..text.floor_char_boundary(text.len().min(max))].to_owned()
}

fn clean_error(value: &Value) -> String {
    let message = value.as_str().unwrap_or("Request failed");
    let envelope = message
        .starts_with('{')
        .then(|| serde_json::from_str::<Value>(message).ok())
        .flatten();
    envelope
        .as_ref()
        .and_then(|body| body["error"]["message"].as_str())
        .unwrap_or(message)
        .split_whitespace()
        .take(100)
        .map(|word| {
            if word.contains("sk-") || word.contains("eyJ") || word.contains("code=") {
                "[redacted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(650)
        .collect()
}
