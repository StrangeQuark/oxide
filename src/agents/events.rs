use super::changes::FileChange;
use super::codex::CodexDraftSettings;
use crate::workspace::Edit;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::PathBuf,
    sync::Arc,
};
use tokio::sync::oneshot;

#[derive(Clone, Copy, Debug, Deserialize, Hash, PartialEq, Serialize)]
pub enum Role {
    User,
    Agent,
    Thought,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Hash, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MessagePhase {
    #[default]
    Unknown,
    Commentary,
    PartialAnswer,
    FinalAnswer,
}

impl MessagePhase {
    fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StoredImage {
    pub id: String,
    pub label: String,
    #[serde(skip)]
    pub data: Arc<[u8]>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Message {
    pub role: Role,
    pub text: String,
    #[serde(skip)]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "MessagePhase::is_unknown")]
    pub phase: MessagePhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<u64>,
    #[serde(default)]
    pub turn: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<StoredImage>,
}

impl Message {
    pub fn new(role: Role, text: String, id: Option<String>) -> Self {
        Self {
            role,
            text,
            id,
            phase: MessagePhase::Unknown,
            sent_at: None,
            turn: 0,
            images: Vec::new(),
        }
    }

    pub fn is_activity(&self) -> bool {
        !self.text.is_empty()
            && (self.role == Role::Thought || self.phase == MessagePhase::Commentary)
    }

    pub fn is_reply(&self) -> bool {
        !self.text.is_empty() && self.role == Role::Agent && self.phase != MessagePhase::Commentary
    }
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
    #[serde(with = "crate::config::stored_path")]
    pub workspace: PathBuf,
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub resumable: bool,
    #[serde(default)]
    pub native_codex: bool,
    #[serde(default)]
    pub local_title: bool,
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
    pub logout: bool,
    pub fork: bool,
}

#[derive(Debug)]
pub struct SessionUsage {
    pub used: u64,
    pub size: u64,
    pub cost: Option<(f64, String)>,
}

#[derive(Debug)]
pub enum Update {
    Message(Message),
    MessageComplete(Message),
    ReplayTurn,
    Tool { id: String, fields: Value },
    TurnDiff(Vec<FileChange>),
    FileChanges(Vec<FileChange>),
    Plan(Value),
    Title(String),
    Commands(Vec<(String, String)>),
    Settings(Vec<Setting>),
    Usage(SessionUsage),
    Mode(String),
    SettingValue(String, Value),
    Unknown(String),
}

#[derive(Debug)]
pub enum Event {
    Process(u32),
    OpenLogin(String),
    CodexFinishingSignIn,
    CodexAccount(Option<CodexDraftSettings>),
    SignInRequired,
    AgentSignedOut,
    AgentFork(HistoryItem),
    CodexGoal {
        objective: String,
        status: Option<String>,
    },
    CodexCommandFinished {
        title: Option<&'static str>,
        text: String,
    },
    Notice(String),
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
    AgentTurnStarted,
    PromptFinished(String),
    History {
        items: Vec<HistoryItem>,
        next: Option<String>,
        named: HashSet<String>,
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
