use oxide_ide::{
    agents::{
        CodexMode,
        backend::{Attachment, Command, Launch},
        events::{Decision, Event, MessagePhase, Role, Update},
        manager::AgentManager,
        session::Conversation,
    },
    config::AgentSpec,
    workspace::Workspace,
};
use std::{path::PathBuf, sync::Arc, time::Duration};

async fn event(manager: &mut AgentManager) -> Event {
    let (key, event) = tokio::time::timeout(Duration::from_secs(4), manager.rx.recv())
        .await
        .expect("Codex event timed out")
        .expect("Codex channel closed");
    assert_eq!(key, 1);
    event
}

fn launch(workspace: &Workspace, restore: Option<String>, account: &str) -> Launch {
    Launch {
        spec: AgentSpec {
            id: "codex".into(),
            name: "Codex fixture".into(),
            executable: PathBuf::from(env!("CARGO_BIN_EXE_oxide-mock-agent")),
            args: vec!["--native-codex".into()],
            env: [("OXIDE_FIXTURE_CODEX_ACCOUNT".into(), account.into())].into(),
            env_from: Default::default(),
            cwd: None,
            documentation: None,
        },
        workspace: workspace.clone(),
        restore,
        idle: None,
        terminal_auth: false,
    }
}

#[tokio::test]
async fn codex_draft_options_are_available_before_opening_and_used_on_the_first_turn() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(dir.path()).unwrap();
    let fixture = |mode: &str| {
        let mut input = launch(&workspace, None, "");
        input
            .spec
            .env
            .insert("OXIDE_FIXTURE_CODEX_DRAFT".into(), mode.into());
        input
    };
    let manager = || AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
    let mut preview = manager();
    preview
        .start_codex_account(1, fixture("preview"), CodexMode::CheckAccount, None)
        .unwrap();
    assert!(matches!(event(&mut preview).await, Event::Process(_)));
    assert!(matches!(event(&mut preview).await, Event::Connected { .. }));
    let Event::CodexAccount(Some(mut draft)) = event(&mut preview).await else {
        panic!("Expected options for the empty composer");
    };
    assert!(matches!(
        event(&mut preview).await,
        Event::Disconnected(None)
    ));
    assert!(
        draft
            .choices
            .iter()
            .any(|setting| setting.id == "model" && setting.current == "fixture-configured")
    );
    assert!(
        draft
            .choices
            .iter()
            .any(|setting| setting.id == "thought_level" && setting.current == "high")
    );
    draft.set("model", "fixture-alternate".into()).unwrap();
    assert!(
        draft
            .choices
            .iter()
            .any(|setting| setting.id == "thought_level" && setting.current == "low")
    );
    draft.set("thought_level", "medium".into()).unwrap();
    draft.set("fast", true.into()).unwrap();
    draft.set("mode", "read-only".into()).unwrap();

    let mut conversation = manager();
    let values = draft.initial_values();
    conversation
        .start_codex_conversation(1, fixture("conversation"), values.clone(), None)
        .unwrap();
    assert!(matches!(event(&mut conversation).await, Event::Process(_)));
    assert!(matches!(
        event(&mut conversation).await,
        Event::Connected { .. }
    ));
    let Event::Ready { settings, .. } = event(&mut conversation).await else {
        panic!("Expected conversation ready with selected options");
    };
    for (id, value) in &values {
        assert!(
            settings
                .iter()
                .any(|setting| &setting.id == id && &setting.current == value)
        );
    }
    conversation
        .send(
            1,
            Command::Prompt {
                text: "Check the first turn settings".into(),
                attachments: vec![Attachment::Image {
                    label: "Clipboard.png".into(),
                    mime: "image/png".into(),
                    data: {
                        let mut png = std::io::Cursor::new(Vec::new());
                        image::RgbaImage::from_pixel(2, 1, image::Rgba([255, 0, 0, 255]))
                            .write_to(&mut png, image::ImageFormat::Png)
                            .unwrap();
                        png.into_inner()
                    },
                }],
            },
        )
        .unwrap();
    assert!(matches!(
        event(&mut conversation).await,
        Event::PromptStarted(_)
    ));
    assert!(
        matches!(event(&mut conversation).await, Event::PromptFinished(status) if status == "completed")
    );

    let mut stale = manager();
    stale
        .start_codex_conversation(1, fixture("removed"), values, None)
        .unwrap();
    assert!(matches!(event(&mut stale).await, Event::Process(_)));
    assert!(matches!(event(&mut stale).await, Event::Connected { .. }));
    assert!(
        matches!(event(&mut stale).await, Event::Disconnected(Some(error)) if error.contains("selected settings"))
    );
}

