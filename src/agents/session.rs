use super::{
    backend::Attachment,
    changes::{FileChange, MAX_FILES, ReportedEdit, TurnChanges},
    events::*,
};
use eframe::egui::TextureHandle;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub const CACHE_BYTES: usize = 192 * 1024;
const MESSAGE_BYTES: usize = 48 * 1024;
const MAX_MESSAGES: usize = 180;
pub const NEW_CONVERSATION: &str = "New conversation";

pub(crate) fn conversation_title(text: &str) -> String {
    const MAX_CHARS: usize = 160;
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Conversation");
    if let Some((end, _)) = line.char_indices().nth(MAX_CHARS) {
        let prefix = &line[..end];
        let end = prefix
            .rfind(char::is_whitespace)
            .filter(|&space| space >= end / 2)
            .unwrap_or(end);
        format!("{}…", line[..end].trim_end())
    } else {
        line.into()
    }
}

impl HistoryItem {
    pub(crate) fn transcript_stamp(entry: Option<&Self>) -> u64 {
        let mut hash = DefaultHasher::new();
        for message in entry.into_iter().flat_map(|entry| &entry.messages) {
            message.role.hash(&mut hash);
            message.phase.hash(&mut hash);
            message.turn.hash(&mut hash);
            message.sent_at.hash(&mut hash);
            message.text.hash(&mut hash);
            for image in &message.images {
                image.id.hash(&mut hash);
            }
        }
        hash.finish()
    }

    pub fn repair_legacy_title(&mut self) {
        const LEGACY_LIMIT: usize = 54;
        if !self.local_title
            && self.title.chars().count() == LEGACY_LIMIT
            && let Some(prompt) = self
                .messages
                .iter()
                .find(|message| message.role == Role::User)
            && let Some(line) = prompt.text.lines().next()
            && line.chars().nth(LEGACY_LIMIT).is_some()
            && line.chars().take(LEGACY_LIMIT).eq(self.title.chars())
        {
            self.title = conversation_title(line);
        }
    }
}

#[derive(Clone)]
pub struct SentImage {
    pub stored: StoredImage,
    pub thumbnail: TextureHandle,
}

#[derive(Default)]
pub struct Transcript {
    pub messages: VecDeque<Message>,
    pub images: BTreeMap<u64, Vec<SentImage>>,
    pub tools: VecDeque<Tool>,
    tool_bytes: usize,
    pub plan: Value,
    pub turn: u64,
    pub active: bool,
    pub changes: BTreeMap<u64, TurnChanges>,
}

pub struct Tool {
    pub id: String,
    pub turn: u64,
    pub fields: Value,
    bytes: usize,
}

impl Transcript {
    fn from_cache(entry: Option<&HistoryItem>) -> Self {
        let mut transcript = Self::default();
        if let Some(entry) = entry {
            transcript.messages = entry.messages.clone();
            for message in &mut transcript.messages {
                if message.turn != 0 {
                    transcript.turn = message.turn;
                } else if message.role == Role::User {
                    transcript.turn += 1;
                }
                message.turn = transcript.turn;
            }
        }
        transcript
    }

    fn begin(&mut self) {
        self.turn += 1;
        self.plan = Value::Null;
    }

    fn push(&mut self, mut message: Message, complete: bool) {
        if message.text.is_empty() && message.phase == MessagePhase::Unknown {
            return;
        }

        let existing = if let Some(id) = &message.id {
            self.messages
                .iter_mut()
                .rev()
                .take_while(|item| item.turn == self.turn)
                .find(|item| item.role == message.role && item.id.as_ref() == Some(id))
        } else {
            self.messages.back_mut().filter(|item| {
                item.turn == self.turn && item.role == message.role && item.id.is_none()
            })
        };
        if let Some(existing) = existing {
            if complete && !message.text.is_empty() {
                existing.text = message.text;
            } else {
                existing.text.push_str(&message.text);
            }
            if message.phase != MessagePhase::Unknown {
                existing.phase = message.phase;
            }
            trim_tail(&mut existing.text, MESSAGE_BYTES);
        } else {
            if message.role == Role::User
                && (self.turn == 0
                    || self
                        .messages
                        .back()
                        .is_some_and(|item| item.turn == self.turn))
            {
                self.begin();
            }
            message.turn = self.turn;
            trim_tail(&mut message.text, MESSAGE_BYTES);
            self.messages.push_back(message);
        }
        self.trim();
    }

