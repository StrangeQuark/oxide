use crate::{
    agents::{events::HistoryItem, session::NEW_CONVERSATION},
    config,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io,
    io::Write,
    path::{Path, PathBuf},
};

const MAX_HISTORY: usize = 90;
const STATE_LIMIT: usize = 5 * 1024 * 1024;
const LEGACY_LIMIT: usize = 8 * 1024 * 1024;
const FILE_NAME: &str = "conversations.json";

#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum TitleUpdate {
    #[default]
    Fallback,
    Provider,
    Explicit,
}

#[derive(Clone, Copy, Default)]
struct Edit {
    title: TitleUpdate,
    title_from: Option<u64>,
    messages_from: Option<u64>,
    touch: bool,
}

type HistoryKey = (PathBuf, String, String);

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct History {
    pub entries: VecDeque<HistoryItem>,
    #[serde(with = "config::stored_path::map")]
    removed: BTreeMap<PathBuf, BTreeMap<String, HashSet<String>>>,
    #[serde(skip)]
    pending: BTreeMap<HistoryKey, Edit>,
    #[serde(skip)]
    compact: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedHistory {
    Current(History),
    Legacy(VecDeque<HistoryItem>),
}

fn image_dir(state: &Path) -> PathBuf {
    state.join("conversation-images")
}

pub(super) fn image_path(state: &Path, id: &str) -> Option<PathBuf> {
    if id.is_empty()
        || id.len() > 80
        || !id.bytes().all(|byte| byte.is_ascii_digit() || byte == b'-')
    {
        return None;
    }
    Some(image_dir(state).join(id))
}

impl History {
    pub fn load(state: &Path) -> Result<Self> {
        // Older versions could exceed the writer's advertised limit by escaping
        // control characters. Accept those files once so they can be compacted.
        let bytes = match config::read_bytes(&state.join(FILE_NAME), LEGACY_LIMIT) {
            Ok(bytes) => bytes,
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
            {
                return Ok(Self::default());
            }
            Err(error) => return Err(error),
        };
        let mut history = match serde_json::from_slice(&bytes)? {
            SavedHistory::Current(history) => history,
            SavedHistory::Legacy(entries) => Self {
                entries,
                ..Self::default()
            },
        };
        history.compact = bytes.len() > STATE_LIMIT;
        history
            .entries
            .iter_mut()
            .for_each(HistoryItem::repair_legacy_title);
        Ok(history)
    }

    pub fn was_removed(&self, workspace: &Path, agent: &str, id: &str) -> bool {
        self.removed
            .get(workspace)
            .and_then(|agents| agents.get(agent))
            .is_some_and(|ids| ids.contains(id))
    }

    pub fn merge_listed(&mut self, item: HistoryItem, named: bool) -> Option<&HistoryItem> {
        let title = if named {
            TitleUpdate::Provider
        } else {
            TitleUpdate::Fallback
        };
        self.record(item, title, None, false)
    }

    pub(super) fn record(
        &mut self,
        item: HistoryItem,
        title: TitleUpdate,
        messages_from: Option<u64>,
        touch: bool,
    ) -> Option<&HistoryItem> {
        if self.was_removed(&item.workspace, &item.agent, &item.id) {
            return None;
        }
        let index = self.find(&item);
        let title_from = index.map(|index| title_stamp(&self.entries[index]));
        if let Some(index) = index
            && !touch
            && messages_from.is_none()
            && !should_rename(&self.entries[index], &item, title)
        {
            return self.entries.get(index);
        }
        let edit = self.pending.entry(key(&item)).or_default();
        if edit.title < title || edit.title_from.is_none() {
            edit.title_from = title_from;
        }
        edit.title = edit.title.max(title);
        edit.messages_from = edit.messages_from.or(messages_from);
        edit.touch |= touch;
        Some(self.apply(
            item,
            index,
            Edit {
                title,
                title_from,
                messages_from,
                touch,
            },
        ))
    }

    fn find(&self, item: &HistoryItem) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.workspace == item.workspace && entry.agent == item.agent && entry.id == item.id
        })
    }

    fn apply(&mut self, mut item: HistoryItem, index: Option<usize>, edit: Edit) -> &HistoryItem {
        if let Some(index) = index {
            let saved = &mut self.entries[index];
            saved.resumable |= item.resumable;
            if should_rename(saved, &item, edit.title)
                && (edit.title != TitleUpdate::Provider
                    || saved.title == NEW_CONVERSATION
                    || edit.title_from == Some(title_stamp(saved)))
            {
                std::mem::swap(&mut saved.title, &mut item.title);
                saved.local_title = item.local_title;
            }
            // A replay or a snapshot based on an older cache must not replace a
            // transcript another window has already updated.
            if let Some(base) = edit.messages_from
                && !item.messages.is_empty()
                && (saved.messages.is_empty() || base == HistoryItem::transcript_stamp(Some(saved)))
            {
                saved.messages = item.messages;
            }
            if !edit.touch {
                return &self.entries[index];
            }
            item = self.entries.remove(index).unwrap();
        }
        self.entries.push_front(item);
        self.entries.front().unwrap()
    }

    pub fn trim(&mut self) {
        self.entries.truncate(MAX_HISTORY);
        let mut remaining = 1024 * 1024;
        for entry in &mut self.entries {
            let size = entry
                .messages
                .iter()
                .map(|message| message.text.len())
                .sum::<usize>();
            if size <= remaining {
                remaining -= size;
            } else {
                entry.messages.clear();
            }
        }
        self.pending.retain(|(workspace, agent, id), _| {
            self.entries
                .iter()
                .any(|item| &item.workspace == workspace && &item.agent == agent && &item.id == id)
        });
    }

    pub fn save(&mut self, state: &Path) -> Result<()> {
        if self.pending.is_empty() && !self.compact {
            return Ok(());
        }
        self.update(state, |_| {})
    }

    pub fn remove(
        &mut self,
        state: &Path,
        workspace: &Path,
        agent: &str,
        id: Option<&str>,
    ) -> Result<()> {
        self.update(state, |history| {
            let removed = history
                .removed
                .entry(workspace.to_owned())
                .or_default()
                .entry(agent.into())
                .or_default();
            if let Some(id) = id {
                removed.insert(id.into());
            }
            history.entries.retain(|entry| {
                if entry.workspace == workspace
                    && entry.agent == agent
                    && id.is_none_or(|id| entry.id == id)
                {
                    removed.insert(entry.id.clone());
                    false
                } else {
                    true
                }
            });
        })
    }

    fn update(&mut self, state: &Path, edit: impl FnOnce(&mut Self)) -> Result<()> {
        let _lock = config::lock_state(state, "conversations.lock")?;
        let mut history = Self::load(state)?;
        for entry in self.entries.iter().rev() {
            if let Some(&edit) = self.pending.get(&key(entry))
                && !history.was_removed(&entry.workspace, &entry.agent, &entry.id)
            {
                let index = history.find(entry);
                history.apply(entry.clone(), index, edit);
            }
        }
        edit(&mut history);
        history.trim();
        let bytes = history.encode()?;
        let mut live_images = HashSet::new();
        for image in history
            .entries
            .iter_mut()
            .flat_map(|entry| &mut entry.messages)
            .flat_map(|message| &mut message.images)
        {
            if let Some(path) = image_path(state, &image.id) {
                if live_images.insert(image.id.clone()) && !image.data.is_empty() && !path.is_file()
                {
                    config::save_state(&path, |file| Ok(file.write_all(&image.data)?))?;
                }
                image.data = Default::default();
            }
        }
        config::save_state(&state.join(FILE_NAME), |file| Ok(file.write_all(&bytes)?))?;
        // Only prune after committing history, while still holding its lock.
        if let Ok(files) = fs::read_dir(image_dir(state)) {
            for file in files.flatten() {
                if let Some(id) = file.file_name().to_str()
                    && !live_images.contains(id)
                    && image_path(state, id).is_some()
                {
                    let _ = fs::remove_file(file.path());
                }
            }
        }
        history.compact = false;
        *self = history;
        Ok(())
    }

    fn encode(&mut self) -> Result<Vec<u8>> {
        #[derive(Serialize)]
        struct Metadata<'a> {
            #[serde(with = "config::stored_path::map")]
            removed: &'a BTreeMap<PathBuf, BTreeMap<String, HashSet<String>>>,
        }

        let mut bytes = Vec::new();
        let closing = if self.removed.is_empty() {
            bytes.push(b'[');
            b"]".as_slice()
        } else {
            serde_json::to_writer(
                &mut bytes,
                &Metadata {
                    removed: &self.removed,
                },
            )?;
            bytes.pop();
            bytes.extend_from_slice(b",\"entries\":[");
            b"]}".as_slice()
        };
        let budget = STATE_LIMIT - closing.len();
        ensure!(
            bytes.len() <= budget,
            "Conversation deletion history exceeds the storage limit"
        );
        let mut kept = 0;
        for entry in &mut self.entries {
            let start = bytes.len();
            if kept > 0 {
                bytes.push(b',');
            }
            let value_start = bytes.len();
            serde_json::to_writer(&mut bytes, entry)?;
            if bytes.len() > budget {
                bytes.truncate(value_start);
                entry.messages.clear();
                serde_json::to_writer(&mut bytes, entry)?;
                if bytes.len() > budget {
                    bytes.truncate(start);
                    break;
                }
            }
            kept += 1;
        }
        self.entries.truncate(kept);
        bytes.extend_from_slice(closing);
        Ok(bytes)
    }
}