#[tokio::test]
async fn automatic_codex_titles_use_an_isolated_background_turn_and_preserve_manual_names() {
    const PROMPT: &str = "Why does the workspace history show stale results?";
    const GENERATED: &str = "Investigate stale workspace history";
    for scenario in [
        "success",
        "manual",
        "named",
        "invalid",
        "unsupported",
        "wrong-language",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(dir.path()).unwrap();
        let mut spec = launch(&workspace, None, "");
        spec.spec
            .env
            .insert("OXIDE_FIXTURE_CODEX_TITLE".into(), scenario.into());
        let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
        manager.start_backend(1, spec, true, None).unwrap();
        assert!(matches!(event(&mut manager).await, Event::Process(_)));
        assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
        assert!(matches!(
            event(&mut manager).await,
            Event::Error {
                auth_required: true,
                ..
            }
        ));
        manager
            .send(1, Command::Authenticate("chatgpt".into()))
            .unwrap();
        assert!(matches!(event(&mut manager).await, Event::OpenLogin(_)));
        let mut conversation = Conversation::new(1, "codex".into(), None);
        let ready = event(&mut manager).await;
        assert!(matches!(ready, Event::Ready { .. }));
        conversation.apply(ready);
        manager
            .send(
                1,
                Command::Prompt {
                    text: PROMPT.into(),
                    attachments: vec![Attachment::Text {
                        label: "Fixture attachment".into(),
                        path: None,
                        text: "Only the visible turn should receive this".into(),
                    }],
                },
            )
            .unwrap();
        let started = event(&mut manager).await;
        assert!(matches!(started, Event::PromptStarted(_)));
        conversation.apply(started);
        let reply = event(&mut manager).await;
        assert!(
            matches!(&reply, Event::Update(Update::MessageComplete(message)) if message.text == "Fixture reply")
        );
        conversation.apply(reply);
        let finished = event(&mut manager).await;
        assert!(matches!(&finished, Event::PromptFinished(reason) if reason == "completed"));
        conversation.apply(finished);
        assert_eq!(conversation.title, PROMPT);
        assert!(!conversation.busy);

        if scenario == "success" {
            manager
                .send(
                    1,
                    Command::Prompt {
                        text: "Check the cache too".into(),
                        attachments: vec![],
                    },
                )
                .unwrap();
            let started = event(&mut manager).await;
            assert!(matches!(started, Event::PromptStarted(_)));
            conversation.apply(started);
            let reply = event(&mut manager).await;
            assert!(
                matches!(&reply, Event::Update(Update::MessageComplete(message)) if message.text == "Fixture reply")
            );
            conversation.apply(reply);
            let finished = event(&mut manager).await;
            assert!(matches!(&finished, Event::PromptFinished(reason) if reason == "completed"));
            conversation.apply(finished);
            let title = event(&mut manager).await;
            assert!(matches!(&title, Event::Update(Update::Title(title)) if title == GENERATED));
            conversation.apply(title);
            assert_eq!(conversation.title, GENERATED);
            assert_eq!(conversation.transcript.messages.len(), 4);
        } else if scenario == "manual" {
            manager.send(1, Command::History(None)).unwrap();
            assert!(matches!(event(&mut manager).await, Event::History { .. }));
            manager
                .send(
                    1,
                    Command::Prompt {
                        text: "/rename Fixture title".into(),
                        attachments: vec![],
                    },
                )
                .unwrap();
            let title = event(&mut manager).await;
            assert!(
                matches!(&title, Event::Update(Update::Title(title)) if title == "Fixture title")
            );
            conversation.apply(title);
            assert!(matches!(
                event(&mut manager).await,
                Event::CodexCommandFinished { .. }
            ));
        } else if scenario == "named" {
            let title = event(&mut manager).await;
            assert!(
                matches!(&title, Event::Update(Update::Title(title)) if title == "Renamed in another editor")
            );
            conversation.apply(title);
        }

        manager.send(1, Command::History(None)).unwrap();
        let Event::History { items, named, .. } = event(&mut manager).await else {
            panic!("Expected history after {scenario}");
        };
        assert_eq!(items.len(), 1);
        let expected = match scenario {
            "success" => GENERATED,
            "manual" => "Fixture title",
            "named" => "Renamed in another editor",
            _ => PROMPT,
        };
        assert_eq!(items[0].title, expected);
        assert_eq!(conversation.title, expected);
        assert_eq!(
            named.contains(&items[0].id),
            matches!(scenario, "success" | "manual" | "named")
        );
    }
}

