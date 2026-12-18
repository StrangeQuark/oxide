use crate::{
    git,
    workspace::{Edit, TEXT_LIMIT, Workspace},
};
use similar::ChangeTag;
use std::path::{Path, PathBuf};

const PREVIEW_BYTES: usize = 16 * 1024;
const PREVIEW_LINES: usize = 1500;
pub const MAX_FILES: usize = 64;

pub(crate) struct ReportedEdit {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

impl ReportedEdit {
    pub(crate) fn verify(self, workspace: &Workspace) -> Option<FileChange> {
        let actual = workspace.read_optional(&self.path, TEXT_LIMIT).ok()?;
        let matches = match actual.as_deref() {
            Some(text) => text == self.after,
            None => self.after.is_empty() && self.before.is_some(),
        };
        if !matches {
            return None;
        }
        match self.before {
            Some(before) if actual.is_none() => {
                FileChange::from_item(self.path, &before, "delete", false)
            }
            Some(before) if before != self.after => Some(FileChange::new(
                self.path,
                git::text_diff(&before, &self.after).into_iter(),
            )),
            None => FileChange::from_item(self.path, &self.after, "add", false),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct FileChange {
    pub path: PathBuf,
    pub lines: git::Diff,
    pub added: usize,
    pub removed: usize,
    pub undo: Option<Edit>,
}

impl FileChange {
    fn new(path: PathBuf, lines: impl Iterator<Item = (ChangeTag, String)>) -> Self {
        let mut change = Self {
            path,
            lines: Vec::new(),
            added: 0,
            removed: 0,
            undo: None,
        };
        let mut remaining = PREVIEW_BYTES;
        for (tag, line) in lines {
            change.added += usize::from(tag == ChangeTag::Insert);
            change.removed += usize::from(tag == ChangeTag::Delete);
            if remaining > line.len() && change.lines.len() < PREVIEW_LINES {
                remaining -= line.len() + 1;
                change.lines.push((tag, line));
            } else if remaining > 0 {
                remaining = 0;
                change
                    .lines
                    .push((ChangeTag::Equal, "Diff preview truncated".into()));
            }
        }
        change
    }

    pub fn path_in<'a>(&'a self, workspace: Option<&Path>) -> &'a Path {
        workspace
            .and_then(|root| self.path.strip_prefix(root).ok())
            .unwrap_or(&self.path)
    }

    pub(super) fn from_edit(edit: Edit) -> Self {
        let lines = git::text_diff(edit.before.as_deref().unwrap_or_default(), &edit.after);
        let mut change = Self::new(edit.path.clone(), lines.into_iter());
        change.undo = Some(edit);
        change
    }

    pub(super) fn from_item(path: PathBuf, diff: &str, kind: &str, moved: bool) -> Option<Self> {
        match kind {
            "add" | "delete" => {
                let (tag, prefix, verb) = if kind == "add" {
                    (ChangeTag::Insert, '+', "Created")
                } else {
                    (ChangeTag::Delete, '-', "Deleted")
                };
                let lines =
                    std::iter::once((ChangeTag::Equal, format!("{verb} {}", path.display())))
                        .chain(diff.lines().map(|line| (tag, format!("{prefix}{line}"))));
                Some(Self::new(path, lines))
            }
            _ => {
                let change = Self::from_patch(path, diff);
                (change.has_diff() || moved).then_some(change)
            }
        }
    }

    fn from_patch(path: PathBuf, diff: &str) -> Self {
        let mut in_hunk = false;
        Self::new(
            path,
            diff.lines().map(|line| {
                in_hunk |= line.starts_with("@@ ");
                let tag = match (in_hunk, line.as_bytes().first()) {
                    (true, Some(b'+')) => ChangeTag::Insert,
                    (true, Some(b'-')) => ChangeTag::Delete,
                    _ => ChangeTag::Equal,
                };
                (tag, line.to_owned())
            }),
        )
    }

    fn has_diff(&self) -> bool {
        self.added != 0
            || self.removed != 0
            || self.lines.iter().any(|(_, line)| {
                [
                    "new file mode ",
                    "deleted file mode ",
                    "new mode ",
                    "rename to ",
                    "Binary files ",
                    "GIT binary patch",
                ]
                .iter()
                .any(|prefix| line.starts_with(prefix))
            })
    }

    fn bytes(&self) -> usize {
        self.lines
            .iter()
            .map(|(_, line)| line.len() + std::mem::size_of::<(ChangeTag, String)>())
            .sum::<usize>()
            + self.undo.as_ref().map_or(0, |edit| {
                edit.after.len() + edit.before.as_ref().map_or(0, String::len)
            })
    }
}

pub(super) fn turn_diff(diff: &str) -> Vec<FileChange> {
    // A hunk line starts with a space, +, -, or backslash, so this cannot split file contents.
    let starts = diff
        .starts_with("diff --git ")
        .then_some(0)
        .into_iter()
        .chain(
            diff.match_indices("\ndiff --git ")
                .map(|(offset, _)| offset + 1),
        );
    starts
        .clone()
        .zip(starts.skip(1).chain(std::iter::once(diff.len())))
        .filter_map(|(start, end)| {
            let patch = &diff[start..end];
            let mut path = None;
            for line in patch
                .lines()
                .skip(1)
                .take_while(|line| !line.starts_with("@@ "))
            {
                if let Some(name) = line
                    .strip_prefix("+++ b/")
                    .or_else(|| line.strip_prefix("rename to "))
                {
                    path = Some(name);
                    break;
                }
                if let Some(name) = line.strip_prefix("--- a/") {
                    path = Some(name);
                }
            }
            let path = path.or_else(|| {
                patch
                    .lines()
                    .next()?
                    .rsplit_once(" b/")
                    .map(|(_, name)| name)
            })?;
            let file = FileChange::from_patch(PathBuf::from(path.trim_end_matches('\t')), patch);
            file.has_diff().then_some(file)
        })
        .take(MAX_FILES)
        .collect()
}

#[derive(Default)]
pub struct TurnChanges {
    pub files: Vec<FileChange>,
    has_turn_diff: bool,
}

impl TurnChanges {
    pub(super) fn record_reported(&mut self, changes: Vec<FileChange>) {
        if !self.has_turn_diff {
            for change in changes {
                if self.files.len() >= MAX_FILES {
                    break;
                }
                if !self.files.iter().any(|file| file.path == change.path) {
                    self.files.push(change);
                }
            }
        }
    }