    fn restore_prompt_metadata(&mut self, cached: &Self) {
        let mut sent = cached
            .messages
            .iter()
            .rev()
            .filter(|item| item.role == Role::User);
        for message in self
            .messages
            .iter_mut()
            .rev()
            .filter(|item| item.role == Role::User)
        {
            let mut candidates = sent.clone();
            if let Some(item) = candidates.find(|item| item.text == message.text) {
                sent = candidates;
                message.sent_at = item.sent_at.or(message.sent_at);
                message.images.clone_from(&item.images);
                if let Some(images) = cached.images.get(&item.turn) {
                    self.images.insert(message.turn, images.clone());
                }
            }
        }
    }

    fn trim(&mut self) {
        let mut length: usize = self.messages.iter().map(|message| message.text.len()).sum();
        while self.messages.len() > MAX_MESSAGES || length > CACHE_BYTES {
            if let Some(old) = self.messages.pop_front() {
                length -= old.text.len();
                if old.role == Role::User {
                    self.images.remove(&old.turn);
                }
            }
        }
    }

    fn tool(&mut self, id: String, fields: Value) {
        if let Some(tool) = self
            .tools
            .iter_mut()
            .find(|tool| tool.turn == self.turn && tool.id == id)
        {
            if let (Some(current), Value::Object(fields)) = (tool.fields.as_object_mut(), fields) {
                current.extend(fields);
                self.tool_bytes -= tool.bytes;
                tool.bytes = tool.fields.to_string().len();
                self.tool_bytes += tool.bytes;
            }
        } else {
            let bytes = fields.to_string().len();
            self.tool_bytes += bytes;
            self.tools.push_back(Tool {
                bytes,
                id,
                turn: self.turn,
                fields,
            });
        }
        while self.tools.len() > 32 || self.tool_bytes > 384 * 1024 {
            self.tool_bytes -= self.tools.pop_front().unwrap().bytes;
        }
    }

    fn trim_changes(&mut self) {
        while self.changes.len() > 16
            || (self.changes.len() > 1
                && self.changes.values().map(TurnChanges::bytes).sum::<usize>() > 1024 * 1024)
        {
            self.changes.pop_first();
        }
    }
}

fn trim_tail(text: &mut String, limit: usize) {
    if text.len() > limit {
        let low = text.ceil_char_boundary(text.len() - limit + 32);
        text.replace_range(..low, "[Earlier text truncated]\n");
    }
}

#[derive(Default)]
pub struct Draft {
    pub pending_images: usize,
    pub previews: Vec<(u64, TextureHandle)>,
    pub ide_context: bool,
    pub prompt: String,
    pub attachments: Vec<Attachment>,
}

pub struct Conversation {
    pub key: u64,
    pub profile: String,
    pub title: String,
    pub local_title: bool,
    pub session: Option<String>,
    pub native_codex: bool,
    pub signing_in: bool,
    pub signing_out: bool,
    pub capabilities: Option<Capabilities>,
    pub auth: Vec<Auth>,
    pub settings: Vec<Setting>,
    pub initial_codex_settings: Vec<(String, Value)>,
    pub usage: Option<SessionUsage>,
    pub error: Option<String>,
    pub online: bool,
    pub ready: bool,
    pub busy: bool,
    pub auth_required: bool,
    pub history_cursor: Option<String>,
    pub draft: Draft,
    pub send_when_ready: bool,
    pub transcript: Transcript,
    pub(crate) pending_prompt_images: Vec<SentImage>,
    pub(crate) cache_messages: bool,
    pub(crate) cache_origin: u64,
    pub history_visible: usize,
    pub unknown: VecDeque<String>,
    pub slash: Vec<(String, String)>,
    pub terminals: BTreeMap<String, (String, Option<String>)>,
    pub pid: Option<u32>,
    replay: Option<Transcript>,
}

