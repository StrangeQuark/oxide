use super::{backend::Attachment, events::*};
use crate::workspace::{CHANGE_LIMIT, Edit};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    path::PathBuf,
};

pub const CACHE_BYTES: usize = 192 * 1024;
const MESSAGE_BYTES: usize = 48 * 1024;
const MAX_MESSAGES: usize = 180;

#[derive(Default)]
pub struct Transcript {
    pub messages: VecDeque<Message>,
    pub tools: VecDeque<(String, Value)>,
    pub plan: Value,
}

impl Transcript {
    fn push(&mut self, message: Message) {
        let limit = MESSAGE_BYTES;
        if message.text.is_empty() {
            return;
        }
        if let Some(last) = self.messages.back_mut().filter(|last| {
            last.role == message.role
                && (last.id == message.id || last.id.is_none() || message.id.is_none())
        }) {
            last.text.push_str(&message.text);
            if last.id.is_none() {
                last.id = message.id;
            }
            trim_tail(&mut last.text, limit);
        } else {
            let mut message = message;
            trim_tail(&mut message.text, limit);
            self.messages.push_back(message);
        }
        self.trim();
    }

    fn trim(&mut self) {
        let mut length: usize = self.messages.iter().map(|message| message.text.len()).sum();
        while self.messages.len() > MAX_MESSAGES || length > CACHE_BYTES {
            if let Some(old) = self.messages.pop_front() {
                length -= old.text.len();
            }
        }
    }

    fn tool(&mut self, id: String, fields: Value) {
        if let Some((_, current)) = self.tools.iter_mut().find(|(tool, _)| *tool == id) {
            if let (Some(current), Value::Object(fields)) = (current.as_object_mut(), fields) {
                current.extend(fields);
            }
        } else {
            self.tools.push_back((id, fields));
        }
        while self.tools.len() > 32
            || self
                .tools
                .iter()
                .map(|(_, tool)| tool.to_string().len())
                .sum::<usize>()
                > 384 * 1024
        {
            self.tools.pop_front();
        }
    }
}

fn trim_tail(text: &mut String, limit: usize) {
    if text.len() > limit {
        let low = text.ceil_char_boundary(text.len() - limit + 32);
        text.replace_range(..low, "[Earlier text truncated]\n");
    }
}

pub struct Conversation {
    pub key: u64,
    pub profile: String,
    pub title: String,
    pub session: Option<String>,
    pub native_codex: bool,
    pub signing_in: bool,
    pub version: String,
    pub capabilities: Option<Capabilities>,
    pub auth: Vec<Auth>,
    pub settings: Vec<Setting>,
    pub status: String,
    pub online: bool,
    pub ready: bool,
    pub busy: bool,
    pub auth_required: bool,
    pub history_cursor: Option<String>,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
    pub transcript: Transcript,
    pub history_visible: usize,
    pub unknown: VecDeque<String>,
    pub slash: Vec<(String, String)>,
    pub changes: VecDeque<Edit>,
    pub terminals: BTreeMap<String, (String, Option<String>)>,
    pub pid: Option<u32>,
    replay: Option<Transcript>,
}

impl Conversation {
    pub fn new(key: u64, profile: String, entry: Option<&HistoryItem>) -> Self {
        Self {
            key,
            profile,
            title: entry.map_or_else(|| "New conversation".into(), |entry| entry.title.clone()),
            session: entry.map(|entry| entry.id.clone()),
            native_codex: entry.is_some_and(|entry| entry.native_codex),
            signing_in: false,
            version: String::new(),
            capabilities: None,
            auth: Vec::new(),
            settings: Vec::new(),
            status: "Disconnected".into(),
            online: false,
            ready: false,
            busy: false,
            auth_required: false,
            history_cursor: None,
            prompt: String::new(),
            attachments: Vec::new(),
            transcript: Transcript {
                messages: entry
                    .map(|entry| entry.messages.clone())
                    .unwrap_or_default(),
                ..Default::default()
            },
            history_visible: 20,
            unknown: VecDeque::new(),
            slash: Vec::new(),
            changes: VecDeque::new(),
            terminals: BTreeMap::new(),
            pid: None,
            replay: None,
        }
    }

