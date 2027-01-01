use oxide_ide::{
    agents::{
        backend::{Attachment, Command, Launch},
        events::{Decision, Event, HistoryItem, Interaction, Role, Update},
        manager::AgentManager,
        session::Conversation,
    },
    config::AgentSpec,
    workspace::Workspace,
};
use serde_json::json;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tempfile::TempDir;

struct Harness {
    manager: AgentManager,
    dir: TempDir,
    workspace: Workspace,
}

impl Harness {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        std::fs::write(dir.path().join("sample.txt"), "first\nsecond\nthird\n").unwrap();
        Self {
            manager: AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {})),
            dir,
            workspace,
        }
    }

    fn start(&mut self, key: u64, args: &[&str], restore: Option<&str>) {
        self.manager
            .start(
                key,
                Launch {
                    spec: AgentSpec {
                        id: "mock".into(),
                        name: "Fixture".into(),
                        executable: PathBuf::from(env!("CARGO_BIN_EXE_oxide-mock-agent")),
                        args: args.iter().map(|arg| (*arg).into()).collect(),
                        env: Default::default(),
                        env_from: Default::default(),
                        cwd: None,
                        documentation: None,
                    },
                    workspace: self.workspace.clone(),
                    restore: restore.map(str::to_owned),
                    idle: None,
                    terminal_auth: true,
                },
            )
            .unwrap();
    }

    fn send(&self, key: u64, command: Command) {
        self.manager.send(key, command).unwrap();
    }

    fn prompt(&self, key: u64, text: &str) {
        self.send(
            key,
            Command::Prompt {
                text: text.into(),
                attachments: Vec::new(),
            },
        );
    }

    async fn event(&mut self) -> (u64, Event) {
        tokio::time::timeout(Duration::from_secs(8), self.manager.rx.recv())
            .await
            .expect("timed out waiting for ACP event")
            .expect("ACP event channel closed")
    }

    async fn wait(&mut self, key: u64, accept: impl Fn(&Event) -> bool) -> Event {
        loop {
            let (id, event) = self.event().await;
            if id == key && accept(&event) {
                return event;
            }
            if let Event::Error { ref message, .. } = event {
                panic!("unexpected ACP error: {message}");
            }
            if let Event::Disconnected(reason) = event {
                panic!("unexpected disconnect: {reason:?}");
            }
        }
    }

    async fn text(&mut self, key: u64) -> String {
        let mut text = String::new();
        loop {
            match self.event().await {
                (id, Event::Update(Update::Message(chunk)))
                    if id == key && chunk.role == Role::Agent =>
                {
                    text.push_str(&chunk.text)
                }
                (id, Event::PromptFinished(_)) if id == key => return text,
                (_, Event::Disconnected(reason)) => panic!("unexpected disconnect: {reason:?}"),
                (_, Event::Error { message, .. }) => panic!("unexpected error: {message}"),
                _ => {}
            }
        }
    }
}