fn key(item: &HistoryItem) -> HistoryKey {
    (item.workspace.clone(), item.agent.clone(), item.id.clone())
}

fn title_stamp(entry: &HistoryItem) -> u64 {
    let mut hash = DefaultHasher::new();
    entry.title.hash(&mut hash);
    entry.local_title.hash(&mut hash);
    hash.finish()
}

fn should_rename(saved: &HistoryItem, item: &HistoryItem, update: TitleUpdate) -> bool {
    if saved.title == item.title && saved.local_title == item.local_title {
        return false;
    }
    match update {
        TitleUpdate::Fallback => saved.title == NEW_CONVERSATION && item.title != NEW_CONVERSATION,
        TitleUpdate::Provider => !saved.local_title && item.title != NEW_CONVERSATION,
        TitleUpdate::Explicit => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::events::{Message, Role};

    fn entry(root: &Path, agent: &str, id: &str) -> HistoryItem {
        HistoryItem {
            workspace: root.into(),
            agent: agent.into(),
            id: id.into(),
            title: id.into(),
            resumable: true,
            native_codex: false,
            local_title: false,
            messages: VecDeque::new(),
        }
    }

    #[test]
    fn sent_image_bytes_survive_history_reload_and_are_removed_with_the_chat() -> Result<()> {
        use crate::agents::events::StoredImage;

        let state = tempfile::tempdir()?;
        let workspace = state.path().join("workspace");
        let mut chat = entry(&workspace, "codex", "chat");
        let mut message = Message::new(Role::User, "[Image]".into(), None);
        let data = vec![42; 2 * 1024 * 1024];
        message.images.push(StoredImage {
            id: "123-456-1".into(),
            label: "Screenshot.png".into(),
            data: data.clone().into(),
        });
        chat.messages.push_back(message);

        let mut history = History::default();
        history.record(chat, TitleUpdate::Fallback, None, true);
        history.save(state.path())?;

        let mut reopened = History::load(state.path())?;
        let image = &reopened.entries[0].messages[0].images[0];
        assert_eq!(image.label, "Screenshot.png");
        assert!(image.data.is_empty());
        let path = image_path(state.path(), &image.id).unwrap();
        assert_eq!(fs::read(&path)?, data);
        assert!(fs::metadata(state.path().join(FILE_NAME))?.len() < 1024);

        reopened.remove(state.path(), &workspace, "codex", Some("chat"))?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn saved_agent_titles_refresh_cached_history_without_replacing_transcripts() {
        let state = tempfile::tempdir().unwrap();
        let workspace = state.path().join("workspace");
        let item = HistoryItem {
            workspace: workspace.clone(),
            agent: "codex".into(),
            id: "session".into(),
            title: "First prompt".into(),
            resumable: true,
            native_codex: true,
            local_title: false,
            messages: VecDeque::new(),
        };
        let mut history = History::default();
        let mut cached = item.clone();
        cached
            .messages
            .push_back(Message::new(Role::User, "First prompt".into(), None));
        history.entries.push_back(cached);
        let mut named = item.clone();
        named.title = "Generated title".into();
        let entry = history.merge_listed(named.clone(), true).unwrap();
        assert_eq!(entry.title, "Generated title");
        assert_eq!(entry.messages[0].text, "First prompt");

        assert_eq!(
            history.merge_listed(item, false).unwrap().title,
            "Generated title"
        );
        history.entries[0].title = "Manually named".into();
        history.entries[0].local_title = true;
        assert_eq!(
            history.merge_listed(named.clone(), true).unwrap().title,
            "Manually named"
        );

        history
            .remove(state.path(), &workspace, "codex", Some("session"))
            .unwrap();
        assert!(history.merge_listed(named, true).is_none());
    }

    #[test]
    fn removals_survive_reload_and_stale_windows_and_stay_in_scope() {
        let state = tempfile::tempdir().unwrap();
        let workspace = state.path().join("workspace");
        let other = state.path().join("other");
        let mut history = History::default();
        for item in [
            entry(&workspace, "codex", "one"),
            entry(&workspace, "codex", "two"),
            entry(&workspace, "claude", "one"),
            entry(&other, "codex", "one"),
        ] {
            history.record(item, TitleUpdate::Fallback, None, true);
        }
        history.save(state.path()).unwrap();
        let mut stale = History::load(state.path()).unwrap();
        assert_eq!(stale.entries.len(), 4);

        history
            .remove(state.path(), &workspace, "codex", Some("one"))
            .unwrap();
        assert_eq!(history.entries.len(), 3);
        stale.record(
            entry(&workspace, "codex", "three"),
            TitleUpdate::Fallback,
            None,
            true,
        );
        stale.save(state.path()).unwrap();
        assert!(stale.was_removed(&workspace, "codex", "one"));
        assert_eq!(stale.entries.len(), 4);

        history
            .remove(state.path(), &workspace, "codex", None)
            .unwrap();
        stale.save(state.path()).unwrap();
        let reloaded = History::load(state.path()).unwrap();
        for id in ["one", "two", "three"] {
            assert!(reloaded.was_removed(&workspace, "codex", id));
        }
        assert_eq!(reloaded.entries.len(), 2);
        assert!(
            reloaded
                .entries
                .iter()
                .all(|entry| { entry.workspace != workspace || entry.agent != "codex" })
        );
    }

    #[test]
    fn stale_windows_keep_newer_titles_and_replies() -> Result<()> {
        let state = tempfile::tempdir()?;
        let workspace = state.path().join("workspace");
        let mut first = entry(&workspace, "codex", "one");
        first
            .messages
            .push_back(Message::new(Role::User, "Question".into(), None));
        let mut history = History::default();
        history.record(
            first.clone(),
            TitleUpdate::Fallback,
            Some(HistoryItem::transcript_stamp(None)),
            true,
        );
        history.save(state.path())?;
        let mut stale = History::load(state.path())?;
        let mut untouched = History::load(state.path())?;

        let origin = HistoryItem::transcript_stamp(Some(&first));
        let mut newer = first.clone();
        newer.title = "New title".into();
        newer
            .messages
            .push_back(Message::new(Role::Agent, "New reply".into(), None));
        history.record(newer, TitleUpdate::Provider, Some(origin), true);
        history.save(state.path())?;

        untouched.save(state.path())?;
        first.title = "Old title from a listing".into();
        first
            .messages
            .push_back(Message::new(Role::Agent, "Older reply".into(), None));
        stale.record(first, TitleUpdate::Provider, Some(origin), true);
        stale.record(
            entry(&workspace, "claude", "separate"),
            TitleUpdate::Fallback,
            None,
            true,
        );
        stale.save(state.path())?;

        let history = History::load(state.path())?;
        let saved = history
            .entries
            .iter()
            .find(|item| item.id == "one")
            .unwrap();
        assert_eq!(saved.title, "New title");
        assert_eq!(saved.messages[1].text, "New reply");
        assert!(history.entries.iter().any(|item| item.id == "separate"));
        Ok(())
    }

    #[test]
    fn oversized_legacy_cache_is_compacted_and_new_writes_fit_the_read_limit() -> Result<()> {
        let state = tempfile::tempdir()?;
        let workspace = state.path().join("workspace");
        let entries = (0..6)
            .map(|index| {
                let mut item = entry(&workspace, "codex", &format!("session-{index}"));
                item.messages.push_back(Message::new(
                    Role::Agent,
                    "\u{1}".repeat(170 * 1024),
                    None,
                ));
                item
            })
            .collect::<Vec<_>>();
        let path = state.path().join(FILE_NAME);
        config::save_json(&path, &entries)?;
        assert!(path.metadata()?.len() > STATE_LIMIT as u64);
        let mut history = History::load(state.path())?;
        history.save(state.path())?;
        assert!(path.metadata()?.len() <= STATE_LIMIT as u64);
        let mut history = History::load(state.path())?;
        assert_eq!(history.entries.len(), 6);
        assert_eq!(
            history.entries[0].messages[0].text,
            entries[0].messages[0].text
        );
        assert!(history.entries[5].messages.is_empty());
        history.remove(state.path(), &workspace, "codex", Some("session-5"))?;
        assert!(History::load(state.path())?.was_removed(&workspace, "codex", "session-5"));
        Ok(())
    }
}
