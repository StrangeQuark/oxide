//! Deterministic ACP v1 fixture. Raw JSON lets tests exercise malformed and
//! forward-compatible messages as well as conventional provider responses.
mod mock_codex;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

fn send(message: Value) {
    let mut stdout = io::stdout().lock();
    let _ = writeln!(stdout, "{message}").and_then(|()| stdout.flush());
}

fn result(id: &Value, result: Value) {
    send(json!({"jsonrpc":"2.0", "id":id, "result":result}));
}

fn error(id: &Value, code: i32, message: &str) {
    send(json!({"jsonrpc":"2.0", "id":id, "error":{"code":code,"message":message}}));
}

fn call(id: &str, method: &str, params: Value) {
    send(json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
}

fn update(session: &str, update: Value) {
    send(
        json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session,"update":update}}),
    );
}

fn text(session: &str, kind: &str, message: &str) {
    update(
        session,
        json!({"sessionUpdate":kind,"content":{"type":"text","text":message}}),
    );
}

fn finish(id: &Value, reason: &str) {
    result(id, json!({"stopReason":reason}));
}

fn settings(selected: &str) -> Value {
    json!([
        {"id":"test-model","name":"Model","category":"model","type":"select","currentValue":selected,
            "options":[{"value":"fixture-a","name":"Fixture A"},{"value":"fixture-b","name":"Fixture B"}]},
        {"id":"thought","name":"Reasoning effort","category":"thought_level","type":"select","currentValue":"low",
            "options":[{"value":"low","name":"Low"},{"value":"high","name":"High"}]},
        {"id":"fixture-bool","name":"Extra","type":"boolean","currentValue":false}
    ])
}

struct Fixture {
    cwd: PathBuf,
    session: String,
    turn: Value,
    auth: bool,
    require_auth: bool,
    account_api: bool,
    auth_form: bool,
    auth_reply: Option<Value>,
    cancel: Arc<AtomicBool>,
    terminal: String,
    scenario: String,
}