#[tokio::test]
async fn negotiation_authentication_list_and_settings() {
    let mut test = Harness::new();
    test.start(1, &["--auth", "--auth-form"], None);
    let Event::Connected {
        version,
        capabilities,
        auth,
    } = test.wait(1, |e| matches!(e, Event::Connected { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(version, "oxide-fixture 1.0.0");
    assert!(
        capabilities.image
            && capabilities.embedded
            && capabilities.delete
            && capabilities.list
            && capabilities.load
    );
    assert_eq!(
        auth[1].terminal.as_ref().unwrap().args,
        ["--terminal-login"]
    );
    test.wait(1, |e| matches!(e, Event::SignInRequired)).await;
    test.send(1, Command::Authenticate("fixture-login".into()));
    let Event::Question(question) = test.wait(1, |e| matches!(e, Event::Question(_))).await else {
        unreachable!()
    };
    assert!(matches!(question.request, Interaction::Form { .. }));
    question
        .answer
        .send(Decision::Form(
            [("answer".into(), json!("ok"))].into_iter().collect(),
        ))
        .unwrap();
    let Event::Ready { settings, .. } = test.wait(1, |e| matches!(e, Event::Ready { .. })).await
    else {
        unreachable!()
    };
    assert!(
        settings
            .iter()
            .any(|setting| setting.category == "thought_level")
    );
    assert!(
        settings
            .iter()
            .any(|setting| setting.id == "fixture-bool" && setting.current == false)
    );
    test.send(
        1,
        Command::Setting {
            id: "test-model".into(),
            value: json!("fixture-b"),
        },
    );
    let Event::Update(Update::Settings(settings)) = test
        .wait(1, |e| matches!(e, Event::Update(Update::Settings(_))))
        .await
    else {
        unreachable!()
    };
    assert_eq!(settings[0].current, "fixture-b");
    test.send(
        1,
        Command::Setting {
            id: "_legacy_mode".into(),
            value: json!("edit"),
        },
    );
    assert!(
        matches!(test.wait(1, |e| matches!(e, Event::Update(Update::Mode(_)))).await,
        Event::Update(Update::Mode(mode)) if mode == "edit")
    );
    test.send(1, Command::History(None));
    let Event::History { items, next, .. } =
        test.wait(1, |e| matches!(e, Event::History { .. })).await
    else {
        unreachable!()
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].id, "fixture-history");
    assert!(next.is_none());
    test.send(1, Command::Delete("fixture-history".into()));
    test.wait(1, |e| matches!(e, Event::Deleted(_))).await;
}

#[tokio::test]
async fn account_preflight_and_negotiated_commands() {
    let mut test = Harness::new();
    test.start(1, &["--auth", "--account-api"], None);
    let (_, connected) = test.event().await;
    assert!(matches!(connected, Event::Process(_)));
    let Event::Connected { capabilities, .. } =
        test.wait(1, |e| matches!(e, Event::Connected { .. })).await
    else {
        unreachable!();
    };
    assert!(capabilities.logout);
    assert!(capabilities.fork);
    test.wait(1, |e| matches!(e, Event::SignInRequired)).await;
    test.send(1, Command::Authenticate("fixture-login".into()));
    let mut ready = false;
    let mut advertised = false;
    while !(ready && advertised) {
        match test.event().await.1 {
            Event::Ready { .. } => ready = true,
            Event::Update(Update::Commands(commands)) => {
                assert_eq!(
                    commands,
                    [("fixture".into(), "Run the mock command · a value".into())]
                );
                advertised = true;
            }
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
    test.prompt(1, "/fixture arguments with spaces");
    let Event::Update(Update::Usage(usage)) = test
        .wait(1, |e| matches!(e, Event::Update(Update::Usage(_))))
        .await
    else {
        unreachable!();
    };
    assert_eq!((usage.used, usage.size), (29, 2000));
    assert_eq!(
        test.text(1).await,
        "Mock command received arguments with spaces"
    );
    test.send(1, Command::Fork);
    let Event::AgentFork(entry) = test.wait(1, |e| matches!(e, Event::AgentFork(_))).await else {
        unreachable!();
    };
    assert_eq!(entry.id, "fixture-branch");
    assert!(entry.resumable);
    test.send(1, Command::SignOut);
    test.wait(1, |e| matches!(e, Event::AgentSignedOut)).await;
}

#[tokio::test]
async fn callback_permissions_forms_fs_and_terminal_lifecycle() {
    let mut test = Harness::new();
    test.start(1, &[], None);
    test.wait(1, |e| matches!(e, Event::Ready { .. })).await;
    test.prompt(1, "suite");
    let mut wrote = false;
    let mut completed = false;
    let mut transcript = String::new();
    let mut log = None;
    loop {
        match test.event().await.1 {
            Event::Question(question) => {
                let decision = match question.request {
                    Interaction::Permission { options, .. } => {
                        assert_eq!(options[0].value, "allow");
                        Decision::Selected("allow".into())
                    }
                    Interaction::Form { schema, .. } => {
                        assert_eq!(schema["properties"]["answer"]["type"], "string");
                        Decision::Form([("answer".into(), json!("ok"))].into_iter().collect())
                    }
                    Interaction::Terminal {
                        command, args, cwd, ..
                    } => {
                        assert_eq!(command, "/bin/sh");
                        assert_eq!(args[0], "-c");
                        assert_eq!(cwd, test.workspace.root);
                        Decision::Allow
                    }
                };
                question.answer.send(decision).unwrap();
            }
            Event::Wrote(edit) => {
                assert_eq!(edit.before.as_deref(), Some("first\nsecond\nthird\n"));
                assert_eq!(edit.after, "updated by fixture\n");
                wrote = true;
            }
            Event::Update(Update::Message(chunk)) if chunk.role == Role::Agent => {
                transcript.push_str(&chunk.text)
            }
            Event::Update(Update::Tool { fields, .. }) if fields["status"] == "completed" => {
                completed = true
            }
            Event::TerminalLog { output, exit, .. } => log = Some((output, exit)),
            Event::PromptFinished(_) => break,
            Event::Disconnected(reason) => panic!("unexpected disconnect: {reason:?}"),
            Event::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
    }
    assert!(wrote && completed, "{transcript}");
    assert!(transcript.contains("read=\"second\\n\""), "{transcript}");
    assert!(transcript.contains("exit=7"), "{transcript}");
    assert!(transcript.contains("truncated=true"), "{transcript}");
    assert_eq!(log, Some(("efghijklmnop".into(), Some("Exit 7".into()))));
    assert_eq!(
        std::fs::read_to_string(test.dir.path().join("sample.txt")).unwrap(),
        "updated by fixture\n"
    );
    test.prompt(1, "deny");
    let Event::Question(question) = test.wait(1, |e| matches!(e, Event::Question(_))).await else {
        unreachable!()
    };
    question
        .answer
        .send(Decision::Selected("reject".into()))
        .unwrap();
    assert!(test.text(1).await.contains("permission-denied"));
}

#[tokio::test]
async fn session_ownership_workspace_boundaries_and_dirty_buffers() {
    let mut test = Harness::new();
    test.start(1, &[], None);
    test.wait(1, |e| matches!(e, Event::Ready { .. })).await;
    for prompt in ["invalid-path", "invalid-session", "dirty"] {
        if prompt == "dirty" {
            test.workspace
                .dirty
                .lock()
                .unwrap()
                .insert(test.workspace.root.join("sample.txt"));
        }
        test.prompt(1, prompt);
        assert!(test.text(1).await.contains("operation-blocked"), "{prompt}");
    }
    assert_eq!(
        std::fs::read_to_string(test.dir.path().join("sample.txt")).unwrap(),
        "first\nsecond\nthird\n"
    );
}

#[tokio::test]
async fn restoration_replaces_cache_and_live_user_echo_is_deduplicated() {
    let mut test = Harness::new();
    let mut thread = Conversation::new(
        1,
        "mock".into(),
        Some(&HistoryItem {
            agent: "mock".into(),
            workspace: test.workspace.root.clone(),
            id: "fixture-id".into(),
            title: "Earlier".into(),
            resumable: true,
            native_codex: false,
            local_title: false,
            messages: [oxide_ide::agents::events::Message {
                sent_at: Some(1_765_123_200),
                ..oxide_ide::agents::events::Message::new(Role::User, "Replay prompt".into(), None)
            }]
            .into_iter()
            .collect(),
        }),
    );
    test.start(1, &[], Some("fixture-id"));
    loop {
        let (_, event) = test.event().await;
        let ready = matches!(event, Event::Ready { .. });
        thread.apply(event);
        if ready {
            break;
        }
    }
    assert_eq!(
        thread
            .transcript
            .messages
            .iter()
            .filter(|item| item.role == Role::User)
            .count(),
        1
    );
    assert_eq!(thread.transcript.messages[0].sent_at, Some(1_765_123_200));
    assert_eq!(thread.transcript.tools.len(), 1);
    test.prompt(1, "malformed");
    loop {
        let (_, event) = test.event().await;
        let done = matches!(event, Event::PromptFinished(_));
        thread.apply(event);
        if done {
            break;
        }
    }
    assert_eq!(
        thread
            .transcript
            .messages
            .iter()
            .filter(|item| item.role == Role::User)
            .count(),
        2
    );
    assert_eq!(
        thread.unknown.back().map(String::as_str),
        Some("fixture_future_update")
    );
    assert!(
        thread
            .transcript
            .messages
            .back()
            .unwrap()
            .text
            .contains("hello world")
    );
}

#[tokio::test]
async fn two_sessions_cancel_and_attachment_negotiation() {
    let mut test = Harness::new();
    test.start(1, &[], None);
    let first = test.wait(1, |e| matches!(e, Event::Ready { .. })).await;
    test.start(2, &[], None);
    let second = test.wait(2, |e| matches!(e, Event::Ready { .. })).await;
    assert!(
        matches!((first,second), (Event::Ready { id: a, .. }, Event::Ready { id: b, .. }) if a != b)
    );
    test.prompt(1, "cancel");
    let Event::Question(question) = test.wait(1, |e| matches!(e, Event::Question(_))).await else {
        unreachable!()
    };
    test.send(1, Command::Stop);
    let done = test
        .wait(1, |e| matches!(e, Event::PromptFinished(_)))
        .await;
    assert!(matches!(done, Event::PromptFinished(reason) if reason == "cancelled"));
    assert!(question.answer.is_closed());
    test.send(
        2,
        Command::Prompt {
            text: "attachments".into(),
            attachments: vec![
                Attachment::Text {
                    label: "sample".into(),
                    path: Some(test.workspace.root.join("sample.txt")),
                    text: "selected text".into(),
                },
                Attachment::Image {
                    label: "image".into(),
                    mime: "image/png".into(),
                    data: vec![1, 2, 3],
                },
            ],
        },
    );
    assert!(
        test.text(2)
            .await
            .contains("types=text,resource,text,image")
    );
}

#[tokio::test]
async fn stream_survives_backpressure_and_finishes_in_order() {
    let mut test = Harness::new();
    test.start(1, &[], None);
    test.wait(1, |e| matches!(e, Event::Ready { .. })).await;
    test.prompt(1, "flood");
    tokio::time::sleep(Duration::from_millis(150)).await;
    let text = test.text(1).await;
    assert_eq!(
        text.lines()
            .filter(|line| line.starts_with("chunk "))
            .count(),
        2400
    );
    assert!(text.ends_with("stream-end"));
}

#[tokio::test]
async fn crash_and_unexpected_eof_clean_up_the_agent_group() {
    for scenario in ["crash", "eof"] {
        let mut test = Harness::new();
        test.start(1, &[], None);
        let Event::Process(pid) = test.wait(1, |e| matches!(e, Event::Process(_))).await else {
            unreachable!()
        };
        test.wait(1, |e| matches!(e, Event::Ready { .. })).await;
        test.prompt(1, scenario);
        loop {
            if matches!(test.event().await.1, Event::Disconnected(_)) {
                break;
            }
        }
        #[cfg(target_os = "linux")]
        {
            assert!(!std::path::Path::new(&format!("/proc/{pid}")).exists());
            if scenario == "eof" {
                let child = std::fs::read_to_string(test.dir.path().join("fixture-child")).unwrap();
                let child: u32 = child
                    .trim()
                    .parse()
                    .expect("fixture must record a child PID");
                let path = format!("/proc/{child}/stat");
                // SIGKILL may still be pending in the descendant after the agent is reaped.
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let stat = match std::fs::read_to_string(&path) {
                        Ok(stat) => stat,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                        Err(error) => panic!("could not read {path}: {error}"),
                    };
                    let state = stat
                        .rsplit_once(')')
                        .and_then(|(_, fields)| fields.split_whitespace().next());
                    if matches!(state, Some("Z" | "X")) {
                        break;
                    }
                    assert!(tokio::time::Instant::now() < deadline, "{stat}");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    }
}
