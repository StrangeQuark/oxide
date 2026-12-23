use crate::{agents::events::HistoryItem, config};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

const MAX_HISTORY: usize = 90;
const STATE_LIMIT: usize = 5 * 1024 * 1024;
const FILE_NAME: &str = "conversations.json";

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct History {
    pub entries: VecDeque<HistoryItem>,
    removed: BTreeMap<PathBuf, BTreeMap<String, HashSet<String>>>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SavedHistory {
    Current(History),
    Legacy(VecDeque<HistoryItem>),
}

impl Default for SavedHistory {
    fn default() -> Self {
        Self::Current(History::default())
    }
}

impl History {
    pub fn load(state: &Path) -> Result<Self> {
        let mut history = match config::load_json(&state.join(FILE_NAME), STATE_LIMIT)? {
            SavedHistory::Current(history) => history,
            SavedHistory::Legacy(entries) => Self {
                entries,
                ..Self::default()
            },
        };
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
        if self.was_removed(&item.workspace, &item.agent, &item.id) {
            return None;
        }
        if let Some(index) = self.entries.iter().position(|entry| {
            entry.agent == item.agent && entry.id == item.id && entry.workspace == item.workspace
        }) {
            let existing = &mut self.entries[index];
            if named && !existing.local_title {
                existing.title = item.title;
            }
            return Some(existing);
        }
        self.entries.push_front(item);
        self.entries.front()
    }

    pub fn trim(&mut self) {
        self.entries.truncate(MAX_HISTORY);
        let mut size = 0;
        for entry in &mut self.entries {
            size += entry
                .messages
                .iter()
                .map(|message| message.text.len())
                .sum::<usize>();
            if size > 1024 * 1024 {
                entry.messages.clear();
            }
        }
    }

    pub fn save(&mut self, state: &Path) -> Result<()> {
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
        fs::create_dir_all(state)?;
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(state.join("conversations.lock"))?;
        lock.lock()?;

        // Carry deletions forward when another window saves an older copy of history.
        let mut history = Self::load(state)?;
        let mut seen = HashSet::new();
        let local = self.entries.iter().cloned();
        let saved = std::mem::take(&mut history.entries);
        history.entries = local
            .chain(saved)
            .filter(|entry| {
                !history.was_removed(&entry.workspace, &entry.agent, &entry.id)
                    && seen.insert((
                        entry.workspace.clone(),
                        entry.agent.clone(),
                        entry.id.clone(),
                    ))
            })
            .collect();
        edit(&mut history);
        history.trim();
        let path = state.join(FILE_NAME);
        if history.removed.is_empty() {
            config::save_json(&path, &history.entries)?;
        } else {
            config::save_json(&path, &history)?;
        }
        *self = history;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::events::{Message, Role};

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
        let entry = |root: &Path, agent: &str, id: &str| HistoryItem {
            workspace: root.into(),
            agent: agent.into(),
            id: id.into(),
            title: id.into(),
            resumable: true,
            native_codex: false,
            local_title: false,
            messages: VecDeque::new(),
        };
        let mut history = History::default();
        history.entries.extend([
            entry(&workspace, "codex", "one"),
            entry(&workspace, "codex", "two"),
            entry(&workspace, "claude", "one"),
            entry(&other, "codex", "one"),
        ]);
        history.save(state.path()).unwrap();
        let mut stale = History::load(state.path()).unwrap();
        assert_eq!(stale.entries.len(), 4);

        history
            .remove(state.path(), &workspace, "codex", Some("one"))
            .unwrap();
        assert_eq!(history.entries.len(), 3);
        stale
            .entries
            .push_front(entry(&workspace, "codex", "three"));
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
}
