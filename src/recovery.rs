use crate::{
    config,
    editor::{Document, FILE_LIMIT},
    workspace::Workspace,
};
use anyhow::{Context, Result, ensure};
use ropey::Rope;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const META_LIMIT: usize = 32 * 1024;

#[derive(Deserialize, Serialize)]
struct Location {
    #[serde(with = "config::stored_path")]
    workspace: PathBuf,
    #[serde(with = "config::stored_path")]
    file: PathBuf,
}

#[derive(Clone)]
pub(crate) struct Backup {
    inner: Arc<BackupFiles>,
}

struct BackupFiles {
    directory: PathBuf,
    location: Location,
    _lease: File,
    state: Mutex<WriteState>,
}

#[derive(Default)]
struct WriteState {
    revision: Option<u64>,
    retired: bool,
}

pub(crate) struct Journal {
    root: PathBuf,
    workspace: PathBuf,
    pub pending: Vec<Backup>,
    active: BTreeMap<PathBuf, (Backup, Option<u64>, u64)>,
}

pub(crate) struct Checkpoint {
    backup: Backup,
    revision: u64,
    base: Rope,
    text: Rope,
}

impl Journal {
    pub fn open(state: &Path, workspace: &Workspace) -> Result<Self> {
        let root = state.join("recovery");
        let mut pending = Vec::new();
        let entries = match fs::read_dir(&root) {
            Ok(entries) => Some(entries),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err.into()),
        };
        for entry in entries.into_iter().flatten().flatten() {
            if !entry.file_name().to_string_lossy().starts_with("draft-")
                || !entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                continue;
            }
            let directory = entry.path();
            let Ok(metadata) = config::read_bytes(&directory.join("location.json"), META_LIMIT)
            else {
                continue;
            };
            let Ok(location) = serde_json::from_slice::<Location>(&metadata) else {
                continue;
            };
            if location.workspace != workspace.root
                || !workspace
                    .relative(&workspace.root.join(&location.file))
                    .is_ok_and(|path| !path.as_os_str().is_empty() && path == location.file)
            {
                continue;
            }
            // A second Oxide window may see the directory but cannot claim a live draft.
            let Ok(lease) = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(directory.join("lease"))
            else {
                continue;
            };
            if lease.try_lock().is_err() {
                continue;
            }
            let backup = Backup::new(directory, location, lease);
            if backup.inner.directory.join("draft").is_file() {
                pending.push(backup);
            }
        }
        pending.sort_by(|left, right| left.relative().cmp(right.relative()));
        Ok(Self {
            root,
            workspace: workspace.root.clone(),
            pending,
            active: BTreeMap::new(),
        })
    }

    pub fn collect(&mut self, documents: &[Document], force: bool) -> Result<Vec<Checkpoint>> {
        let mut work = Vec::new();
        for doc in documents {
            if !doc.dirty() {
                self.clear(&doc.path)?;
                continue;
            }
            let relative = doc.path.strip_prefix(&self.workspace)?;
            // A clean tab can reload from disk between two checkpoints.
            // Never encode a delta against a base from an earlier editor epoch.
            if self
                .active
                .get(&doc.path)
                .is_some_and(|entry| entry.2 != doc.epoch)
            {
                self.clear(&doc.path)?;
            }
            if !self.active.contains_key(&doc.path) {
                self.active
                    .insert(doc.path.clone(), (self.create(relative)?, None, doc.epoch));
            }
            let (backup, revision, _) = self.active.get_mut(&doc.path).unwrap();
            if force || *revision != Some(doc.revision) {
                let (base, text) = doc.recovery_buffers();
                work.push(Checkpoint {
                    backup: backup.clone(),
                    revision: doc.revision,
                    base,
                    text,
                });
            }
        }
        for item in &work {
            let path = self.workspace.join(item.backup.relative());
            self.active.get_mut(&path).unwrap().1 = Some(item.revision);
        }
        Ok(work)
    }

    fn create(&self, relative: &Path) -> Result<Backup> {
        fs::create_dir_all(&self.root)?;
        let mut builder = tempfile::Builder::new();
        builder.prefix("draft-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let temp = builder.tempdir_in(&self.root)?;
        let location = Location {
            workspace: self.workspace.clone(),
            file: relative.to_owned(),
        };
        let lease = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(temp.path().join("lease"))?;
        lease.try_lock()?;
        config::save_json(&temp.path().join("location.json"), &location)?;
        Ok(Backup::new(temp.keep(), location, lease))
    }

    pub fn retry_writes(&mut self) {
        for (_, revision, _) in self.active.values_mut() {
            *revision = None;
        }
    }

    pub fn clear(&mut self, path: &Path) -> Result<()> {
        if let Some((backup, _, _)) = self.active.remove(path) {
            backup.discard()?;
        }
        Ok(())
    }

    pub fn adopt(&mut self, index: usize, path: PathBuf) -> Result<()> {
        self.clear(&path)?;
        self.active
            .insert(path, (self.pending.remove(index), None, 0));
        Ok(())
    }

    pub fn discard(&mut self, index: usize) -> Result<()> {
        self.pending[index].discard()?;
        self.pending.remove(index);
        Ok(())
    }
}