impl Fixture {
    fn request(&mut self, req: &Value, method: &str) {
        let id = &req["id"];
        let params = &req["params"];
        match method {
            "initialize" => {
                let mut capabilities = json!({"loadSession":true,"promptCapabilities":{"image":true,"embeddedContext":true},
                    "sessionCapabilities":{"list":{},"resume":{},"close":{},"delete":{}}});
                if self.account_api {
                    capabilities["auth"] = json!({"status":{},"logout":{}});
                    capabilities["sessionCapabilities"]["fork"] = json!({});
                }
                result(
                    id,
                    json!({
                        "protocolVersion":1,
                        "agentInfo":{"name":"oxide-fixture","title":"Deterministic Mock","version":"1.0.0"},
                        "agentCapabilities":capabilities,
                        "authMethods":[{"id":"fixture-login","name":"Mock OAuth"},
                            {"id":"fixture-tty","name":"Mock PTY login","type":"terminal","args":["--terminal-login"]}]
                    }),
                );
            }
            "auth/status" if self.account_api => {
                let state = if !self.require_auth {
                    "not_required"
                } else if self.auth {
                    "authenticated"
                } else {
                    "unauthenticated"
                };
                result(id, json!({"state":state}));
            }
            "logout" if self.account_api => {
                self.auth = false;
                result(id, json!({}));
            }
            "authenticate" if params["methodId"] == "fixture-login" => {
                if self.auth_form {
                    self.auth_reply = Some(id.clone());
                    call(
                        "auth-form",
                        "elicitation/create",
                        json!({"mode":"form","requestId":id,
                        "message":"Confirm fixture sign-in","requestedSchema":{"type":"object","properties":{
                            "answer":{"type":"string"}},"required":["answer"]}}),
                    );
                } else {
                    self.auth = true;
                    result(id, json!({}));
                }
            }
            "session/new" | "session/load" | "session/resume"
                if self.require_auth && !self.auth =>
            {
                error(id, -32000, "Authentication required")
            }
            "session/new" | "session/load" | "session/resume" => {
                self.cwd = PathBuf::from(params["cwd"].as_str().unwrap_or("."));
                self.session = params["sessionId"]
                    .as_str()
                    .map_or_else(|| format!("fixture-{}", std::process::id()), str::to_owned);
                if method == "session/load" {
                    text(&self.session, "user_message_chunk", "Replay prompt");
                    text(&self.session, "agent_message_chunk", "Replay reply");
                    update(
                        &self.session,
                        json!({"sessionUpdate":"tool_call","toolCallId":"replay-tool","title":"Replay tool","status":"completed"}),
                    );
                }
                result(
                    id,
                    json!({"sessionId":self.session,"configOptions":settings("fixture-a"),
                    "modes":{"currentModeId":"review","availableModes":[{"id":"review","name":"Review"},{"id":"edit","name":"Edit"}]}}),
                );
                update(
                    &self.session,
                    json!({"sessionUpdate":"available_commands_update","availableCommands":[
                        {"name":"fixture","description":"Run the mock command","input":{"hint":"a value"}}
                    ]}),
                );
            }
            "session/list" => result(
                id,
                json!({"sessions":[
                    {"sessionId":"fixture-history","title":"Fixture history","cwd":params["cwd"]},
                    {"sessionId":"fixture-unrelated","title":"Unrelated","cwd":"/unexpected/workspace"}
                ]}),
            ),
            "session/delete" | "session/close" => result(id, json!({})),
            "session/fork" if self.account_api => {
                assert_eq!(params["sessionId"], self.session);
                assert_eq!(params["cwd"].as_str(), self.cwd.to_str());
                result(id, json!({"sessionId":"fixture-branch"}));
            }
            "session/set_config_option" => {
                let selected = params["value"].as_str().unwrap_or("fixture-a");
                result(id, json!({"configOptions":settings(selected)}));
            }
            "session/set_mode" | "session/set_model" => result(id, json!({})),
            "session/cancel" => {
                self.cancel.store(true, Ordering::Release);
                if !self.turn.is_null() {
                    finish(&self.turn, "cancelled");
                    self.turn = Value::Null;
                }
            }
            "session/prompt" => {
                self.turn = id.clone();
                let prompt = params["prompt"][0]["text"].as_str().unwrap_or_default();
                self.scenario = prompt.into();
                self.prompt(prompt, params);
            }
            _ if !id.is_null() => error(id, -32601, "Mock method not implemented"),
            _ => {}
        }
    }