#[tokio::test]
async fn native_slash_commands_use_the_codex_protocol() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(dir.path()).unwrap();
    let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
    manager
        .start_backend(1, launch(&workspace, None, ""), true, None)
        .unwrap();
    assert!(matches!(event(&mut manager).await, Event::Process(_)));
    assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
    assert!(matches!(
        event(&mut manager).await,
        Event::Error {
            auth_required: true,
            ..
        }
    ));
    manager
        .send(1, Command::Authenticate("chatgpt".into()))
        .unwrap();
    assert!(matches!(event(&mut manager).await, Event::OpenLogin(_)));
    assert!(matches!(event(&mut manager).await, Event::Ready { .. }));

    let send = |manager: &mut AgentManager, text: &str| {
        manager
            .send(
                1,
                Command::Prompt {
                    text: text.into(),
                    attachments: vec![],
                },
            )
            .unwrap();
    };
    send(&mut manager, "/status");
    let Event::CodexCommandFinished {
        title: Some("Codex session"),
        text,
    } = event(&mut manager).await
    else {
        panic!("Expected the status dialog");
    };
    assert!(text.contains("Context · Usage unavailable"), "{text}");
    assert!(
        text.contains("5-hour limit · 87% left · Resets in"),
        "{text}"
    );
    assert!(
        text.contains("Weekly limit · 10% left · Resets in"),
        "{text}"
    );
    send(&mut manager, "/plan");
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Settings(settings))
        if settings.iter().any(|setting| setting.id == "plan" && setting.current == true))
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    manager
        .send(
            1,
            Command::Setting {
                id: "fast".into(),
                value: serde_json::json!(true),
            },
        )
        .unwrap();
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Settings(settings))
        if settings.iter().any(|setting| setting.id == "fast" && setting.current == true))
    );
    for text in ["Planning fixture", "/compact", "/review main"] {
        send(&mut manager, text);
        assert!(
            matches!(event(&mut manager).await, Event::PromptStarted(prompt) if prompt == text)
        );
        if text == "/review main" {
            assert!(
                matches!(event(&mut manager).await, Event::Update(Update::MessageComplete(message))
                if message.text == "Fixture review" && message.phase == MessagePhase::FinalAnswer)
            );
        }
        assert!(matches!(
            event(&mut manager).await,
            Event::PromptFinished(_)
        ));
    }
    send(&mut manager, "/status");
    let Event::CodexCommandFinished {
        title: Some("Codex session"),
        text,
    } = event(&mut manager).await
    else {
        panic!("Expected status despite the failed quota request");
    };
    assert!(
        text.contains("Context · 41% left (279332 / 475000 tokens)"),
        "{text}"
    );
    assert!(
        text.contains("Usage limits · Could not refresh from Codex"),
        "{text}"
    );
    send(&mut manager, "/plan off");
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Settings(settings))
        if settings.iter().all(|setting| setting.id != "plan"))
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    send(&mut manager, "/fast");
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Settings(settings))
        if settings.iter().any(|setting| setting.id == "fast" && setting.current == false))
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    for prompt in ["Standard speed fixture", "/init"] {
        send(&mut manager, prompt);
        assert!(matches!(event(&mut manager).await, Event::PromptStarted(text) if text == prompt));
        assert!(matches!(
            event(&mut manager).await,
            Event::PromptFinished(_)
        ));
    }
    send(&mut manager, "/fork");
    assert!(
        matches!(event(&mut manager).await, Event::AgentFork(entry) if entry.id == "fork-fixture")
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    send(&mut manager, "/rename Fixture title");
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Title(title)) if title == "Fixture title")
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));

    let live = |manager: &mut AgentManager, text: &str| {
        manager.send(1, Command::CodexCommand(text.into())).unwrap();
    };
    live(&mut manager, "/goal set Fixture goal");
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    assert!(matches!(event(&mut manager).await, Event::AgentTurnStarted));
    live(&mut manager, "/goal");
    assert!(
        matches!(event(&mut manager).await, Event::CodexGoal { objective, status: Some(status) }
        if objective == "Fixture goal" && status == "active")
    );
    live(&mut manager, "/mcp");
    assert!(
        matches!(event(&mut manager).await, Event::CodexCommandFinished { text, .. }
        if text.contains("read_fixture") && text.contains("Signed in"))
    );
    live(&mut manager, "/goal pause");
    assert!(matches!(
        event(&mut manager).await,
        Event::CodexCommandFinished { .. }
    ));
    assert!(matches!(
        event(&mut manager).await,
        Event::PromptFinished(_)
    ));

    manager
        .send(
            1,
            Command::CodexFeedback {
                text: "Fixture feedback".into(),
                classification: "bug",
                include_logs: false,
            },
        )
        .unwrap();
    assert!(matches!(event(&mut manager).await, Event::Notice(_)));
}