impl Backup {
    fn new(directory: PathBuf, location: Location, lease: File) -> Self {
        Self {
            inner: Arc::new(BackupFiles {
                directory,
                location,
                _lease: lease,
                state: Mutex::default(),
            }),
        }
    }

    pub fn relative(&self) -> &Path {
        &self.inner.location.file
    }

    pub fn read(&self) -> Result<(String, String)> {
        let _state = self.inner.state.lock().unwrap();
        let base = config::read_limited(&self.inner.directory.join("base"), FILE_LIMIT)?;
        let draft = config::read_bytes(&self.inner.directory.join("draft"), FILE_LIMIT + 8)?;
        let (header, middle) = draft
            .split_at_checked(8)
            .context("Incomplete recovery data")?;
        let prefix = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
        let suffix = u32::from_le_bytes(header[4..].try_into().unwrap()) as usize;
        let suffix_start = base
            .len()
            .checked_sub(suffix)
            .context("Invalid recovery suffix")?;
        ensure!(
            prefix <= suffix_start
                && base.is_char_boundary(prefix)
                && base.is_char_boundary(suffix_start)
                && prefix + middle.len() + suffix <= FILE_LIMIT,
            "Invalid recovery data"
        );
        let middle = std::str::from_utf8(middle)?;
        ensure!(!middle.contains('\0'), "Invalid recovery text");
        let mut text = String::with_capacity(prefix + middle.len() + suffix);
        text.push_str(&base[..prefix]);
        text.push_str(middle);
        text.push_str(&base[suffix_start..]);
        Ok((base, text))
    }

    fn discard(&self) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        state.retired = true;
        match fs::remove_dir_all(&self.inner.directory) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).context("Could not remove the recovery copy"),
        }
    }
}

impl Drop for BackupFiles {
    fn drop(&mut self) {
        if !self.state.get_mut().unwrap().retired && !self.directory.join("draft").is_file() {
            let _ = fs::remove_dir_all(&self.directory);
        }
        let _ = self._lease.unlock();
    }
}

impl Checkpoint {
    pub fn write_all(work: Vec<Self>) -> Result<()> {
        let mut result = Ok(());
        for item in work {
            if let Err(error) = item.write() {
                result = Err(error);
            }
        }
        result
    }

    fn write(&self) -> Result<()> {
        let mut state = self.backup.inner.state.lock().unwrap();
        if state.retired
            || state
                .revision
                .is_some_and(|written| written >= self.revision)
        {
            return Ok(());
        }
        let dir = &self.backup.inner.directory;
        let base = dir.join("base");
        if !base.is_file() {
            write_file(&base, &[], self.base.chunks())?;
        }
        let (prefix, suffix) = common_edges(&self.base, &self.text);
        let mut header = [0; 8];
        header[..4].copy_from_slice(&(prefix as u32).to_le_bytes());
        header[4..].copy_from_slice(&(suffix as u32).to_le_bytes());
        let middle = self.text.byte_slice(prefix..self.text.len_bytes() - suffix);
        write_file(&dir.join("draft"), &header, middle.chunks())?;
        state.revision = Some(self.revision);
        Ok(())
    }
}