    fn prompt(&mut self, prompt: &str, params: &Value) {
        if params["sessionId"] != self.session {
            error(&self.turn, -32002, "Wrong fixture session");
            return;
        }
        let session = self.session.as_str();
        if prompt == "crash" {
            std::process::exit(23);
        }
        #[cfg(unix)]
        if prompt == "eof" {
            let background = Command::new("sleep")
                .arg("30")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .ok();
            if let Some(child) = background {
                let _ = std::fs::write(self.cwd.join("fixture-child"), child.id().to_string());
            }
            // Keep the parent alive so the client has to react to stdout EOF.
            unsafe {
                libc::close(libc::STDOUT_FILENO);
            }
            std::thread::sleep(std::time::Duration::from_secs(30));
            return;
        }
        if prompt == "malformed" {
            {
                let mut stdout = io::stdout().lock();
                let _ = writeln!(stdout, "malformed fixture line").and_then(|()| stdout.flush());
            }
            for _ in 0..15 {
                send(json!({"jsonrpc":"2.0", "method":"session/update", "params":{"update":{}}}));
            }
        }
        text(session, "user_message_chunk", prompt);
        if let Some(argument) = prompt.strip_prefix("/fixture ") {
            update(
                session,
                json!({"sessionUpdate":"usage_update","used":29,"size":2000,"cost":{"amount":0.01,"currency":"USD"}}),
            );
            text(
                session,
                "agent_message_chunk",
                &format!("Mock command received {argument}"),
            );
            finish(&self.turn, "end_turn");
            return;
        }
        if prompt == "report an edit" {
            let file = self.cwd.join("sample.txt");
            let before = std::fs::read_to_string(&file).unwrap();
            let after = "Updated by fixture\n";
            std::fs::write(&file, after).unwrap();
            let diff = json!({"type":"diff","path":file,"oldText":before,"newText":after});
            update(
                session,
                json!({"sessionUpdate":"tool_call","toolCallId":"fixture-edit","title":"Edit sample.txt","status":"in_progress","content":[diff]}),
            );
            update(
                session,
                json!({"sessionUpdate":"tool_call_update","toolCallId":"fixture-edit","status":"completed"}),
            );
            text(session, "agent_message_chunk", "Updated sample.txt");
            finish(&self.turn, "end_turn");
            return;
        }
        update(
            session,
            json!({"sessionUpdate":"fixture_future_update","arbitrary":true}),
        );
        if prompt == "flood" || prompt.starts_with("flood ") {
            let marker = prompt
                .strip_prefix("flood ")
                .map(|id| format!("stream-end-{id}"))
                .unwrap_or_else(|| "stream-end".into());
            let session = self.session.clone();
            let turn = self.turn.clone();
            self.cancel = Arc::new(AtomicBool::new(false));
            let cancel = self.cancel.clone();
            std::thread::spawn(move || {
                for i in 0..2400 {
                    if cancel.load(Ordering::Acquire) {
                        return;
                    }
                    let message = format!("chunk {i:04} · mock response\n");
                    text(&session, "agent_message_chunk", &message);
                }
                text(&session, "agent_message_chunk", &marker);
                finish(&turn, "end_turn");
            });
            return;
        }
        update(
            session,
            json!({"sessionUpdate":"plan","entries":[
                {"content":"Check workspace file","priority":"medium","status":"in_progress"}
            ]}),
        );
        text(session, "agent_message_chunk", "Mock evidence: ");
        text(
            session,
            "agent_message_chunk",
            "hello world\n\n```rust\nfn main() {}\n```",
        );
        if prompt == "cancel" {
            call(
                "permission",
                "session/request_permission",
                permission(session),
            );
            return;
        }
        if matches!(prompt, "suite" | "deny") {
            update(
                session,
                json!({"sessionUpdate":"tool_call","toolCallId":"fixture-tool","title":"Exercise callbacks","status":"in_progress"}),
            );
            call(
                "permission",
                "session/request_permission",
                permission(session),
            );
            return;
        }
        if prompt == "invalid-path" {
            call(
                "blocked-read",
                "fs/read_text_file",
                json!({"sessionId":session,"path":"/etc/passwd"}),
            );
            return;
        }
        if prompt == "invalid-session" {
            call(
                "blocked-read",
                "fs/read_text_file",
                json!({"sessionId":"some-other-conversation","path":self.cwd.join("sample.txt")}),
            );
            return;
        }
        if prompt == "dirty" {
            call(
                "blocked-write",
                "fs/write_text_file",
                json!({"sessionId":session,"path":self.cwd.join("sample.txt"),"content":"agent edit"}),
            );
            return;
        }
        if prompt == "credentials" {
            let first = std::env::var("OXIDE_FIXTURE_SELECTED").is_ok();
            let unrelated = std::env::var("OXIDE_FIXTURE_UNRELATED").is_ok();
            text(
                session,
                "agent_message_chunk",
                &format!(" selected={first} unrelated={unrelated}"),
            );
        }
        if prompt == "attachments" {
            let types: Vec<_> = params["prompt"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|block| block["type"].as_str())
                .collect();
            text(
                session,
                "agent_message_chunk",
                &format!(" types={}", types.join(",")),
            );
        }
        finish(&self.turn, "end_turn");
    }

