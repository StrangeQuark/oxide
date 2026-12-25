use super::{
    backend::{AgentBackend, Attachment, Command, Emitter, Handle, Launch},
    events::{
        Auth, AuthTerminal, Capabilities, Choice, Decision, Event, HistoryItem, Interaction,
        Message, Question, Role, SessionUsage, Setting, Update,
    },
    terminals::Terminal,
};
use acp as agent_client_protocol;
use acp::{
    Agent, Client, Lines,
    schema::ProtocolVersion,
    v1::{ConnectionTo, schema::*},
};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{SinkExt, StreamExt, future::BoxFuture};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt as _},
    process::Command as Process,
    sync::{Semaphore, mpsc, oneshot},
};
use tokio_util::{
    codec::{FramedRead, LinesCodec},
    sync::CancellationToken,
};

use crate::{
    process::ProcessGroup,
    workspace::{TEXT_LIMIT, Workspace},
};

const FRAME_LIMIT: usize = 6 * 1024 * 1024;
const CONTROL_TIMEOUT: Duration = Duration::from_secs(22);

pub struct AcpBackend;

impl AgentBackend for AcpBackend {
    fn run(&self, launch: Launch, handle: Handle) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let events = handle.events.clone();
            let status = match run(launch, handle).await {
                Ok(status) => status,
                Err(error) => Some(format!("{error:#}")),
            };
            events.send(Event::Disconnected(status)).await;
        })
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, acp::JsonRpcNotification)]
#[notification(method = "session/update")]
#[serde(rename_all = "camelCase")]
struct WireUpdate {
    session_id: String,
    update: Value,
}

#[derive(Clone, Debug, Deserialize, Serialize, acp::JsonRpcRequest)]
#[request(method = "session/set_model", response = Value)]
#[serde(rename_all = "camelCase")]
struct LegacyModel {
    session_id: SessionId,
    model_id: String,
}

struct Shared {
    workspace: Workspace,
    events: Emitter,
    owned: Mutex<Option<SessionId>>,
    turn: Mutex<Option<CancellationToken>>,
    auth_request: Mutex<Option<(RequestId, CancellationToken)>>,
    life: CancellationToken,
    terminals: Mutex<HashMap<String, Arc<Terminal>>>,
    next_terminal: std::sync::atomic::AtomicU64,
    questions: Arc<Semaphore>,
}

impl Shared {
    fn owns(&self, id: &SessionId) -> bool {
        self.owned.lock().unwrap().as_ref() == Some(id)
    }

    fn require_turn(&self, id: &SessionId) -> acp::Result<CancellationToken> {
        if !self.owns(id) {
            return Err(Error::session_not_found(id.clone()).into());
        }
        self.turn
            .lock()
            .unwrap()
            .clone()
            .filter(|turn| !turn.is_cancelled())
            .ok_or_else(acp::Error::request_cancelled)
    }

    fn terminal(&self, session: &SessionId, id: &TerminalId) -> acp::Result<Arc<Terminal>> {
        if !self.owns(session) {
            return Err(Error::session_not_found(session.clone()).into());
        }
        self.terminals
            .lock()
            .unwrap()
            .get(id.0.as_ref())
            .cloned()
            .ok_or_else(acp::Error::invalid_params)
    }

    async fn ask(&self, request: Interaction, turn: CancellationToken) -> Decision {
        let Ok(_permit) = self.questions.clone().try_acquire_owned() else {
            return Decision::Cancel;
        };
        let (answer, response) = oneshot::channel();
        tokio::select! {
            _ = turn.cancelled() => Decision::Cancel,
            _ = self.life.cancelled() => Decision::Cancel,
            result = async {
                self.events.send(Event::Question(Question { request, answer })).await;
                response.await.unwrap_or(Decision::Cancel)
            } => result,
        }
    }
}

