use crate::workspace::Edit;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum Role {
    User,
    Agent,
    Thought,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Self::User => "You",
            Self::Agent => "Agent",
            Self::Thought => "Reasoning",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    #[serde(skip)]
    pub id: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Choice {
    pub value: Value,
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug)]
pub struct Setting {
    pub id: String,
    pub label: String,
    pub description: String,
    pub category: String,
    pub current: Value,
    pub choices: Vec<Choice>,
}

#[derive(Clone, Debug)]
pub struct Auth {
    pub id: String,
    pub label: String,
    pub description: String,
    pub terminal: Option<AuthTerminal>,
}

#[derive(Clone, Debug)]
pub struct AuthTerminal {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug)]
pub enum Decision {
    Selected(String),
    Form(BTreeMap<String, Value>),
    Allow,
    Deny,
    Cancel,
}

#[derive(Debug)]
pub enum Interaction {
    Permission {
        title: String,
        options: Vec<Choice>,
        details: String,
    },
    Terminal {
        command: String,
        args: Vec<String>,
        cwd: PathBuf,
        env: BTreeMap<String, String>,
    },
    Form {
        message: String,
        schema: Value,
    },
}

#[derive(Debug)]
pub struct Question {
    pub request: Interaction,
    pub answer: oneshot::Sender<Decision>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HistoryItem {
    pub agent: String,
    pub workspace: PathBuf,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub resumable: bool,
    #[serde(default)]
    pub native_codex: bool,
    #[serde(default)]
    pub messages: VecDeque<Message>,
}

#[derive(Clone, Debug)]
pub struct Capabilities {
    pub load: bool,
    pub list: bool,
    pub delete: bool,
    pub image: bool,
    pub embedded: bool,
}

#[derive(Debug)]
pub enum Update {
    Message(Message),
    Tool { id: String, fields: Value },
    Plan(Value),
    Title(String),
    Commands(Vec<(String, String)>),
    Settings(Vec<Setting>),
    Mode(String),
    SettingValue(String, Value),
    Unknown(String),
}

#[derive(Debug)]
pub enum Event {
    Process(u32),
    OpenLogin(String),
    CodexFinishingSignIn,
    CodexAccount(bool),
    Connected {
        version: String,
        capabilities: Capabilities,
        auth: Vec<Auth>,
    },
    Ready {
        id: String,
        replace_history: bool,
        settings: Vec<Setting>,
    },
    ReplayStarted,
    Update(Update),
    PromptStarted(String),
    PromptFinished(String),
    History {
        items: Vec<HistoryItem>,
        next: Option<String>,
    },
    Deleted(String),
    Question(Question),
    Wrote(Edit),
    TerminalLog {
        id: String,
        output: String,
        exit: Option<String>,
    },
    Error {
        message: String,
        auth_required: bool,
    },
    Disconnected(Option<String>),
}