    pub(super) fn replace_diff(&mut self, diff: Vec<FileChange>) {
        self.has_turn_diff = true;
        self.files = diff;
    }

    pub(super) fn record_items(&mut self, items: Vec<FileChange>) {
        if self.has_turn_diff {
            return;
        }
        for mut item in items {
            if let Some(previous) = self.files.iter_mut().find(|file| file.path == item.path) {
                previous.added += item.added;
                previous.removed += item.removed;
                previous.lines.append(&mut item.lines);
                if previous.lines.len() > PREVIEW_LINES
                    || previous
                        .lines
                        .iter()
                        .map(|(_, line)| line.len() + 1)
                        .sum::<usize>()
                        > PREVIEW_BYTES
                {
                    previous.lines.truncate(PREVIEW_LINES);
                    let mut remaining = PREVIEW_BYTES;
                    previous.lines.retain(|(_, line)| {
                        remaining = remaining.saturating_sub(line.len() + 1);
                        remaining > 0
                    });
                    previous
                        .lines
                        .push((ChangeTag::Equal, "Diff preview truncated".into()));
                }
            } else if self.files.len() < MAX_FILES {
                self.files.push(item);
            }
        }
    }

    pub(super) fn record_edit(&mut self, mut edit: Edit) {
        if let Some(index) = self.files.iter().position(|file| file.path == edit.path) {
            let old = self.files.remove(index);
            if let Some(old) = old.undo
                && edit.before.as_ref() == Some(&old.after)
            {
                edit.before = old.before;
            }
        }
        if edit.before.as_ref() != Some(&edit.after) && self.files.len() < MAX_FILES {
            self.files.push(FileChange::from_edit(edit));
        }
    }

    pub(super) fn bytes(&self) -> usize {
        self.files.iter().map(FileChange::bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_diffs_count_hunks_and_include_empty_file_changes() {
        let files = turn_diff(concat!(
            "diff --git a/with space.txt b/with space.txt\n--- a/with space.txt\n+++ b/with space.txt\n",
            "@@ -1 +1,2 @@\n-old\n+new\n+diff --git is file content\n",
            "diff --git a/empty b/empty\ndeleted file mode 100644\n--- a/empty\n+++ /dev/null\n",
        ));
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].path, Path::new("with space.txt"));
        assert_eq!((files[0].added, files[0].removed), (2, 1));
        assert_eq!(files[1].path, Path::new("empty"));
        assert_eq!((files[1].added, files[1].removed), (0, 0));
        assert!(turn_diff("").is_empty());
    }

    #[test]
    fn contiguous_client_writes_that_restore_the_original_leave_no_change() {
        let mut changes = TurnChanges::default();
        changes.record_edit(Edit {
            path: "file.txt".into(),
            before: Some("old\n".into()),
            after: "new\n".into(),
        });
        assert_eq!((changes.files[0].added, changes.files[0].removed), (1, 1));
        changes.record_edit(Edit {
            path: "file.txt".into(),
            before: Some("new\n".into()),
            after: "old\n".into(),
        });
        assert!(changes.files.is_empty());
    }
}