    fn reply(&mut self, message: &Value) {
        let session = &self.session;
        match message["id"].as_str().unwrap_or_default() {
            "auth-form" => {
                if let Some(id) = self.auth_reply.take() {
                    if message["result"]["content"]["answer"] == "ok" {
                        self.auth = true;
                        result(&id, json!({}));
                    } else {
                        error(&id, -32000, "Fixture sign-in declined");
                    }
                }
            }
            "permission" if self.scenario == "cancel" => {}
            "permission" => {
                if message["result"]["outcome"]["optionId"] == "allow" {
                    call(
                        "form",
                        "elicitation/create",
                        json!({"mode":"form","sessionId":session,
                        "message":"Choose the test value","requestedSchema":{"type":"object","properties":{
                            "answer":{"type":"string","enum":["ok","no"]}},"required":["answer"]}}),
                    );
                } else {
                    text(session, "agent_message_chunk", " permission-denied");
                    finish(&self.turn, "end_turn");
                }
            }
            "form" => {
                if message["result"]["content"]["answer"] == "ok" {
                    call(
                        "read",
                        "fs/read_text_file",
                        json!({"sessionId":session,
                        "path":self.cwd.join("sample.txt"),"line":2,"limit":1}),
                    );
                } else {
                    text(
                        session,
                        "agent_message_chunk",
                        &format!(" form-failed {}", message["error"]),
                    );
                    finish(&self.turn, "end_turn");
                }
            }
            "read" => {
                text(
                    session,
                    "agent_message_chunk",
                    &format!(" read={}", message["result"]["content"]),
                );
                call(
                    "write",
                    "fs/write_text_file",
                    json!({"sessionId":session,
                    "path":self.cwd.join("sample.txt"),"content":"updated by fixture\n"}),
                );
            }
            "write" => {
                let command = "printf '0123456789abcdefghijklmnop'; exit 7";
                call(
                    "terminal",
                    "terminal/create",
                    json!({"sessionId":session,"command":"/bin/sh",
                    "args":["-c",command],"cwd":self.cwd,"outputByteLimit":12}),
                );
            }
            "terminal" => {
                self.terminal = message["result"]["terminalId"]
                    .as_str()
                    .unwrap_or_default()
                    .into();
                if self.terminal.is_empty() {
                    finish(&self.turn, "end_turn");
                    return;
                }
                call(
                    "wait",
                    "terminal/wait_for_exit",
                    json!({"sessionId":session,"terminalId":self.terminal}),
                );
            }
            "wait" => {
                text(
                    session,
                    "agent_message_chunk",
                    &format!(" exit={}", message["result"]["exitCode"]),
                );
                call(
                    "output",
                    "terminal/output",
                    json!({"sessionId":session,"terminalId":self.terminal}),
                );
            }
            "output" => {
                text(
                    session,
                    "agent_message_chunk",
                    &format!(
                        " output={} truncated={}",
                        message["result"]["output"], message["result"]["truncated"]
                    ),
                );
                call(
                    "release",
                    "terminal/release",
                    json!({"sessionId":session,"terminalId":self.terminal}),
                );
            }
            "release" => {
                update(
                    session,
                    json!({"sessionUpdate":"tool_call_update","toolCallId":"fixture-tool",
                    "status":"completed","content":[{"type":"terminal","terminalId":self.terminal}]}),
                );
                finish(&self.turn, "end_turn");
            }
            "blocked-read" | "blocked-write" => {
                text(
                    session,
                    "agent_message_chunk",
                    if message["error"].is_object() {
                        " operation-blocked"
                    } else {
                        " operation-allowed"
                    },
                );
                finish(&self.turn, "end_turn");
            }
            _ => {}
        }
    }
}

fn permission(session: &str) -> Value {
    json!({"sessionId":session,"toolCall":{"toolCallId":"fixture-tool","title":"Fixture permission"},
        "options":[{"optionId":"allow","name":"Allow once","kind":"allow_once"},
            {"optionId":"reject","name":"Reject once","kind":"reject_once"}]})
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--native-codex") {
        return mock_codex::run();
    }
    if args.iter().any(|arg| arg == "--version") {
        println!("oxide-fixture 1.0.0");
        return;
    }
    if args.iter().any(|arg| arg == "--terminal-login") {
        println!("Deterministic fixture login finished");
        return;
    }
    let mut fixture = Fixture {
        cwd: PathBuf::new(),
        session: String::new(),
        turn: Value::Null,
        auth: false,
        require_auth: args.iter().any(|arg| arg == "--auth"),
        account_api: args.iter().any(|arg| arg == "--account-api"),
        auth_form: args.iter().any(|arg| arg == "--auth-form"),
        auth_reply: None,
        cancel: Arc::new(AtomicBool::new(false)),
        terminal: String::new(),
        scenario: String::new(),
    };
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(method) = req["method"].as_str() {
            fixture.request(&req, method);
        } else {
            fixture.reply(&req);
        }
    }
}