#[tokio::test]
async fn account_setup_requires_login_and_usable_models_before_a_conversation() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(home.path()).unwrap();
    for (account, sign_in) in [
        ("no-auth-required", false),
        ("no-auth-required", true),
        ("delayed-account", true),
        ("login-failure", true),
        ("signed-in", false),
        ("empty-models", false),
    ] {
        let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
        let mode = if sign_in {
            CodexMode::SignIn
        } else {
            CodexMode::CheckAccount
        };
        manager
            .start_codex_account(1, launch(&workspace, None, account), mode, None)
            .unwrap();
        assert!(matches!(event(&mut manager).await, Event::Process(_)));
        assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
        if sign_in {
            assert!(matches!(event(&mut manager).await, Event::OpenLogin(_)));
            if account != "login-failure" {
                assert!(matches!(
                    event(&mut manager).await,
                    Event::CodexFinishingSignIn
                ));
            }
        }
        match account {
            "empty-models" => assert!(
                matches!(event(&mut manager).await, Event::Error { message, .. } if message.contains("usable models"))
            ),
            "login-failure" => assert!(
                matches!(event(&mut manager).await, Event::Error { message, .. } if message.contains("did not complete"))
            ),
            _ => {
                assert!(
                    matches!(event(&mut manager).await, Event::CodexAccount(settings) if settings.is_some() == (sign_in || account == "signed-in"))
                );
            }
        }
        assert!(matches!(event(&mut manager).await, Event::Disconnected(_)));
    }
}

#[tokio::test]
async fn native_codex_signs_out_and_can_sign_in_again() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(dir.path()).unwrap();
    let home = dir.path().join("codex-home");
    for (mode, ready) in [
        (CodexMode::SignIn, true),
        (CodexMode::SignOut, false),
        (CodexMode::CheckAccount, false),
        (CodexMode::SignIn, true),
    ] {
        let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
        let mut launch = launch(&workspace, None, "stored-login");
        launch
            .spec
            .env
            .insert("CODEX_HOME".into(), home.display().to_string());
        manager.start_codex_account(1, launch, mode, None).unwrap();
        let first = event(&mut manager).await;
        assert!(matches!(first, Event::Process(_)), "{first:?}");
        assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
        if mode == CodexMode::SignIn {
            assert!(matches!(event(&mut manager).await, Event::OpenLogin(_)));
            assert!(matches!(
                event(&mut manager).await,
                Event::CodexFinishingSignIn
            ));
        }
        assert!(
            matches!(event(&mut manager).await, Event::CodexAccount(settings) if settings.is_some() == ready)
        );
        assert!(matches!(event(&mut manager).await, Event::Disconnected(_)));
        assert_eq!(home.join("fixture-account").exists(), ready);
    }
}

