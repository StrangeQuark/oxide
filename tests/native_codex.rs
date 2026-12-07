use oxide_ide::{
    agents::{
        CodexMode,
        backend::{Command, Launch},
        events::{Decision, Event, Update},
        manager::AgentManager,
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
                    matches!(event(&mut manager).await, Event::CodexAccount(ready) if ready == (sign_in || account == "signed-in"))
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
            matches!(event(&mut manager).await, Event::CodexAccount(signed_in) if signed_in == ready)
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
    assert!(matches!(event(&mut manager).await, Event::PromptStarted(_)));
    let Event::Question(question) = event(&mut manager).await else {
        panic!("Expected approval")
    };
    question
        .answer
        .send(Decision::Selected("decline".into()))
        .unwrap();
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message)) if message.text == "Native response")
    );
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
        assert!(matches!(event(&mut manager).await, Event::PromptStarted(_)));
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
    assert!(matches!(event(&mut manager).await, Event::ReplayStarted));
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message)) if message.text == "Saved Codex prompt")
    );
    assert!(
        matches!(event(&mut manager).await, Event::Update(Update::Message(message)) if message.text == "Saved Codex response")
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