    pub fn metadata(
        &self,
        workspace: PathBuf,
        previous: Option<&HistoryItem>,
    ) -> Option<HistoryItem> {
        Some(HistoryItem {
            agent: self.profile.clone(),
            workspace,
            id: self.session.clone()?,
            title: self.title.clone(),
            resumable: self.capabilities.as_ref().map_or_else(
                || previous.is_some_and(|entry| entry.resumable),
                |caps| caps.load,
            ),
            native_codex: self.native_codex,
            messages: self
                .transcript
                .messages
                .iter()
                .filter(|message| message.role != Role::Thought)
                .cloned()
                .collect(),
        })
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Process(pid) => self.pid = Some(pid),
            Event::OpenLogin(_) | Event::CodexFinishingSignIn | Event::CodexAccount(_) => {}
            Event::Connected {
                version,
                capabilities,
                auth,
            } => {
                self.version = version;
                self.capabilities = Some(capabilities);
                self.auth = auth;
                self.online = true;
                self.status = "Opening session…".into();
            }
            Event::Ready {
                id,
                replace_history,
                settings,
            } => {
                self.session = Some(id);
                self.ready = true;
                self.auth_required = false;
                self.signing_in = false;
                self.status = "Ready".into();
                if !settings.is_empty() {
                    self.settings = settings;
                }
                if let Some(replay) = self.replay.take().filter(|_| replace_history) {
                    self.transcript = replay;
                }
            }
            Event::ReplayStarted => self.replay = Some(Transcript::default()),
            Event::Update(update) => self.apply_update(update),
            Event::PromptStarted(text) => {
                self.busy = true;
                self.status = "Working…".into();
                if self.title == "New conversation" {
                    self.title = text
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(54)
                        .collect();
                    if self.title.is_empty() {
                        self.title = "Conversation".into();
                    }
                }
                self.transcript.plan = Value::Null;
                let mut message = Message {
                    role: Role::User,
                    text,
                    id: None,
                };
                trim_tail(&mut message.text, MESSAGE_BYTES);
                self.transcript.messages.push_back(message);
                self.transcript.trim();
                self.changes.clear();
                self.terminals.clear();
            }
            Event::PromptFinished(reason) => {
                self.busy = false;
                self.status = reason;
            }
            Event::Error {
                message,
                auth_required,
            } => {
                self.replay = None;
                self.busy = false;
                self.auth_required = auth_required;
                self.signing_in = false;
                if auth_required {
                    self.ready = false;
                }
                self.status = message;
            }
            Event::Disconnected(reason) => {
                self.online = false;
                self.signing_in = false;
                self.ready = false;
                self.busy = false;
                self.pid = None;
                self.status = reason;
                self.replay = None;
            }
            Event::Wrote(edit) => {
                // Keep the first version and apply the last known write only if the edits
                // were contiguous. External changes break the association.
                if let Some(index) = self.changes.iter().position(|item| item.path == edit.path) {
                    if let Some(old) = self.changes.remove(index) {
                        let before = if edit.before.as_ref() == Some(&old.after) {
                            old.before
                        } else {
                            edit.before
                        };
                        self.changes.push_back(Edit { before, ..edit });
                    }
                } else {
                    self.changes.push_back(edit);
                }
                while self.changes.len() > 32
                    || self
                        .changes
                        .iter()
                        .map(|edit| edit.after.len() + edit.before.as_ref().map_or(0, String::len))
                        .sum::<usize>()
                        > CHANGE_LIMIT * 2
                {
                    self.changes.pop_front();
                }
            }
            Event::TerminalLog { id, output, exit } => {
                if self.terminals.len() >= 16
                    && let Some(key) = self.terminals.keys().next().cloned()
                {
                    self.terminals.remove(&key);
                }
                self.terminals.insert(id, (output, exit));
            }
            Event::History { next, .. } => self.history_cursor = next,
            Event::Question(_) | Event::Deleted(_) => {}
        }
    }

    fn apply_update(&mut self, update: Update) {
        let target = self.replay.as_mut().unwrap_or(&mut self.transcript);
        match update {
            Update::Message(message) => {
                // Live user chunks mirror the locally submitted prompt. Loading uses
                // a fresh transcript, so each replayed chunk appears just once.
                if message.role != Role::User || self.replay.is_some() {
                    self.replay
                        .as_mut()
                        .unwrap_or(&mut self.transcript)
                        .push(message);
                }
            }
            Update::Tool { id, fields } => target.tool(id, fields),
            Update::Plan(plan) => target.plan = plan,
            Update::Commands(commands) => self.slash = commands,
            Update::Title(title) => self.title = title,
            Update::Settings(settings) => {
                self.settings.retain(|existing| {
                    existing.id.starts_with("_legacy_")
                        && !settings
                            .iter()
                            .any(|option| option.category == existing.category)
                });
                self.settings.extend(settings);
            }
            Update::Mode(mode) => {
                if let Some(setting) = self
                    .settings
                    .iter_mut()
                    .find(|setting| setting.id == "_legacy_mode")
                {
                    setting.current = Value::String(mode);
                }
            }
            Update::SettingValue(id, value) => {
                if let Some(setting) = self.settings.iter_mut().find(|setting| setting.id == id) {
                    setting.current = value;
                }
            }
            Update::Unknown(kind) => {
                if !self.unknown.contains(&kind) {
                    self.unknown.push_back(kind);
                    if self.unknown.len() > 20 {
                        self.unknown.pop_front();
                    }
                }
            }
        }
    }
}