impl Conversation {
    pub(crate) fn reported_edits(
        &self,
        workspace: &crate::workspace::Workspace,
    ) -> Vec<ReportedEdit> {
        let turn = self.transcript.turn;
        let mut edits: Vec<ReportedEdit> = Vec::new();
        let mut remaining = 384 * 1024;
        for block in self
            .transcript
            .tools
            .iter()
            .rev()
            .filter(|tool| tool.turn == turn && tool.fields["status"] == "completed")
            .filter_map(|tool| tool.fields["content"].as_array())
            .flat_map(|blocks| blocks.iter().rev().take(24))
            .filter(|block| block["type"] == "diff")
        {
            if let (Some(path), Some(after)) = (block["path"].as_str(), block["newText"].as_str()) {
                let path = std::path::Path::new(path);
                let before = block["oldText"].as_str();
                let size = after.len() + before.map_or(0, str::len);
                if size <= remaining && workspace.relative(path).is_ok() {
                    if let Some(later) = edits.iter_mut().find(|edit| edit.path == path) {
                        if later.before.as_deref() == Some(after) {
                            later.before = before.map(str::to_owned);
                        }
                    } else if edits.len() < MAX_FILES
                        && !self.transcript.changes.get(&turn).is_some_and(|changes| {
                            changes.files.iter().any(|file| file.path == path)
                        })
                    {
                        edits.push(ReportedEdit {
                            path: path.to_owned(),
                            before: before.map(str::to_owned),
                            after: after.to_owned(),
                        });
                    }
                    remaining -= size;
                }
            }
        }
        edits
    }

    pub(crate) fn record_reported_edits(&mut self, turn: u64, changes: Vec<FileChange>) {
        if !changes.is_empty() {
            self.transcript
                .changes
                .entry(turn)
                .or_default()
                .record_reported(changes);
        }
        self.transcript.trim_changes();
    }

    pub fn new(key: u64, profile: String, entry: Option<&HistoryItem>) -> Self {
        Self {
            key,
            profile,
            title: entry.map_or_else(|| NEW_CONVERSATION.into(), |entry| entry.title.clone()),
            local_title: entry.is_some_and(|entry| entry.local_title),
            session: entry.map(|entry| entry.id.clone()),
            native_codex: entry.is_some_and(|entry| entry.native_codex),
            signing_in: false,
            signing_out: false,
            capabilities: None,
            auth: Vec::new(),
            settings: Vec::new(),
            initial_codex_settings: Vec::new(),
            usage: None,
            error: None,
            online: false,
            ready: false,
            busy: false,
            auth_required: false,
            history_cursor: None,
            draft: Draft::default(),
            send_when_ready: false,
            transcript: Transcript::from_cache(entry),
            pending_prompt_images: Vec::new(),
            cache_messages: false,
            cache_origin: HistoryItem::transcript_stamp(entry),
            history_visible: 20,
            unknown: VecDeque::new(),
            slash: Vec::new(),
            terminals: BTreeMap::new(),
            pid: None,
            replay: None,
        }
    }