#[tokio::test]
async fn login_native_codex_and_stream_a_turn() {
    let home = tempfile::tempdir().unwrap();
    let workspace = Workspace::open(home.path()).unwrap();
    let mut manager = AgentManager::new(tokio::runtime::Handle::current(), Arc::new(|| {}));
    let start = |manager: &mut AgentManager, restore| {
        manager
            .start_backend(1, launch(&workspace, restore, ""), true, None)
            .unwrap();
    };
    start(&mut manager, None);
    assert!(matches!(event(&mut manager).await, Event::Process(_)));
    assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
    assert!(matches!(
        event(&mut manager).await,
        Event::Error {
            auth_required: true,
            ..
        }
    ));
    manager
        .send(1, Command::Authenticate("chatgpt".into()))
        .unwrap();
    assert!(
        matches!(event(&mut manager).await, Event::OpenLogin(url) if url == "https://auth.openai.com/fixture")
    );
    assert!(
        matches!(event(&mut manager).await, Event::Ready { id, settings, .. }
        if id == "fixture-thread" && settings.iter().any(|setting| setting.id == "model" && setting.current == "fixture-model"))
    );
    manager
        .send(
            1,
            Command::Prompt {
                text: "Hello".into(),
                attachments: vec![],
            },
        )
        .unwrap();
    let started = event(&mut manager).await;
    assert!(matches!(started, Event::PromptStarted(_)));
    let mut conversation = Conversation::new(1, "codex".into(), None);
    conversation.apply(started);
    let Event::Question(question) = event(&mut manager).await else {
        panic!("Expected approval")
    };
    question
        .answer
        .send(Decision::Selected("decline".into()))
        .unwrap();
    loop {
        let next = event(&mut manager).await;
        let search_completed = matches!(&next, Event::Update(Update::Tool { fields, .. })
            if fields["title"] == "Web search" && fields["status"] == "completed");
        conversation.apply(next);
        if search_completed {
            break;
        }
    }
    let transcript = &conversation.transcript;
    assert_eq!(
        conversation.title,
        "A Codex conversation title longer than the old cutoff"
    );
    assert_eq!(transcript.messages.len(), 4);
    assert!(transcript.messages[0].sent_at.is_some());
    assert!(transcript.messages[1].is_activity());
    assert_eq!(transcript.messages[2].role, Role::Thought);
    assert_eq!(
        transcript.messages[2].text,
        "Checking sources\n\nSources verified"
    );
    assert_eq!(transcript.messages[3].phase, MessagePhase::FinalAnswer);
    assert_eq!(transcript.messages[3].text, "Native response");
    assert_eq!(transcript.tools.len(), 1);
    assert_eq!(transcript.tools[0].turn, transcript.messages[3].turn);
    let changed_turn = transcript.turn;
    let files = &transcript.changes[&changed_turn].files;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].path, PathBuf::from("note.txt"));
    assert_eq!((files[0].added, files[0].removed), (1, 1));
    manager.send(1, Command::Stop).unwrap();
    assert!(
        matches!(event(&mut manager).await, Event::PromptFinished(reason) if reason == "interrupted")
    );
    for (mode, text) in [
        ("full-access", "Full access fixture"),
        ("read-only", "Read only fixture"),
    ] {
        manager
            .send(
                1,
                Command::Setting {
                    id: "mode".into(),
                    value: mode.into(),
                },
            )
            .unwrap();
        assert!(
            matches!(event(&mut manager).await, Event::Update(Update::Settings(settings))
            if settings.iter().any(|setting| setting.id == "mode" && setting.current == mode))
        );
        manager
            .send(
                1,
                Command::Prompt {
                    text: text.into(),
                    attachments: vec![],
                },
            )
            .unwrap();
        let started = event(&mut manager).await;
        assert!(matches!(started, Event::PromptStarted(_)));
        conversation.apply(started);
        assert!(
            !conversation
                .transcript
                .changes
                .contains_key(&conversation.transcript.turn)
        );
        assert_eq!(
            conversation.transcript.changes[&changed_turn].files.len(),
            1
        );
        assert_ne!(
            conversation.transcript.turn,
            conversation.transcript.tools[0].turn
        );
        assert!(
            matches!(event(&mut manager).await, Event::PromptFinished(reason) if reason == "completed")
        );
    }
    manager.close(1);
    assert!(matches!(event(&mut manager).await, Event::Disconnected(_)));
    start(&mut manager, Some("fixture-thread".into()));
    assert!(matches!(event(&mut manager).await, Event::Process(_)));
    assert!(matches!(event(&mut manager).await, Event::Connected { .. }));
    assert!(matches!(
        event(&mut manager).await,
        Event::Error {
            auth_required: true,
            ..
        }
    ));
    manager
        .send(1, Command::Authenticate("chatgpt".into()))
        .unwrap();
    assert!(matches!(event(&mut manager).await, Event::OpenLogin(_)));
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Title(title))
        if title == "A Codex conversation name restored with its original wording")
    );
    assert!(matches!(event(&mut manager).await, Event::ReplayStarted));
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message))
            if message.text == "Saved Codex prompt" && message.sent_at == Some(1_765_123_200))
    );
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message))
            if message.role == Role::Thought && message.text == "Saved summary")
    );
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message))
            if message.text == "Saved Codex response" && message.phase == MessagePhase::FinalAnswer)
    );
    assert!(matches!(
        event(&mut manager).await,
        Event::Ready {
            replace_history: true,
            ..
        }
    ));
    manager.close(1);
}