async fn run(launch: Launch, handle: Handle) -> Result<Option<String>> {
    let executable = launch.spec.executable_path(&launch.workspace.root)?;
    let cwd = launch
        .workspace
        .directory(launch.spec.cwd.as_deref().unwrap_or(&launch.workspace.root))?;
    let environment = launch.spec.environment();
    let secrets: Vec<_> = launch
        .spec
        .env_from
        .keys()
        .filter_map(|key| environment.get(std::ffi::OsStr::new(key)))
        .filter_map(|value| value.to_str())
        .filter(|value| value.len() >= 5)
        .map(str::to_owned)
        .collect();
    let mut command = Process::new(&executable);
    command
        .args(&launch.spec.args)
        .current_dir(cwd)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, mut group) = ProcessGroup::spawn(&mut command)
        .with_context(|| format!("Could not start {}", launch.spec.name))?;
    if let Some(pid) = group.id() {
        handle.events.send(Event::Process(pid)).await;
    }
    let stdout = child.stdout.take().context("Missing ACP stdout")?;
    let stdin = child.stdin.take().context("Missing ACP stdin")?;
    let mut stderr = child.stderr.take().context("Missing ACP stderr")?;
    let stderr_task = tokio::spawn(async move {
        // Do not persist raw stderr: agents can write credentials or prompts there.
        let mut buffer = [0; 8192];
        let mut bytes = 0_u64;
        while let Ok(n) = stderr.read(&mut buffer).await {
            if n == 0 {
                break;
            }
            bytes = bytes.saturating_add(n as u64);
        }
        bytes
    });
    let life = handle.cancel.child_token();
    let shared = Arc::new(Shared {
        workspace: launch.workspace.clone(),
        events: handle.events,
        owned: Mutex::new(None),
        turn: Mutex::new(None),
        auth_request: Mutex::new(None),
        life: life.clone(),
        terminals: Mutex::new(HashMap::new()),
        next_terminal: std::sync::atomic::AtomicU64::new(1),
        questions: Arc::new(Semaphore::new(6)),
    });

    // The SDK's transport channel is unbounded. Limit admitted session updates
    // before handing them over, and release a slot only after dispatch passes UI backpressure.
    let gate = Arc::new(Semaphore::new(12));
    let incoming = FramedRead::new(stdout, LinesCodec::new_with_max_length(FRAME_LIMIT)).then({
        let gate = gate.clone();
        move |line| {
            let gate = gate.clone();
            async move {
                let line = line.map_err(io::Error::other)?;
                #[derive(Deserialize)]
                struct Header {
                    method: Option<String>,
                    id: Option<Value>,
                    params: Option<UpdateHeader>,
                }
                #[derive(Deserialize)]
                struct UpdateHeader {
                    #[serde(rename = "sessionId")]
                    _session_id: String,
                    #[serde(rename = "update")]
                    _update: serde::de::IgnoredAny,
                }
                if serde_json::from_str::<Header>(&line).is_ok_and(|header| {
                    header.method.as_deref() == Some("session/update")
                        && header.id.is_none()
                        && header.params.is_some()
                }) && let Ok(slot) = gate.acquire().await
                {
                    slot.forget();
                }
                Ok(line)
            }
        }
    });
    let outgoing = futures::sink::unfold(stdin, |mut pipe, line: String| async move {
        pipe.write_all(line.as_bytes()).await?;
        pipe.write_all(b"\n").await?;
        pipe.flush().await?;
        Ok::<_, io::Error>(pipe)
    })
    .sink_map_err(io::Error::other);
    let transport = Lines::new(outgoing, incoming);
    let mut status = String::new();

    let connection = Client
        .v1()
        .name("Oxide")
        .on_receive_notification(
            {
                let shared = shared.clone();
                async move |notification: WireUpdate, _| {
                    gate.add_permits(1);
                    if shared.owns(&SessionId::new(notification.session_id))
                        && let Some(update) = convert_update(notification.update)
                    {
                        shared.events.send(Event::Update(update)).await;
                    }
                    Ok(())
                }
            },
            acp::on_receive_notification!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |request: ReadTextFileRequest,
                            respond: acp::v1::Responder<ReadTextFileResponse>,
                            _| {
                    let result = async {
                        shared.require_turn(&request.session_id)?;
                        let workspace = shared.workspace.clone();
                        tokio::task::spawn_blocking(move || -> Result<_> {
                            workspace.agent_path(&request.path, false)?;
                            let content = workspace.read(&request.path, TEXT_LIMIT)?;
                            let first = request.line.unwrap_or(1).saturating_sub(1) as usize;
                            let limit = request.limit.map_or(usize::MAX, |limit| limit as usize);
                            Ok(ReadTextFileResponse::new(
                                content
                                    .split_inclusive('\n')
                                    .skip(first)
                                    .take(limit)
                                    .collect::<String>(),
                            ))
                        })
                        .await
                        .map_err(rpc_error)?
                        .map_err(rpc_error)
                    }
                    .await;
                    respond.respond_with_result(result)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |request: WriteTextFileRequest,
                            respond: acp::v1::Responder<WriteTextFileResponse>,
                            _| {
                    let result = async {
                        let turn = shared.require_turn(&request.session_id)?;
                        let workspace = shared.workspace.clone();
                        let edit = tokio::task::spawn_blocking(move || {
                            if turn.is_cancelled() {
                                bail!("The turn was cancelled");
                            }
                            workspace.write_for_agent(&request.path, request.content)
                        })
                        .await
                        .map_err(rpc_error)?
                        .map_err(rpc_error)?;
                        if let Some(edit) = edit {
                            shared.events.send(Event::Wrote(edit)).await;
                        }
                        Ok(WriteTextFileResponse::new())
                    }
                    .await;
                    respond.respond_with_result(result)
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |request: RequestPermissionRequest,
                            respond: acp::v1::Responder<RequestPermissionResponse>,
                            cx: ConnectionTo<Agent>| {
                    let turn = match shared.require_turn(&request.session_id) {
                        Ok(turn) => turn,
                        Err(error) => return respond.respond_with_error(error),
                    };
                    let shared = shared.clone();
                    cx.spawn(async move {
                        let options = request
                            .options
                            .iter()
                            .take(32)
                            .map(|option| Choice {
                                value: json!(option.option_id),
                                label: option.name.clone(),
                                description: serde_json::to_value(option.kind)
                                    .ok()
                                    .and_then(|kind| kind.as_str().map(str::to_owned))
                                    .unwrap_or_default(),
                            })
                            .collect();
                        let details = request
                            .tool_call
                            .fields
                            .raw_input
                            .as_ref()
                            .map(|input| capped(&input.to_string(), 8192))
                            .unwrap_or_default();
                        let title = request
                            .tool_call
                            .fields
                            .title
                            .unwrap_or_else(|| "Agent tool call".into());
                        let action = shared
                            .ask(
                                Interaction::Permission {
                                    title,
                                    options,
                                    details,
                                },
                                turn,
                            )
                            .await;
                        let outcome = match action {
                            Decision::Selected(id)
                                if request
                                    .options
                                    .iter()
                                    .any(|option| option.option_id.0.as_ref() == id) =>
                            {
                                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(
                                    id,
                                ))
                            }
                            _ => RequestPermissionOutcome::Cancelled,
                        };
                        respond.respond(RequestPermissionResponse::new(outcome))
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |request: CreateElicitationRequest,
                            respond: acp::v1::Responder<CreateElicitationResponse>,
                            cx: ConnectionTo<Agent>| {
                    let ElicitationMode::Form(form) = request.mode else {
                        return respond.respond_with_error(acp::Error::invalid_params());
                    };
                    let scope = match &form.scope {
                        ElicitationScope::Session(scope) => shared.require_turn(&scope.session_id),
                        ElicitationScope::Request(scope) => shared
                            .auth_request
                            .lock()
                            .unwrap()
                            .as_ref()
                            .filter(|(id, _)| *id == scope.request_id)
                            .map(|(_, token)| token.clone())
                            .ok_or_else(acp::Error::invalid_params),
                        _ => Err(acp::Error::invalid_params()),
                    };
                    let turn = match scope {
                        Ok(turn) => turn,
                        Err(error) => return respond.respond_with_error(error),
                    };
                    let schema = serde_json::to_value(&form.requested_schema).map_err(rpc_error)?;
                    let shared = shared.clone();
                    cx.spawn(async move {
                        let action = match shared
                            .ask(
                                Interaction::Form {
                                    message: request.message,
                                    schema,
                                },
                                turn,
                            )
                            .await
                        {
                            Decision::Form(content) => {
                                let content: std::collections::BTreeMap<
                                    String,
                                    ElicitationContentValue,
                                > = serde_json::from_value(json!(content)).map_err(rpc_error)?;
                                ElicitationAction::Accept(
                                    ElicitationAcceptAction::new().content(content),
                                )
                            }
                            Decision::Deny => ElicitationAction::Decline,
                            _ => ElicitationAction::Cancel,
                        };
                        respond.respond(CreateElicitationResponse::new(action))
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |request: CreateTerminalRequest,
                            respond: acp::v1::Responder<CreateTerminalResponse>,
                            cx: ConnectionTo<Agent>| {
                    let turn = match shared.require_turn(&request.session_id) {
                        Ok(turn) => turn,
                        Err(error) => return respond.respond_with_error(error),
                    };
                    let shared = shared.clone();
                    cx.spawn(async move {
                        let result = create_terminal(&shared, request, turn).await;
                        respond.respond_with_result(result)
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |req: TerminalOutputRequest,
                            respond: acp::v1::Responder<TerminalOutputResponse>,
                            _| {
                    respond.respond_with_result(
                        shared
                            .terminal(&req.session_id, &req.terminal_id)
                            .map(|term| term.output()),
                    )
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |req: KillTerminalRequest,
                            respond: acp::v1::Responder<KillTerminalResponse>,
                            _| {
                    respond.respond_with_result(
                        shared
                            .terminal(&req.session_id, &req.terminal_id)
                            .map(|term| {
                                term.kill();
                                KillTerminalResponse::new()
                            }),
                    )
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |req: WaitForTerminalExitRequest,
                            respond: acp::v1::Responder<WaitForTerminalExitResponse>,
                            cx: ConnectionTo<Agent>| {
                    let terminal = match shared.terminal(&req.session_id, &req.terminal_id) {
                        Ok(term) => term,
                        Err(error) => return respond.respond_with_error(error),
                    };
                    let exit = terminal.wait_handle();
                    cx.spawn(async move {
                        let result = Terminal::wait(exit)
                            .await
                            .map(WaitForTerminalExitResponse::new)
                            .map_err(rpc_error);
                        respond.respond_with_result(result)
                    })
                }
            },
            acp::on_receive_request!(),
        )
        .on_receive_request(
            {
                let shared = shared.clone();
                async move |req: ReleaseTerminalRequest,
                            respond: acp::v1::Responder<ReleaseTerminalResponse>,
                            _| {
                    let result = if shared.owns(&req.session_id) {
                        shared
                            .terminals
                            .lock()
                            .unwrap()
                            .remove(req.terminal_id.0.as_ref())
                            .ok_or_else(acp::Error::invalid_params)
                    } else {
                        Err(Error::session_not_found(req.session_id).into())
                    };
                    match result {
                        Ok(terminal) => {
                            terminal.kill();
                            shared
                                .events
                                .send(terminal_summary(req.terminal_id.0.to_string(), &terminal))
                                .await;
                            respond.respond(ReleaseTerminalResponse::new())
                        }
                        Err(error) => respond.respond_with_error(error),
                    }
                }
            },
            acp::on_receive_request!(),
        )
        .connect_with(transport, {
            let shared = shared.clone();
            let secrets = &secrets;
            |cx: ConnectionTo<Agent>| drive(cx, shared, launch, handle.commands, secrets)
        });

    tokio::pin!(connection);
    tokio::select! {
        result = &mut connection => {
            match result {
                Ok(()) => {}
                Err(error) => status = safe_error(&error, &secrets),
            }
        }
        _ = handle.cancel.cancelled() => {
            let _ = tokio::time::timeout(Duration::from_millis(1100), &mut connection).await;
        }
    }
    let intentional = handle.cancel.is_cancelled() || life.is_cancelled();
    life.cancel();
    shared.terminals.lock().unwrap().clear();
    let exit = child.try_wait().ok().flatten();
    group.kill();
    let _ = child.kill().await;
    let mut stderr_task = stderr_task;
    let stderr = tokio::time::timeout(Duration::from_millis(200), &mut stderr_task)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    stderr_task.abort();
    if intentional {
        return Ok(None);
    }
    if status.is_empty() {
        status = "Agent connection closed".into();
    }
    if let Some(exit) = exit {
        status.push_str(&format!(" ({exit})"));
    }
    if stderr > 0 {
        status.push_str(&format!(" · {stderr} stderr bytes withheld"));
    }
    Ok(Some(status))
}

async fn create_terminal(
    shared: &Shared,
    request: CreateTerminalRequest,
    turn: CancellationToken,
) -> acp::Result<CreateTerminalResponse> {
    let bytes: usize = request.args.iter().map(String::len).sum::<usize>()
        + request
            .env
            .iter()
            .map(|var| var.name.len() + var.value.len())
            .sum::<usize>();
    if request.command.is_empty()
        || request.command.len() > 4096
        || request.command.contains('\0')
        || request.args.len() > 128
        || request.env.len() > 32
        || bytes > 32 * 1024
        || request.args.iter().any(|arg| arg.contains('\0'))
        || request.env.iter().any(|var| {
            var.name.is_empty() || var.name.contains(['=', '\0']) || var.value.contains('\0')
        })
    {
        return Err(
            acp::Error::invalid_params().data("Terminal launch parameters exceed supported limits")
        );
    }
    let cwd = request.cwd.as_deref().unwrap_or(&shared.workspace.root);
    if !cwd.is_absolute() {
        return Err(acp::Error::invalid_params());
    }
    let cwd = shared.workspace.directory(cwd).map_err(rpc_error)?;
    let view = Interaction::Terminal {
        command: request.command.clone(),
        args: request.args.clone(),
        cwd: cwd.clone(),
        env: request
            .env
            .iter()
            .map(|var| (var.name.clone(), var.value.clone()))
            .collect(),
    };
    if !matches!(shared.ask(view, turn.clone()).await, Decision::Allow) || turn.is_cancelled() {
        return Err(acp::Error::request_cancelled());
    }
    let mut terminals = shared.terminals.lock().unwrap();
    if terminals.len() >= 8 {
        return Err(
            acp::Error::internal_error().data("Maximum of eight agent commands per session")
        );
    }
    let id = format!(
        "terminal-{}",
        shared
            .next_terminal
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let term = Terminal::start(request, &cwd, turn).map_err(rpc_error)?;
    terminals.insert(id.clone(), Arc::new(term));
    Ok(CreateTerminalResponse::new(id))
}

fn terminal_summary(id: String, terminal: &Terminal) -> Event {
    let output = terminal.output();
    let exit = output.exit_status.map(|status| {
        status
            .exit_code
            .map(|code| format!("Exit {code}"))
            .or(status.signal)
            .unwrap_or_else(|| "Exited".into())
    });
    let output = output
        .output
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        .collect();
    Event::TerminalLog { id, output, exit }
}

async fn drive(
    cx: ConnectionTo<Agent>,
    shared: Arc<Shared>,
    launch: Launch,
    mut commands: mpsc::Receiver<Command>,
    secrets: &[String],
) -> acp::Result<()> {
    let mut caps = ClientCapabilities::new()
        .fs(FileSystemCapabilities::new()
            .read_text_file(true)
            .write_text_file(true))
        .terminal(true)
        .auth(AuthCapabilities::new().terminal(launch.terminal_auth))
        .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()));
    let mut config_caps = ClientSessionCapabilities::new();
    config_caps.config_options = Some(
        SessionConfigOptionsCapabilities::new().boolean(BooleanConfigOptionCapabilities::new()),
    );
    caps.session = Some(config_caps);
    let request = InitializeRequest::new(ProtocolVersion::V1)
        .client_capabilities(caps)
        .client_info(Implementation::new("oxide", env!("CARGO_PKG_VERSION")).title("Oxide"));
    let init = request_with_timeout(&cx, request).await?;
    if init.protocol_version != ProtocolVersion::V1 {
        return Err(acp::Error::invalid_params().data("Agent did not negotiate ACP v1"));
    }
    let granted = init.agent_capabilities;
    let list = granted.session_capabilities.list.is_some();
    let load = granted.load_session || granted.session_capabilities.resume.is_some();
    let delete = granted.session_capabilities.delete.is_some();
    let fork = granted.session_capabilities.fork.is_some() && load;
    let version = init.agent_info.map_or_else(
        || "Version unavailable".into(),
        |info| format!("{} {}", info.name, info.version),
    );
    let auth = init.auth_methods.iter().map(auth_method).collect();
    shared
        .events
        .send(Event::Connected {
            version,
            auth,
            capabilities: Capabilities {
                load,
                list,
                delete,
                image: granted.prompt_capabilities.image,
                embedded: granted.prompt_capabilities.embedded_context,
                logout: granted.auth.logout.is_some(),
                fork,
            },
        })
        .await;

    let needs_sign_in = granted.auth.status.is_some()
        && tokio::time::timeout(
            Duration::from_secs(2),
            request_with_timeout(&cx, AuthStatusRequest::new()),
        )
        .await
        .is_ok_and(|result| {
            result.is_ok_and(|account| account.state == AuthState::Unauthenticated)
        });
    let mut session = if needs_sign_in {
        shared.events.send(Event::SignInRequired).await;
        None
    } else {
        match setup(&cx, &shared, &launch, &granted).await {
            Ok(id) => Some(id),
            Err(error) if error.code == acp::ErrorCode::AUTH_REQUIRED => {
                shared.events.send(Event::SignInRequired).await;
                None
            }
            Err(error) => {
                show_error(&shared, &error, secrets).await;
                None
            }
        }
    };
    loop {
        let idle = launch.idle.unwrap_or(Duration::from_secs(365 * 24 * 3600));
        let command = tokio::select! {
            command = commands.recv() => command,
            _ = shared.life.cancelled() => {
                if let Some(id) = session && granted.session_capabilities.close.is_some() {
                    let _ = cx.send_request(CloseSessionRequest::new(id)).block_task().await;
                }
                return Ok(());
            }
            _ = cx.incoming_closed() => return Err(acp::Error::internal_error().data("Agent stdout reached EOF")),
            _ = tokio::time::sleep(idle) => {
                if let Some(id) = session && granted.session_capabilities.close.is_some() {
                    let _ = tokio::time::timeout(Duration::from_secs(2),
                        cx.send_request(CloseSessionRequest::new(id)).block_task()).await;
                }
                shared.life.cancel();
                return Ok(());
            }
        };
        let Some(command) = command else {
            return Ok(());
        };
        let result = match command {
            Command::Authenticate(id) => {
                if !init.auth_methods.iter().any(
                    |method| matches!(method, AuthMethod::Agent(auth) if auth.id.0.as_ref() == id),
                ) {
                    Err(acp::Error::invalid_params())
                } else {
                    let token = shared.life.child_token();
                    let request = cx.prepare_request(AuthenticateRequest::new(id));
                    *shared.auth_request.lock().unwrap() =
                        Some((request.id().clone(), token.clone()));
                    let result = tokio::select! {
                        result = tokio::time::timeout(Duration::from_secs(300), request.block_task()) =>
                            result.unwrap_or_else(|_| Err(acp::Error::internal_error().data("Authentication timed out"))),
                        _ = token.cancelled() => Err(acp::Error::request_cancelled()),
                    };
                    *shared.auth_request.lock().unwrap() = None;
                    token.cancel();
                    match result {
                        Ok(_) if session.is_some() => {
                            if let Some(id) = &session {
                                shared
                                    .events
                                    .send(Event::Ready {
                                        id: id.0.to_string(),
                                        replace_history: false,
                                        settings: Vec::new(),
                                    })
                                    .await;
                            }
                            Ok(())
                        }
                        Ok(_) => setup(&cx, &shared, &launch, &granted).await.map(|id| {
                            session = Some(id);
                        }),
                        Err(error) => Err(error),
                    }
                }
            }
            Command::SignOut if granted.auth.logout.is_some() => {
                match request_with_timeout(&cx, LogoutRequest::new()).await {
                    Ok(_) => {
                        shared.events.send(Event::AgentSignedOut).await;
                        shared.life.cancel();
                        return Ok(());
                    }
                    Err(error) => Err(error),
                }
            }
            Command::Fork if fork => match &session {
                Some(id) => match request_with_timeout(
                    &cx,
                    ForkSessionRequest::new(id.clone(), launch.workspace.root.clone()),
                )
                .await
                {
                    Ok(response) => {
                        shared
                            .events
                            .send(Event::AgentFork(HistoryItem {
                                agent: launch.spec.id.clone(),
                                workspace: launch.workspace.root.clone(),
                                id: response.session_id.0.to_string(),
                                title: "Branched conversation".into(),
                                resumable: true,
                                native_codex: false,
                                local_title: false,
                                messages: Default::default(),
                            }))
                            .await;
                        Ok(())
                    }
                    Err(error) => Err(error),
                },
                None => Err(acp::Error::invalid_request().data("Connect a session first")),
            },
            Command::History(cursor) if list => {
                match request_with_timeout(
                    &cx,
                    ListSessionsRequest::new()
                        .cwd(launch.workspace.root.clone())
                        .cursor(cursor),
                )
                .await
                {
                    Ok(response) => {
                        let items = response
                            .sessions
                            .into_iter()
                            .filter(|item| item.cwd == launch.workspace.root)
                            .take(150)
                            .map(|item| HistoryItem {
                                agent: launch.spec.id.clone(),
                                workspace: launch.workspace.root.clone(),
                                id: item.session_id.0.to_string(),
                                title: item.title.unwrap_or_else(|| "Conversation".into()),
                                resumable: load,
                                native_codex: false,
                                local_title: false,
                                messages: Default::default(),
                            })
                            .collect();
                        shared
                            .events
                            .send(Event::History {
                                items,
                                next: response.next_cursor,
                                named: Default::default(),
                            })
                            .await;
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            Command::Delete(id)
                if delete
                    && list
                    && session
                        .as_ref()
                        .is_none_or(|active| active.0.as_ref() != id) =>
            {
                match request_with_timeout(&cx, DeleteSessionRequest::new(id.clone())).await {
                    Ok(_) => {
                        shared.events.send(Event::Deleted(id)).await;
                        Ok(())
                    }
                    Err(error) => Err(error),
                }
            }
            Command::Setting { id, value } => {
                if let Some(session) = &session {
                    set_option(&cx, &shared, session.clone(), id, value).await
                } else {
                    Err(acp::Error::invalid_request().data("Connect a session first"))
                }
            }
            Command::Prompt { text, attachments } => {
                if let Some(session) = &session {
                    let result = prompt(
                        &cx,
                        &shared,
                        session.clone(),
                        &granted.prompt_capabilities,
                        text,
                        attachments,
                        &mut commands,
                    )
                    .await;
                    if matches!(&result, Err(error) if error.code == acp::ErrorCode::REQUEST_CANCELLED)
                    {
                        return result;
                    }
                    result
                } else {
                    Err(acp::Error::invalid_request().data("Connect a session first"))
                }
            }
            Command::Stop => Ok(()),
            _ => Err(acp::Error::method_not_found()),
        };
        if let Err(error) = result {
            show_error(&shared, &error, secrets).await;
        }
    }
}

async fn setup(
    cx: &ConnectionTo<Agent>,
    shared: &Arc<Shared>,
    launch: &Launch,
    caps: &AgentCapabilities,
) -> acp::Result<SessionId> {
    let cwd = &launch.workspace.root;
    let (id, state, replace_history) = if let Some(id) = &launch.restore {
        let session = SessionId::new(id.clone());
        if !caps.load_session && caps.session_capabilities.resume.is_none() {
            return Err(acp::Error::method_not_found()
                .data("This agent does not support restoring conversations"));
        }
        *shared.owned.lock().unwrap() = Some(session.clone());
        let (result, replay) = if caps.load_session {
            shared.events.send(Event::ReplayStarted).await;
            (
                request_with_timeout(cx, LoadSessionRequest::new(session.clone(), cwd.clone()))
                    .await
                    .map(|response| serde_json::to_value(response).unwrap_or_default()),
                true,
            )
        } else {
            (
                request_with_timeout(cx, ResumeSessionRequest::new(session.clone(), cwd.clone()))
                    .await
                    .map(|response| serde_json::to_value(response).unwrap_or_default()),
                false,
            )
        };
        match result {
            Ok(state) => (session, state, replay),
            Err(error) => {
                *shared.owned.lock().unwrap() = None;
                return Err(error);
            }
        }
    } else {
        // Preserve only the legacy model fields dropped by the current stable schema
        // using a typed SDK request with an untyped response for these two setup methods.
        let (sent, response) = oneshot::channel();
        let owner = shared.clone();
        cx.prepare_request(NewWithLegacy {
            cwd: cwd.clone(),
            mcp_servers: Vec::new(),
        })
        .on_receiving_result(move |result| async move {
            if let Ok(value) = &result
                && let Some(id) = value["sessionId"].as_str()
            {
                *owner.owned.lock().unwrap() = Some(SessionId::new(id.to_owned()));
            }
            let _ = sent.send(result);
            Ok(())
        })?;
        let response = tokio::time::timeout(CONTROL_TIMEOUT, response)
            .await
            .map_err(|_| acp::Error::internal_error().data("Creating a session timed out"))?
            .map_err(|_| {
                acp::Error::internal_error().data("Creating a session was interrupted")
            })??;
        let parsed: NewSessionResponse =
            serde_json::from_value(response.clone()).map_err(rpc_error)?;
        (parsed.session_id, response, false)
    };
    *shared.owned.lock().unwrap() = Some(id.clone());
    if let Some(commands) = advertised_commands(&state["availableCommands"]) {
        shared
            .events
            .send(Event::Update(Update::Commands(commands)))
            .await;
    }
    shared
        .events
        .send(Event::Ready {
            id: id.0.to_string(),
            replace_history,
            settings: settings(&state),
        })
        .await;
    Ok(id)
}

#[derive(Clone, Debug, Deserialize, Serialize, acp::JsonRpcRequest)]
#[request(method = "session/new", response = Value)]
#[serde(rename_all = "camelCase")]
struct NewWithLegacy {
    cwd: PathBuf,
    mcp_servers: Vec<McpServer>,
}

async fn set_option(
    cx: &ConnectionTo<Agent>,
    shared: &Shared,
    session: SessionId,
    id: String,
    value: Value,
) -> acp::Result<()> {
    let update = match id.as_str() {
        "_legacy_model" => {
            let model = value.as_str().ok_or_else(acp::Error::invalid_params)?;
            request_with_timeout(
                cx,
                LegacyModel {
                    session_id: session,
                    model_id: model.into(),
                },
            )
            .await?;
            Update::SettingValue(id, value)
        }
        "_legacy_mode" => {
            let mode = value.as_str().ok_or_else(acp::Error::invalid_params)?;
            request_with_timeout(cx, SetSessionModeRequest::new(session, mode.to_owned())).await?;
            Update::Mode(mode.into())
        }
        _ => {
            let value = match value {
                Value::String(value) => SessionConfigOptionValue::value_id(value),
                Value::Bool(value) => SessionConfigOptionValue::boolean(value),
                _ => return Err(acp::Error::invalid_params()),
            };
            let response =
                request_with_timeout(cx, SetSessionConfigOptionRequest::new(session, id, value))
                    .await?;
            Update::Settings(settings(
                &serde_json::to_value(response).map_err(rpc_error)?,
            ))
        }
    };
    shared.events.send(Event::Update(update)).await;
    Ok(())
}

async fn prompt(
    cx: &ConnectionTo<Agent>,
    shared: &Shared,
    session: SessionId,
    caps: &PromptCapabilities,
    text: String,
    attachments: Vec<Attachment>,
    commands: &mut mpsc::Receiver<Command>,
) -> acp::Result<()> {
    let mut content = Vec::new();
    if !text.is_empty() {
        content.push(ContentBlock::Text(TextContent::new(text.clone())));
    }
    for item in attachments {
        match item {
            Attachment::Text { label, path, text } if caps.embedded_context && path.is_some() => {
                let uri = file_uri(&path.unwrap());
                content.push(ContentBlock::Resource(EmbeddedResource::new(
                    EmbeddedResourceResource::TextResourceContents(
                        TextResourceContents::new(text, uri).mime_type("text/plain"),
                    ),
                )));
                content.push(ContentBlock::Text(TextContent::new(format!(
                    "Attached context: {label}"
                ))));
            }
            Attachment::Text { label, text, .. } => content.push(ContentBlock::Text(
                TextContent::new(format!("Attached context: {label}\n\n{text}")),
            )),
            Attachment::Image { mime, data, .. } if caps.image => content.push(
                ContentBlock::Image(ImageContent::new(STANDARD.encode(data), mime)),
            ),
            Attachment::Image { .. } => {
                return Err(acp::Error::invalid_params().data("This agent does not accept images"));
            }
        }
    }
    let turn = shared.life.child_token();
    *shared.turn.lock().unwrap() = Some(turn.clone());
    let display = if text.is_empty() {
        "[Image]".into()
    } else {
        text
    };
    shared.events.send(Event::PromptStarted(display)).await;
    let response = cx
        .send_request(PromptRequest::new(session.clone(), content))
        .block_task();
    tokio::pin!(response);
    let result = loop {
        tokio::select! {
            result = &mut response => break result,
            _ = shared.life.cancelled() => {
                let _ = cx.send_notification(CancelNotification::new(session.clone()));
                break Err(acp::Error::request_cancelled());
            }
            command = commands.recv() => {
                match command {
                    Some(Command::Stop) => {
                        turn.cancel();
                        cx.send_notification(CancelNotification::new(session.clone()))?;
                        break tokio::time::timeout(Duration::from_secs(8), &mut response).await
                            .unwrap_or_else(|_| Err(acp::Error::request_cancelled().data("Agent did not stop within eight seconds")));
                    }
                    Some(_) => shared.events.send(Event::Error { message: "Wait for the current turn to finish".into(), auth_required: false }).await,
                    None => break Err(acp::Error::request_cancelled()),
                }
            }
        }
    };
    turn.cancel();
    *shared.turn.lock().unwrap() = None;
    let terminals = std::mem::take(&mut *shared.terminals.lock().unwrap());
    for (id, terminal) in terminals {
        terminal.kill();
        shared.events.send(terminal_summary(id, &terminal)).await;
    }
    let reason = result
        .as_ref()
        .map(|response| {
            json!(response.stop_reason)
                .as_str()
                .unwrap_or("finished")
                .replace('_', " ")
        })
        .unwrap_or_else(|_| "Turn ended".into());
    shared.events.send(Event::PromptFinished(reason)).await;
    result.map(|_| ())
}

async fn request_with_timeout<R: acp::JsonRpcRequest>(
    cx: &ConnectionTo<Agent>,
    request: R,
) -> acp::Result<R::Response> {
    tokio::time::timeout(CONTROL_TIMEOUT, cx.send_request(request).block_task())
        .await
        .map_err(|_| acp::Error::internal_error().data("The agent request timed out"))?
}

fn auth_method(method: &AuthMethod) -> Auth {
    let terminal = match method {
        AuthMethod::Terminal(method) => Some(AuthTerminal {
            args: method.args.clone(),
            env: method
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }),
        _ => None,
    };
    Auth {
        id: method.id().0.to_string(),
        label: method.name().into(),
        description: method.description().unwrap_or_default().into(),
        terminal,
    }
}

fn settings(state: &Value) -> Vec<Setting> {
    let mut result = Vec::new();
    if let Some(options) = state["configOptions"].as_array() {
        for option in options.iter().take(32) {
            let Some(id) = option["id"].as_str() else {
                continue;
            };
            let current = option["currentValue"].clone();
            let choices = if option["type"] == "boolean" {
                vec![
                    choice(json!(true), "On", ""),
                    choice(json!(false), "Off", ""),
                ]
            } else {
                let mut choices = Vec::new();
                if let Some(items) = option["options"].as_array() {
                    for item in items.iter().take(100) {
                        if let Some(options) = item["options"].as_array() {
                            for item in options.iter().take(100) {
                                if item["value"].is_string() {
                                    choices.push(choice(
                                        item["value"].clone(),
                                        item["name"].as_str().unwrap_or_default(),
                                        item["description"].as_str().unwrap_or_default(),
                                    ));
                                }
                            }
                        } else if item["value"].is_string() {
                            choices.push(choice(
                                item["value"].clone(),
                                item["name"].as_str().unwrap_or_default(),
                                item["description"].as_str().unwrap_or_default(),
                            ));
                        }
                    }
                }
                choices.truncate(150);
                choices
            };
            if !choices.is_empty() {
                result.push(Setting {
                    id: id.into(),
                    current,
                    choices,
                    label: option["name"].as_str().unwrap_or(id).into(),
                    description: option["description"].as_str().unwrap_or_default().into(),
                    category: option["category"].as_str().unwrap_or_default().into(),
                });
            }
        }
    }
    for (key, category, list, current, id_key) in [
        ("modes", "mode", "availableModes", "currentModeId", "id"),
        (
            "models",
            "model",
            "availableModels",
            "currentModelId",
            "modelId",
        ),
    ] {
        if result.iter().any(|option| option.category == category) {
            continue;
        }
        if let Some(items) = state[key][list].as_array() {
            let choices = items
                .iter()
                .take(150)
                .filter_map(|item| {
                    Some(choice(
                        json!(item[id_key].as_str()?),
                        item["name"].as_str()?,
                        item["description"].as_str().unwrap_or_default(),
                    ))
                })
                .collect();
            result.push(Setting {
                id: format!("_legacy_{category}"),
                label: if key == "modes" {
                    "Mode".into()
                } else {
                    "Model".into()
                },
                description: String::new(),
                category: category.into(),
                current: state[key][current].clone(),
                choices,
            });
        }
    }
    result
}

fn choice(value: Value, label: &str, description: &str) -> Choice {
    Choice {
        value,
        label: capped(label, 128),
        description: capped(description, 512),
    }
}

fn convert_update(mut value: Value) -> Option<Update> {
    let kind = value["sessionUpdate"].as_str()?.to_owned();
    let role = match kind.as_str() {
        "user_message_chunk" => Some(Role::User),
        "agent_message_chunk" => Some(Role::Agent),
        "agent_thought_chunk" => Some(Role::Thought),
        _ => None,
    };
    if let Some(role) = role {
        let block = &value["content"];
        let text = if let Some(text) = block["text"].as_str() {
            text.to_owned()
        } else if let Some(uri) = block["uri"].as_str() {
            format!("[{}]({uri})", block["name"].as_str().unwrap_or("Resource"))
        } else {
            String::new()
        };
        return Some(Update::Message(Message::new(
            role,
            capped(&text, 96 * 1024),
            value["messageId"].as_str().map(|id| capped(id, 256)),
        )));
    }
    Some(match kind.as_str() {
        "tool_call" | "tool_call_update" => {
            let id = capped(value["toolCallId"].as_str()?, 256);
            let fields = value.as_object_mut()?;
            fields.remove("_meta");
            fields.remove("sessionUpdate");
            fields.remove("toolCallId");
            fields.retain(|_, entry| entry.to_string().len() <= 96 * 1024);
            Update::Tool { id, fields: value }
        }
        "plan" => Update::Plan(Value::Array(
            value["entries"]
                .as_array()?
                .iter()
                .take(100)
                .cloned()
                .collect(),
        )),
        "session_info_update" => Update::Title(value["title"].as_str()?.to_owned()),
        "available_commands_update" => {
            Update::Commands(advertised_commands(&value["availableCommands"])?)
        }
        "usage_update" => Update::Usage(SessionUsage {
            used: value["used"].as_u64()?,
            size: value["size"].as_u64()?,
            cost: value["cost"]["amount"].as_f64().zip(
                value["cost"]["currency"]
                    .as_str()
                    .map(|unit| capped(unit, 20)),
            ),
        }),
        "config_option_update" => Update::Settings(settings(&value)),
        "current_mode_update" => Update::Mode(capped(value["currentModeId"].as_str()?, 128)),
        _ => Update::Unknown(capped(&kind, 120)),
    })
}

fn advertised_commands(value: &Value) -> Option<Vec<(String, String)>> {
    Some(
        value
            .as_array()?
            .iter()
            .take(150)
            .filter_map(|command| {
                let name = command["name"].as_str()?.trim_start_matches('/').trim();
                if name.is_empty() || name.len() > 80 || name.chars().any(char::is_control) {
                    return None;
                }
                let description = capped(command["description"].as_str().unwrap_or_default(), 512);
                let description = match command["input"]["hint"]
                    .as_str()
                    .filter(|hint| !hint.is_empty())
                {
                    Some(hint) => format!("{description} · {}", capped(hint, 128)),
                    None => description,
                };
                Some((name.to_owned(), description))
            })
            .collect(),
    )
}

fn file_uri(path: &Path) -> String {
    let mut uri = "file://".to_owned();
    for byte in path.to_string_lossy().bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn capped(text: &str, limit: usize) -> String {
    text[..text.floor_char_boundary(text.len().min(limit))].to_owned()
}

fn safe_error(error: &acp::Error, secrets: &[String]) -> String {
    let mut detail = error.message.clone();
    if let Some(data) = &error.data {
        for part in [
            data.as_str(),
            data["message"].as_str(),
            data["errorType"].as_str(),
            data["code"].as_str(),
        ]
        .into_iter()
        .flatten()
        {
            detail.push_str(" · ");
            detail.push_str(part);
        }
    }
    for secret in secrets {
        detail = detail.replace(secret, "[redacted]");
    }
    // Redact common key shapes even when the agent fetched them from native storage.
    detail
        .split_inclusive(char::is_whitespace)
        .map(|word| {
            if ["sk-", "xai-", "ghp_", "AIza", "ya29."]
                .iter()
                .any(|prefix| word.contains(prefix))
            {
                "[redacted] ".to_owned()
            } else {
                word.chars()
                    .filter(|c| !c.is_control() || *c == '\n')
                    .collect::<String>()
            }
        })
        .collect::<String>()
        .chars()
        .take(700)
        .collect()
}

async fn show_error(shared: &Shared, error: &acp::Error, secrets: &[String]) {
    shared
        .events
        .send(Event::Error {
            message: safe_error(error, secrets),
            auth_required: error.code == acp::ErrorCode::AUTH_REQUIRED,
        })
        .await;
}

fn rpc_error(error: impl std::fmt::Display) -> acp::Error {
    acp::Error::internal_error().data(capped(&error.to_string(), 400))
}