fn write_file<'a>(path: &Path, header: &[u8], chunks: impl Iterator<Item = &'a str>) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
    {
        let mut output = io::BufWriter::new(&mut temp);
        output.write_all(header)?;
        for chunk in chunks {
            output.write_all(chunk.as_bytes())?;
        }
        output.flush()?;
    }
    temp.persist(path)?;
    Ok(())
}

// Store the original once, then atomically replace only the bytes that differ.
fn common_edges(base: &Rope, text: &Rope) -> (usize, usize) {
    let shortest = base.len_bytes().min(text.len_bytes());
    let mut prefix = common_bytes(base.chunks(), text.chunks(), shortest, false);
    while !boundary(base, prefix) || !boundary(text, prefix) {
        prefix -= 1;
    }
    let mut base_end = base.chunks_at_byte(base.len_bytes()).0;
    let mut text_end = text.chunks_at_byte(text.len_bytes()).0;
    let mut suffix = common_bytes(
        std::iter::from_fn(move || base_end.prev()),
        std::iter::from_fn(move || text_end.prev()),
        shortest - prefix,
        true,
    );
    while !boundary(base, base.len_bytes() - suffix) || !boundary(text, text.len_bytes() - suffix) {
        suffix -= 1;
    }
    (prefix, suffix)
}

fn boundary(rope: &Rope, byte: usize) -> bool {
    byte == rope.len_bytes() || rope.byte(byte) & 0xc0 != 0x80
}

