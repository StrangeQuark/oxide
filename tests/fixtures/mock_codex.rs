use serde_json::{Value, json};

pub fn run() {
    use std::io::BufRead as _;
    let mut thread = String::new();
    let mode = std::env::var("OXIDE_FIXTURE_CODEX_ACCOUNT").unwrap_or_default();
    let store = (mode == "stored-login").then(|| {
        std::path::PathBuf::from(std::env::var_os("CODEX_HOME").unwrap()).join("fixture-account")
    });
    let mut signed_in = matches!(mode.as_str(), "signed-in" | "empty-models")
        || store.as_ref().is_some_and(|path| path.is_file());
    let mut stale_account_reads = 0u8;
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let value: Value = serde_json::from_str(&line).unwrap();
        let params = &value["params"];
        let id = &value["id"];
        let reply = |result| println!("{}", json!({"id":id,"result":result}));
        let notify = |method, params| println!("{}", json!({"method":method,"params":params}));
        match value["method"].as_str() {
            Some("initialize") => reply(json!({"userAgent":"oxide-native-fixture"})),
            Some("initialized") => {}
            Some("account/read") => {
                let account = if signed_in && stale_account_reads == 0 {
                    json!({"type":"chatgpt"})
                } else {
                    Value::Null
                };
                reply(json!({"account":account,"requiresOpenaiAuth":mode != "no-auth-required"}));
                if stale_account_reads > 0 {
                    stale_account_reads -= 1;
                    if stale_account_reads == 0 {
                        notify("account/updated", json!({"authMode":"chatgpt"}));
                    }
                }
            }
            Some("account/login/start") => {
                assert_eq!(params["type"], "chatgpt");
                assert_eq!(params["useHostedLoginSuccessPage"], false);
                if let Some(path) = &store {
                    std::fs::write(path, "signed in").unwrap();
                }
                reply(
                    json!({"type":"chatgpt","loginId":"fixture-login","authUrl":"https://auth.openai.com/fixture"}),
                );
                notify(
                    "account/login/completed",
                    json!({"loginId":"unrelated","success":false}),
                );
                signed_in = mode != "login-failure";
                if mode == "delayed-account" {
                    stale_account_reads = 2;
                }
                notify(
                    "account/login/completed",
                    json!({"loginId":"fixture-login","success":signed_in}),
                );
            }
            Some("account/logout") => {
                if let Some(path) = &store {
                    std::fs::remove_file(path).unwrap();
                }
                signed_in = false;
                reply(json!({}));
                notify("account/updated", json!({"authMode":null}));
            }
            Some("thread/start" | "thread/resume") => {
                assert!(mode.is_empty(), "Account setup must not create a thread");
                thread = params["threadId"]
                    .as_str()
                    .unwrap_or("fixture-thread")
                    .to_owned();
                assert_eq!(params["approvalPolicy"], "on-request");
                let name = params["threadId"]
                    .as_str()
                    .map(|_| "A Codex conversation name restored with its original wording");
                reply(
                    json!({"thread":{"id":thread,"name":name},"model":"unavailable-configured-model","reasoningEffort":"high"}),
                );
            }
            Some("model/list") if mode == "empty-models" => reply(json!({"data":[]})),
            Some("model/list") => reply(
                json!({"data":[{"model":"fixture-model","displayName":"Fixture Model",
                "supportedReasoningEfforts":[{"reasoningEffort":"low"}],"defaultReasoningEffort":"low"}]}),
            ),
            Some("turn/start") => {
                assert_eq!(params["threadId"], thread);
                assert_eq!(params["model"], "fixture-model");
                assert_eq!(params["effort"], "low");
                let prompt = params["input"][0]["text"].as_str().unwrap();
                match prompt {
                    "Full access fixture" => {
                        assert_eq!(params["sandboxPolicy"], json!({"type":"dangerFullAccess"}));
                        assert_eq!(params["approvalPolicy"], "never");
                    }
                    "Read only fixture" => {
                        assert_eq!(
                            params["sandboxPolicy"],
                            json!({"type":"readOnly","networkAccess":false})
                        );
                        assert_eq!(params["approvalPolicy"], "on-request");
                    }
                    _ => {
                        assert_eq!(params["sandboxPolicy"]["type"], "workspaceWrite");
                        assert_eq!(params["sandboxPolicy"]["networkAccess"], false);
                        assert_eq!(params["approvalPolicy"], "on-request");
                    }
                }
                reply(json!({"turn":{"id":"fixture-turn","status":"inProgress"}}));
                notify(
                    "turn/started",
                    json!({"threadId":thread,"turn":{"id":"fixture-turn"}}),
                );
                if matches!(prompt, "Full access fixture" | "Read only fixture") {
                    notify(
                        "turn/completed",
                        json!({"threadId":thread,"turn":{"id":"fixture-turn","status":"completed"}}),
                    );
                    continue;
                }
                let request = json!({"id":"fixture-approval","method":"item/commandExecution/requestApproval","params":{
                    "threadId":thread,"turnId":"fixture-turn","command":"printf fixture","availableDecisions":["accept","decline"]
                }});
                println!("{request}");
            }
            Some("thread/turns/list") => reply(
                json!({"data":[{"id":"fixture-turn","startedAt":1765123200,"items":[
                    {"id":"user-item","type":"userMessage","content":[{"type":"text","text":"Saved Codex prompt"}]},
                    {"id":"reason","type":"reasoning","summary":["Saved summary"],"content":["Private fixture text"]},
                    {"id":"agent-item","type":"agentMessage","phase":"final_answer","text":"Saved Codex response"}
                ]}]}),
            ),
            Some("turn/interrupt") => {
                assert_eq!(params["turnId"], "fixture-turn");
                reply(json!({}));
                notify(
                    "turn/completed",
                    json!({"threadId":thread,"turn":{"id":"fixture-turn","status":"interrupted"}}),
                );
            }
            None if id == "fixture-approval" => {
                assert_eq!(value["result"]["decision"], "decline");
                let item = |kind, item| {
                    notify(
                        kind,
                        json!({"threadId":thread,"turnId":"fixture-turn","item":item}),
                    )
                };
                item(
                    "item/completed",
                    json!({"id":"intro","type":"agentMessage","text":"I'll check.","phase":"commentary"}),
                );
                notify(
                    "item/reasoning/summaryTextDelta",
                    json!({"threadId":thread,"turnId":"fixture-turn","itemId":"reason","delta":"Checking sources"}),
                );
                item(
                    "item/started",
                    json!({"id":"search","type":"webSearch","query":"fixture search"}),
                );
                item(
                    "item/completed",
                    json!({"id":"reason","type":"reasoning","summary":["Checking sources","Sources verified"],"content":["Private fixture text"]}),
                );
                item(
                    "item/started",
                    json!({"id":"agent-item","type":"agentMessage","text":"","phase":"final_answer"}),
                );
                notify(
                    "item/agentMessage/delta",
                    json!({"threadId":thread,"turnId":"fixture-turn",
                    "itemId":"agent-item","delta":"Native response"}),
                );
                notify(
                    "item/completed",
                    json!({"threadId":thread,"turnId":"fixture-turn",
                    "item":{"id":"agent-item","type":"agentMessage","text":"Native response","phase":"final_answer"}}),
                );
                notify(
                    "turn/diff/updated",
                    json!({
                        "threadId":thread,"turnId":"fixture-turn",
                        "diff":"diff --git a/note.txt b/note.txt\n--- a/note.txt\n+++ b/note.txt\n@@ -1 +1 @@\n-old\n+new\n"
                    }),
                );
                notify(
                    "turn/diff/updated",
                    json!({"threadId":thread,"turnId":"other-turn","diff":""}),
                );
                notify(
                    "thread/name/updated",
                    json!({"threadId":"other-thread","threadName":"Ignore unrelated name"}),
                );
                notify(
                    "thread/name/updated",
                    json!({"threadId":thread,"threadName":"A Codex conversation title longer than the old cutoff"}),
                );
                item(
                    "item/completed",
                    json!({"id":"search","type":"webSearch","query":"fixture search"}),
                );
            }
            _ => reply(json!({})),
        }
    }
}