    pub fn metadata(
        &self,
        workspace: PathBuf,
        previous: Option<&HistoryItem>,
        include_messages: bool,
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
            local_title: self.local_title,
            messages: if include_messages {
                self.transcript
                    .messages
                    .iter()
                    .filter(|message| message.role != Role::Thought && !message.text.is_empty())
                    .cloned()
                    .collect()
            } else {
                VecDeque::new()
            },
        })
    }

    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Process(pid) => self.pid = Some(pid),
            Event::OpenLogin(_)
            | Event::CodexFinishingSignIn
            | Event::CodexAccount(_)
            | Event::AgentFork(_)
            | Event::CodexGoal { .. }
            | Event::CodexCommandFinished { .. }
            | Event::AgentSignedOut
            | Event::Notice(_) => {}
            Event::SignInRequired => {
                self.auth_required = true;
                self.ready = false;
                self.signing_in = false;
                self.error = None;
            }
            Event::Connected {
                capabilities, auth, ..
            } => {
                self.capabilities = Some(capabilities);
                self.auth = auth;
                self.online = true;
                self.error = None;
                self.slash.clear();
                self.usage = None;
            }
            Event::Ready {
                id,
                replace_history,
                settings,
            } => {
                self.session = Some(id);
                self.initial_codex_settings.clear();
                self.ready = true;
                self.auth_required = false;
                self.signing_in = false;
                self.error = None;
                if !settings.is_empty() {
                    self.settings = settings;
                }
                if let Some(mut replay) = self.replay.take().filter(|_| replace_history) {
                    replay.restore_prompt_metadata(&self.transcript);
                    // Some providers omit image-only prompts or rewrite prompt text on replay.
                    // Keep the cached transcript if replay would discard a saved attachment.
                    let restored: std::collections::HashSet<_> = replay
                        .messages
                        .iter()
                        .flat_map(|message| message.images.iter().map(|image| &image.id))
                        .collect();
                    if self
                        .transcript
                        .messages
                        .iter()
                        .flat_map(|message| &message.images)
                        .all(|image| restored.contains(&image.id))
                    {
                        self.transcript = replay;
                        self.cache_messages |= !self.transcript.messages.is_empty();
                    }
                }
            }
            Event::ReplayStarted => self.replay = Some(Transcript::default()),
            Event::Update(update) => self.apply_update(update),
            Event::PromptStarted(text) => {
                self.busy = true;
                self.error = None;
                if self.title == NEW_CONVERSATION && self.transcript.turn == 0 {
                    self.title = conversation_title(&text);
                }
                self.transcript.begin();
                self.transcript.active = true;
                let mut message = Message::new(Role::User, text, None);
                message.sent_at = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .ok()
                    .map(|time| time.as_secs());
                message.images = self
                    .pending_prompt_images
                    .iter()
                    .map(|image| image.stored.clone())
                    .collect();
                self.transcript.push(message, false);
                if !self.pending_prompt_images.is_empty() {
                    self.transcript.images.insert(
                        self.transcript.turn,
                        std::mem::take(&mut self.pending_prompt_images),
                    );
                }
                self.cache_messages = true;
                self.terminals.clear();
            }
            Event::AgentTurnStarted => {
                self.busy = true;
                self.error = None;
                self.transcript.begin();
                self.transcript.active = true;
                self.terminals.clear();
            }
            Event::PromptFinished(_) => {
                self.busy = false;
                self.transcript.active = false;
            }
            Event::Error {
                message,
                auth_required,
            } => {
                self.replay = None;
                self.pending_prompt_images.clear();
                self.busy = false;
                self.transcript.active = false;
                self.auth_required = auth_required;
                self.signing_in = false;
                self.signing_out = false;
                if !auth_required {
                    self.send_when_ready = false;
                }
                if auth_required {
                    self.ready = false;
                }
                self.error = Some(message);
            }
            Event::Disconnected(reason) => {
                self.pending_prompt_images.clear();
                self.online = false;
                self.signing_in = false;
                self.signing_out = false;
                self.ready = false;
                self.busy = false;
                self.send_when_ready = false;
                self.transcript.active = false;
                self.pid = None;
                self.error = reason;
                self.replay = None;
            }
            Event::Wrote(edit) => {
                let transcript = &mut self.transcript;
                transcript
                    .changes
                    .entry(transcript.turn)
                    .or_default()
                    .record_edit(edit);
                transcript.trim_changes();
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
        let replaying = self.replay.is_some();
        let target = self.replay.as_mut().unwrap_or(&mut self.transcript);
        match update {
            Update::Message(message) => {
                // Live user chunks mirror the locally submitted prompt. Loading uses
                // a fresh transcript, so each replayed chunk appears just once.
                if message.role != Role::User || replaying {
                    self.cache_messages |= !replaying && message.role != Role::Thought;
                    target.push(message, false);
                }
            }
            Update::MessageComplete(message) => {
                self.cache_messages |= !replaying && message.role != Role::Thought;
                target.push(message, true);
            }
            Update::ReplayTurn => target.begin(),
            Update::Tool { id, fields } => target.tool(id, fields),
            Update::TurnDiff(diff) => {
                target
                    .changes
                    .entry(target.turn)
                    .or_default()
                    .replace_diff(diff);
                target.trim_changes();
            }
            Update::FileChanges(files) => {
                target
                    .changes
                    .entry(target.turn)
                    .or_default()
                    .record_items(files);
                target.trim_changes();
            }
            Update::Plan(plan) => target.plan = plan,
            Update::Commands(commands) => self.slash = commands,
            Update::Title(title) if !self.local_title && !title.trim().is_empty() => {
                self.title = conversation_title(&title)
            }
            Update::Title(_) => {}
            Update::Settings(settings) => {
                self.settings.retain(|existing| {
                    existing.id.starts_with("_legacy_")
                        && !settings
                            .iter()
                            .any(|option| option.category == existing.category)
                });
                self.settings.extend(settings);
            }
            Update::Usage(usage) => self.usage = Some(usage),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submitted_images_follow_their_prompt() {
        use eframe::egui::{Color32, ColorImage, Context, TextureOptions};

        let mut conversation = Conversation::new(1, "codex".into(), None);
        let thumbnail = Context::default().load_texture(
            "test-image",
            ColorImage::filled([1, 1], Color32::WHITE),
            TextureOptions::LINEAR,
        );
        conversation.pending_prompt_images.push(SentImage {
            stored: StoredImage {
                id: "test".into(),
                label: "Screenshot.png".into(),
                data: Default::default(),
            },
            thumbnail,
        });
        conversation.apply(Event::PromptStarted("[Image]".into()));
        conversation.apply(Event::PromptStarted("Follow-up".into()));

        let transcript = &conversation.transcript;
        assert_eq!(
            transcript.images[&transcript.messages[0].turn][0]
                .stored
                .label,
            "Screenshot.png"
        );
        assert!(!transcript.images.contains_key(&transcript.messages[1].turn));
        assert!(conversation.pending_prompt_images.is_empty());
    }

    #[test]
    fn history_replay_preserves_saved_image_references() {
        for provider_includes_prompt in [true, false] {
            let mut conversation = Conversation::new(1, "codex".into(), None);
            conversation.apply(Event::PromptStarted("[Image]".into()));
            conversation.transcript.messages[0]
                .images
                .push(StoredImage {
                    id: "123-456-1".into(),
                    label: "Screenshot.png".into(),
                    data: Default::default(),
                });
            conversation.apply(Event::ReplayStarted);
            if provider_includes_prompt {
                conversation.apply(Event::Update(Update::Message(Message::new(
                    Role::User,
                    "[Image]".into(),
                    None,
                ))));
            }
            conversation.apply(Event::Update(Update::Message(Message::new(
                Role::Agent,
                "Replayed reply".into(),
                None,
            ))));
            conversation.apply(Event::Ready {
                id: "chat".into(),
                replace_history: true,
                settings: Vec::new(),
            });

            let messages = &conversation.transcript.messages;
            assert_eq!(messages[0].images[0].id, "123-456-1");
            assert_eq!(messages.len(), if provider_includes_prompt { 2 } else { 1 });
        }
    }

    #[test]
    fn tool_size_tracks_updates_and_evictions() {
        let mut transcript = Transcript::default();
        for id in 0..40 {
            transcript.tool(id.to_string(), serde_json::json!({"output":"a"}));
            transcript.tool(id.to_string(), serde_json::json!({"output":"longer"}));
        }
        assert_eq!(transcript.tools.len(), 32);
        assert_eq!(
            transcript.tool_bytes,
            transcript
                .tools
                .iter()
                .map(|t| t.fields.to_string().len())
                .sum::<usize>()
        );
        transcript.tool(
            "last".into(),
            serde_json::json!({"output":"x".repeat(384*1024)}),
        );
        assert!(transcript.tools.is_empty());
        assert_eq!(transcript.tool_bytes, 0);
    }

    #[test]
    fn ordinary_titles_keep_the_full_first_line_and_repair_old_cache_entries() {
        let text =
            "Research the latest headline and summarize the outcome from at least two sources";
        let mut conversation = Conversation::new(1, "codex".into(), None);
        conversation.session = Some("test".into());
        conversation.apply(Event::PromptStarted(format!("{text}\nMore instructions.")));
        assert_eq!(conversation.title, text);

        let mut old = conversation.metadata(PathBuf::new(), None, true).unwrap();
        old.title = text.chars().take(54).collect();
        old.repair_legacy_title();
        assert_eq!(old.title, text);

        old.title = "Named by the agent".into();
        old.repair_legacy_title();
        assert_eq!(old.title, "Named by the agent");
    }
}