fn common_bytes<'a>(
    mut left: impl Iterator<Item = &'a str>,
    mut right: impl Iterator<Item = &'a str>,
    limit: usize,
    reverse: bool,
) -> usize {
    let (mut a, mut b) = (&[][..], &[][..]);
    let mut count = 0;
    while count < limit {
        if a.is_empty() {
            let Some(chunk) = left.next() else { break };
            a = chunk.as_bytes();
        }
        if b.is_empty() {
            let Some(chunk) = right.next() else { break };
            b = chunk.as_bytes();
        }
        let size = a.len().min(b.len()).min(limit - count);
        let (slice_a, slice_b);
        if reverse {
            (a, slice_a) = a.split_at(a.len() - size);
            (b, slice_b) = b.split_at(b.len() - size);
        } else {
            (slice_a, a) = a.split_at(size);
            (slice_b, b) = b.split_at(size);
        }
        if slice_a != slice_b {
            return count
                + if reverse {
                    slice_a
                        .iter()
                        .rev()
                        .zip(slice_b.iter().rev())
                        .take_while(|(a, b)| a == b)
                        .count()
                } else {
                    slice_a
                        .iter()
                        .zip(slice_b)
                        .take_while(|(a, b)| a == b)
                        .count()
                };
        }
        count += size;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Conflict;

    #[cfg(unix)]
    #[test]
    fn non_utf8_paths_survive_preferences_and_draft_recovery() -> Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let state = tempfile::tempdir()?;
        let root = state
            .path()
            .join(std::ffi::OsStr::from_bytes(b"workspace-\xff"));
        fs::create_dir(&root)?;
        let workspace = Workspace::open(&root)?;
        let relative = Path::new(std::ffi::OsStr::from_bytes(b"draft-\xfe.txt"));
        let path = workspace.root.join(relative);
        fs::write(&path, "original")?;
        let mut doc = Document::load(&workspace, path.clone())?;
        doc.text = "unsaved".into();
        doc.revision += 1;
        let mut journal = Journal::open(state.path(), &workspace)?;
        Checkpoint::write_all(journal.collect(&[doc], true)?)?;
        drop(journal);

        let mut prefs = config::Preferences::default();
        prefs.workspaces.insert(
            workspace.root.clone(),
            config::WorkspaceState {
                files: vec![path.clone()],
                active: Some(path.clone()),
            },
        );
        config::Preferences::set_trust(state.path(), &workspace.root, true)?;
        prefs.save(
            state.path(),
            std::slice::from_ref(&workspace.root),
            std::slice::from_ref(&workspace.root),
        )?;
        let saved = config::Preferences::load(state.path())?;
        assert_eq!(saved.recent, std::slice::from_ref(&workspace.root));
        assert_eq!(saved.trusted, saved.recent);
        let tabs = &saved.workspaces[&workspace.root];
        assert_eq!(tabs.active.as_ref(), Some(&path));
        assert_eq!(tabs.files, [path]);

        let journal = Journal::open(state.path(), &workspace)?;
        assert_eq!(journal.pending[0].relative(), relative);
        assert_eq!(
            journal.pending[0].read()?,
            ("original".into(), "unsaved".into())
        );
        Ok(())
    }

    fn fixture() -> Result<(tempfile::TempDir, Workspace, PathBuf)> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("repo");
        fs::create_dir(&root)?;
        let workspace = Workspace::open(&root)?;
        let path = workspace.root.join("app.rs");
        workspace.atomic_write(&path, "fn before() {}\n", true)?;
        Ok((temp, workspace, path))
    }

    #[test]
    fn crash_recovery_preserves_an_external_disk_edit() -> Result<()> {
        let (temp, workspace, path) = fixture()?;
        let mut document = Document::load(&workspace, path.clone())?;
        let mut journal = Journal::open(temp.path(), &workspace)?;
        document.text = "fn draft() {}\n".into();
        document.revision += 1;
        Checkpoint::write_all(journal.collect(&[document], false)?)?;

        // Concurrent windows cannot take a recovery copy that is still live.
        assert!(Journal::open(temp.path(), &workspace)?.pending.is_empty());
        assert_eq!(workspace.read(&path, FILE_LIMIT)?, "fn before() {}\n");
        drop(journal);
        workspace.atomic_write(&path, "fn external() {}\n", false)?;

        let mut journal = Journal::open(temp.path(), &workspace)?;
        let (base, draft) = journal.pending[0].read()?;
        let disk = workspace.read_optional(&path, FILE_LIMIT);
        let mut restored = Document::recovered(path.clone(), base, draft, disk);
        assert!(restored.dirty());
        assert_eq!(restored.content(), "fn draft() {}\n");
        assert!(
            matches!(&restored.conflict, Some(Conflict::Changed(text)) if text == "fn external() {}\n")
        );
        journal.adopt(0, path.clone())?;
        assert!(restored.save(&workspace, false).is_err());
        assert_eq!(workspace.read(&path, FILE_LIMIT)?, "fn external() {}\n");
        restored.save(&workspace, true)?;
        journal.clear(&path)?;
        assert_eq!(workspace.read(&path, FILE_LIMIT)?, "fn draft() {}\n");
        assert!(Journal::open(temp.path(), &workspace)?.pending.is_empty());
        Ok(())
    }

    #[test]
    fn older_checkpoints_cannot_revive_a_saved_or_discarded_draft() -> Result<()> {
        let (temp, workspace, path) = fixture()?;
        let mut documents = [Document::load(&workspace, path.clone())?];
        let mut journal = Journal::open(temp.path(), &workspace)?;
        documents[0].text = "older".into();
        documents[0].revision += 1;
        let older = journal.collect(&documents, false)?;
        documents[0].text = "newer".into();
        documents[0].revision += 1;
        Checkpoint::write_all(journal.collect(&documents, false)?)?;
        Checkpoint::write_all(older)?;
        assert_eq!(journal.active[&path].0.read()?.1, "newer");
        assert!(journal.collect(&documents, false)?.is_empty());

        let queued = journal.collect(&documents, true)?;
        documents[0].save(&workspace, false)?;
        journal.clear(&path)?;
        Checkpoint::write_all(queued)?;
        drop(journal);
        assert!(Journal::open(temp.path(), &workspace)?.pending.is_empty());

        let mut journal = Journal::open(temp.path(), &workspace)?;
        documents[0].text = "discard me".into();
        documents[0].revision += 1;
        Checkpoint::write_all(journal.collect(&documents, false)?)?;
        drop(journal);
        let mut journal = Journal::open(temp.path(), &workspace)?;
        journal.discard(0)?;
        assert_eq!(workspace.read(&path, FILE_LIMIT)?, "newer");
        assert!(Journal::open(temp.path(), &workspace)?.pending.is_empty());
        Ok(())
    }

    #[test]
    fn large_unicode_buffer_checkpoints_store_only_the_changed_span() -> Result<()> {
        let (temp, workspace, path) = fixture()?;
        let base = "é💡\r\n".repeat(190_000);
        workspace.atomic_write(&path, &base, false)?;
        let mut documents = [Document::load(&workspace, path.clone())?];
        let mut journal = Journal::open(temp.path(), &workspace)?;
        let cursor = 300_000;
        assert!(
            documents[0]
                .large
                .as_mut()
                .unwrap()
                .replace(cursor..cursor + 1, "á")
        );
        documents[0].revision += 1;
        Checkpoint::write_all(journal.collect(&documents, false)?)?;
        let (backup, _, _) = &journal.active[&path];
        assert_eq!(
            fs::metadata(backup.inner.directory.join("base"))?.len(),
            base.len() as u64
        );
        assert_eq!(
            fs::metadata(backup.inner.directory.join("draft"))?.len(),
            10
        );
        let expected = documents[0].content().into_owned();
        assert_eq!(backup.read()?, (base, expected.clone()));

        // Removing the workspace file still leaves a complete, restorable buffer.
        fs::remove_file(&path)?;
        drop(journal);
        let journal = Journal::open(temp.path(), &workspace)?;
        let (base, draft) = journal.pending[0].read()?;
        let restored = Document::recovered(path, base, draft, Ok(None));
        assert_eq!(restored.content(), expected);
        assert!(matches!(restored.conflict, Some(Conflict::Missing)));
        Ok(())
    }

    #[test]
    fn reopening_after_the_disk_already_has_the_draft_is_clean() -> Result<()> {
        let (temp, workspace, path) = fixture()?;
        let mut documents = [Document::load(&workspace, path.clone())?];
        documents[0].text = "already saved".into();
        documents[0].revision += 1;
        let mut journal = Journal::open(temp.path(), &workspace)?;
        Checkpoint::write_all(journal.collect(&documents, false)?)?;
        // Simulate interruption after saving the working file and before unlinking the draft.
        documents[0].save(&workspace, false)?;
        drop(journal);
        let mut journal = Journal::open(temp.path(), &workspace)?;
        let (base, draft) = journal.pending[0].read()?;
        let disk = workspace.read_optional(&path, FILE_LIMIT);
        assert!(!Document::recovered(path, base, draft, disk).dirty());
        journal.discard(0)?;
        assert!(journal.pending.is_empty());
        Ok(())
    }

    #[test]
    fn checkpoint_after_clean_reload_uses_new_base() -> anyhow::Result<()> {
        let t = tempfile::tempdir()?;
        let root = t.path().join("repo");
        fs::create_dir(&root)?;
        let w = Workspace::open(&root)?;
        let p = root.join("a");
        fs::write(&p, "AAAA")?;
        let mut j = Journal::open(t.path(), &w)?;
        let mut d = Document::load(&w, p.clone())?;
        d.text.push('1');
        d.revision += 1;
        Checkpoint::write_all(j.collect(std::slice::from_ref(&d), false)?)?;
        d.text.pop();
        d.revision += 1;
        fs::write(&p, "BBBB")?;
        d.refresh(w.read_optional(&p, FILE_LIMIT));
        d.text.push('2');
        d.revision += 1;
        Checkpoint::write_all(j.collect(&[d], true)?)?;
        drop(j);
        let j = Journal::open(t.path(), &w)?;
        assert_eq!(j.pending[0].read()?.1, "BBBB2");
        Ok(())
    }
}
