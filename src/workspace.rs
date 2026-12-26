use anyhow::{Context, Result, bail};
use ignore::WalkBuilder;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
#[cfg(not(target_os = "linux"))]
use std::fs;
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

pub const EDIT_LIMIT: usize = 16 * 1024 * 1024;
pub const TEXT_LIMIT: usize = 1024 * 1024;
pub const CHANGE_LIMIT: usize = 256 * 1024;
const MAX_TREE_CHILDREN: usize = 4000;

#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    #[cfg(target_os = "linux")]
    root_fd: Arc<File>,
    pub dirty: Arc<Mutex<HashSet<PathBuf>>>,
}

#[derive(Clone, Debug)]
pub struct Edit {
    pub path: PathBuf,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    directory: bool,
}

pub struct TreeRow {
    pub path: PathBuf,
    pub depth: usize,
    pub directory: bool,
    pub expanded: bool,
}

const MAX_TREE_ROWS: usize = 20_000;
const TREE_REFRESH_DELAY: Duration = Duration::from_millis(500);

#[derive(Default)]
pub struct FileTree {
    directories: BTreeMap<PathBuf, Vec<Entry>>,
    open: HashSet<PathBuf>,
    rows: Option<Vec<TreeRow>>,
    refresh_due: Option<Instant>,
    pub truncated: bool,
}

impl FileTree {
    pub fn invalidate(&mut self) {
        self.directories.clear();
        self.rows = None;
        self.refresh_due = None;
    }

    pub fn schedule_refresh(&mut self, now: Instant) {
        // Start one batch so continuous filesystem activity cannot delay refreshes indefinitely.
        self.refresh_due.get_or_insert(now + TREE_REFRESH_DELAY);
    }

    pub fn poll_refresh(&mut self, now: Instant) -> Option<Instant> {
        let deadline = self.refresh_due?;
        if now < deadline {
            return Some(deadline);
        }
        self.invalidate();
        None
    }

    pub fn toggle(&mut self, path: PathBuf) {
        if !self.open.remove(&path) {
            self.open.insert(path);
        }
        self.rows = None;
    }

    pub fn collapse_all(&mut self) {
        self.open.clear();
        self.rows = None;
    }

    pub fn reveal(&mut self, root: &Path, path: &Path) {
        self.open.extend(
            path.ancestors()
                .skip(1)
                .take_while(|parent| *parent != root && parent.starts_with(root))
                .map(Path::to_owned),
        );
        self.rows = None;
    }

    pub fn rows(&mut self, root: &Path) -> &[TreeRow] {
        if self.rows.is_none() {
            let mut rows = Vec::new();
            self.truncated = false;
            self.flatten(root, 0, &mut rows);
            self.rows = Some(rows);
        }
        self.rows.as_deref().unwrap_or_default()
    }

    fn flatten(&mut self, path: &Path, depth: usize, rows: &mut Vec<TreeRow>) {
        if rows.len() >= MAX_TREE_ROWS || depth >= 30 {
            self.truncated = true;
            return;
        }
        let cache = self
            .directories
            .entry(path.into())
            .or_insert_with(|| children(path, MAX_TREE_CHILDREN + 1));
        self.truncated |= cache.len() > MAX_TREE_CHILDREN;
        let entries: Vec<_> = cache.iter().take(MAX_TREE_CHILDREN).cloned().collect();
        for item in entries {
            if rows.len() == MAX_TREE_ROWS {
                self.truncated = true;
                break;
            }
            let expanded = item.directory && self.open.contains(&item.path);
            rows.push(TreeRow {
                path: item.path.clone(),
                directory: item.directory,
                depth,
                expanded,
            });
            if expanded {
                self.flatten(&item.path, depth + 1, rows);
            }
        }
    }
}

fn children(path: &Path, limit: usize) -> Vec<Entry> {
    let mut items: Vec<_> = WalkBuilder::new(path)
        .require_git(false)
        .hidden(false)
        .max_depth(Some(1))
        .filter_entry(|entry| entry.file_name() != ".git")
        .build()
        .filter_map(Result::ok)
        .filter(|entry| entry.depth() != 0)
        .take(limit)
        .filter_map(|entry| {
            let ty = entry.file_type()?;
            (ty.is_file() || ty.is_dir()).then(|| Entry {
                directory: ty.is_dir(),
                path: entry.into_path(),
            })
        })
        .collect();
    items.sort_by(|a, b| b.directory.cmp(&a.directory).then(a.path.cmp(&b.path)));
    items
}

impl Workspace {
    pub fn open(root: &Path) -> Result<Self> {
        let root = root
            .canonicalize()
            .with_context(|| format!("Could not open {}", root.display()))?;
        if !root.is_dir() {
            bail!("Choose a folder");
        }
        Ok(Self {
            #[cfg(target_os = "linux")]
            root_fd: Arc::new(File::open(&root)?),
            root,
            dirty: Arc::default(),
        })
    }

    pub fn relative<'a>(&self, path: &'a Path) -> Result<&'a Path> {
        let relative = path
            .strip_prefix(&self.root)
            .context("Path is outside this workspace")?;
        if relative
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            bail!("Path contains invalid components");
        }
        Ok(relative)
    }

    pub fn file_path(&self, file: &str) -> Result<PathBuf> {
        if file.trim().is_empty() {
            bail!("Enter a workspace-relative path");
        }
        let path = self.root.join(file);
        if self.relative(&path)?.as_os_str().is_empty() {
            bail!("Select a path inside the workspace");
        }
        Ok(path)
    }

    pub fn directory(&self, path: &Path) -> Result<PathBuf> {
        let path = self.root.join(path);
        self.relative(&path)?;
        let canonical = path.canonicalize()?;
        if canonical != path || !canonical.is_dir() {
            bail!("Expected a workspace directory without symlinks");
        }
        Ok(canonical)
    }

    pub fn agent_path(&self, path: &Path, write: bool) -> Result<()> {
        let rel = self.relative(path)?;
        if rel.as_os_str().is_empty() {
            bail!("Expected a file inside the workspace");
        }
        for part in rel.components() {
            let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
            if name == ".git"
                || name == ".ssh"
                || name == ".gnupg"
                || name == ".env"
                || name.starts_with(".env.")
                || name.ends_with(".pem")
                || name.ends_with(".key")
                || matches!(
                    name.as_str(),
                    ".netrc" | ".npmrc" | ".pypirc" | "credentials.json"
                )
            {
                bail!("Client access to protected paths is denied");
            }
            if write
                && matches!(
                    name.as_str(),
                    ".github"
                        | ".vscode"
                        | ".oxide"
                        | ".claude"
                        | ".codex"
                        | ".gemini"
                        | ".opencode"
                        | ".mcp.json"
                        | ".gitmodules"
                        | ".gitattributes"
                        | ".githooks"
                        | "agents.md"
                        | "claude.md"
                        | "gemini.md"
                )
            {
                bail!("Client writes to execution and agent configuration are denied");
            }
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn open_relative(&self, relative: &Path, flags: rustix::fs::OFlags) -> io::Result<File> {
        use rustix::fs::{Mode, ResolveFlags, openat2};
        let relative = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        openat2(
            &*self.root_fd,
            relative,
            flags,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map(File::from)
        .map_err(io::Error::from)
    }

    #[cfg(not(target_os = "linux"))]
    fn check_parent(&self, path: &Path) -> Result<()> {
        let parent = path.parent().context("Missing parent directory")?;
        self.directory(parent)?;
        if fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink()) {
            bail!("Symlinks are disabled");
        }
        Ok(())
    }

    pub fn read(&self, path: &Path, max: usize) -> Result<String> {
        let relative = self.relative(path)?;
        #[cfg(target_os = "linux")]
        let file = {
            use rustix::fs::OFlags;
            self.open_relative(
                relative,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            )?
        };
        #[cfg(not(target_os = "linux"))]
        let file = {
            let _ = relative;
            self.check_parent(path)?;
            File::open(path)?
        };
        let meta = file.metadata()?;
        if !meta.is_file() {
            bail!("Expected a regular file");
        }
        if meta.len() > max as u64 {
            bail!("File exceeds the {} KiB limit", max / 1024);
        }
        let mut bytes = Vec::new();
        file.take(max as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > max {
            bail!("File exceeds the {} KiB limit", max / 1024);
        }
        if bytes.contains(&0) {
            bail!("Binary file");
        }
        String::from_utf8(bytes).context("File is not UTF-8 text")
    }

    pub fn read_optional(&self, path: &Path, max: usize) -> Result<Option<String>> {
        match self.read(path, max) {
            Ok(text) => Ok(Some(text)),
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    #[cfg(target_os = "linux")]
    fn parent_fd(&self, path: &Path) -> Result<(File, std::ffi::OsString)> {
        use rustix::fs::OFlags;
        let relative = self.relative(path)?;
        let name = relative
            .file_name()
            .context("Expected a file path")?
            .to_owned();
        let parent = self.open_relative(
            relative.parent().context("Missing parent")?,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        )?;
        Ok((parent, name))
    }

    #[cfg(target_os = "linux")]
    pub fn atomic_write(&self, path: &Path, text: &str, create_only: bool) -> Result<()> {
        use rustix::fs::{
            AtFlags, FileType, Mode, OFlags, RenameFlags, openat, renameat, renameat_with, statat,
            unlinkat,
        };
        use std::sync::atomic::AtomicU64;

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (parent, name) = self.parent_fd(path)?;
        let mode = match statat(&parent, &name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) if create_only => bail!("Destination already exists"),
            Ok(stat) if FileType::from_raw_mode(stat.st_mode).is_file() => {
                Mode::from_raw_mode(stat.st_mode & 0o777)
            }
            Ok(_) => bail!("Expected a regular file without symlinks"),
            Err(rustix::io::Errno::NOENT) => Mode::RUSR | Mode::WUSR,
            Err(error) => return Err(io::Error::from(error).into()),
        };
        let (temporary, mut file) = loop {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let temporary = format!(".oxide-{}-{sequence}.tmp", std::process::id());
            match openat(
                &parent,
                temporary.as_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            ) {
                Ok(fd) => break (temporary, File::from(fd)),
                Err(rustix::io::Errno::EXIST) => continue,
                Err(error) => return Err(io::Error::from(error).into()),
            }
        };
        let result = (|| -> Result<()> {
            file.write_all(text.as_bytes())?;
            // Change permissions using the open descriptor, so a replaced temp name
            // cannot change permissions on another file.
            rustix::fs::fchmod(&file, mode)?;
            file.sync_all()?;
            if create_only {
                renameat_with(
                    &parent,
                    temporary.as_str(),
                    &parent,
                    &name,
                    RenameFlags::NOREPLACE,
                )?;
            } else {
                renameat(&parent, temporary.as_str(), &parent, &name)?;
            }
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(&parent, temporary.as_str(), AtFlags::empty());
        }
        result
    }

    #[cfg(not(target_os = "linux"))]
    pub fn atomic_write(&self, path: &Path, text: &str, create_only: bool) -> Result<()> {
        self.relative(path)?;
        self.check_parent(path)?;
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing parent")?)?;
        temp.write_all(text.as_bytes())?;
        if let Ok(meta) = fs::metadata(path) {
            temp.as_file().set_permissions(meta.permissions())?;
        }
        temp.as_file().sync_all()?;
        if create_only {
            temp.persist_noclobber(path)?;
        } else {
            temp.persist(path)?;
        }
        Ok(())
    }

    pub fn write_for_agent(&self, path: &Path, content: String) -> Result<Option<Edit>> {
        self.agent_path(path, true)?;
        if content.len() > TEXT_LIMIT || content.contains('\0') {
            bail!("Agent write exceeds the text limits");
        }
        let dirty = self.dirty.lock().unwrap();
        if dirty.contains(path) {
            bail!("Editor has unsaved changes. Save or resolve them before retrying.");
        }
        let before = self.read_optional(path, TEXT_LIMIT)?;
        if before.as_ref() == Some(&content) {
            return Ok(None);
        }
        self.atomic_write(path, &content, before.is_none())?;
        let bounded = content.len() + before.as_ref().map_or(0, String::len) <= CHANGE_LIMIT;
        Ok(bounded.then(|| Edit {
            path: path.into(),
            before,
            after: content,
        }))
    }

    pub fn reverse(&self, edit: &Edit) -> Result<()> {
        let dirty = self.dirty.lock().unwrap();
        if dirty.contains(&edit.path) || self.read(&edit.path, TEXT_LIMIT)? != edit.after {
            bail!("The file has changed since the agent write");
        }
        match &edit.before {
            Some(before) => self.atomic_write(&edit.path, before, false),
            None => self.remove_file(&edit.path),
        }
    }

    pub fn create_directory(&self, path: &Path) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let (parent, name) = self.parent_fd(path)?;
            rustix::fs::mkdirat(&parent, name, rustix::fs::Mode::from_raw_mode(0o755))?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.check_parent(path)?;
            fs::create_dir(path)?;
        }
        Ok(())
    }

    pub fn remove_file(&self, path: &Path) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let (parent, name) = self.parent_fd(path)?;
            rustix::fs::unlinkat(&parent, name, rustix::fs::AtFlags::empty())?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.check_parent(path)?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    pub fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let (from_parent, from_name) = self.parent_fd(from)?;
            let (to_parent, to_name) = self.parent_fd(to)?;
            rustix::fs::renameat_with(
                &from_parent,
                from_name,
                &to_parent,
                to_name,
                rustix::fs::RenameFlags::NOREPLACE,
            )?;
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.check_parent(from)?;
            self.check_parent(to)?;
            if to.exists() {
                bail!("Destination already exists");
            }
            fs::rename(from, to)?;
        }
        Ok(())
    }

    pub fn watch(&self, ctx: eframe::egui::Context) -> Result<WorkspaceWatch> {
        let changes = Arc::new(Mutex::new(Changes::default()));
        let changed = changes.clone();
        let mut watch =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let mut pending = changed.lock().unwrap();
                let idle = pending.paths.is_empty() && !pending.all;
                pending.record(event);
                if idle && (pending.all || !pending.paths.is_empty()) {
                    ctx.request_repaint_after(Duration::from_millis(180));
                }
            })?;
        watch.watch(&self.root, RecursiveMode::Recursive)?;
        Ok((watch, changes))
    }
}

pub type WorkspaceWatch = (RecommendedWatcher, Arc<Mutex<Changes>>);
#[derive(Default)]
pub struct Changes {
    pub paths: HashSet<PathBuf>,
    pub all: bool,
    pub listing: bool,
}

impl Changes {
    fn record(&mut self, event: notify::Result<notify::Event>) {
        use notify::{EventKind, event::ModifyKind};
        if self.all {
            return;
        }
        if let Ok(event) = event
            && !event.need_rescan()
            && !event.paths.is_empty()
            && !matches!(event.kind, EventKind::Any | EventKind::Other)
            && self.paths.len() + event.paths.len() <= 4096
        {
            if event.kind.is_access() {
                return;
            }
            self.listing |= !matches!(
                event.kind,
                EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Metadata(_))
            );
            self.paths.extend(event.paths);
        } else {
            self.all = true;
            self.listing = true;
            self.paths.clear();
        }
    }
}

pub fn append_tail(
    buffer: &mut std::collections::VecDeque<u8>,
    bytes: &[u8],
    limit: usize,
) -> bool {
    if bytes.len() >= limit {
        let truncated = !buffer.is_empty() || bytes.len() > limit;
        buffer.clear();
        buffer.extend(&bytes[bytes.len() - limit..]);
        return truncated;
    }
    let discard = (buffer.len() + bytes.len()).saturating_sub(limit);
    buffer.drain(..discard);
    buffer.extend(bytes);
    discard > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_all_clears_nested_expansions() -> Result<()> {
        let root = tempfile::tempdir()?;
        let parent = root.path().join("src");
        let nested = parent.join("nested");
        let file = nested.join("sample.rs");
        std::fs::create_dir_all(&nested)?;
        std::fs::write(&file, "")?;

        let mut tree = FileTree::default();
        tree.reveal(root.path(), &file);
        assert!(tree.rows(root.path()).iter().any(|row| row.path == file));

        tree.collapse_all();
        let rows = tree.rows(root.path());
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].expanded);
        tree.toggle(parent);
        let rows = tree.rows(root.path());
        assert_eq!(rows.len(), 2);
        assert!(!rows[1].expanded);
        Ok(())
    }

    #[test]
    fn watcher_distinguishes_writes_from_directory_changes() {
        use notify::{
            Event, EventKind,
            event::{CreateKind, DataChange, ModifyKind},
        };
        let mut batch = Changes::default();
        let path = PathBuf::from("/repo/a");
        batch.record(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(path.clone())));
        assert!(!batch.listing && !batch.all && batch.paths.contains(&path));
        batch.record(Ok(
            Event::new(EventKind::Create(CreateKind::File)).add_path("/repo/b".into())
        ));
        assert!(batch.listing && !batch.all);
        batch.record(Ok(Event::new(EventKind::Any)));
        assert!(batch.all && batch.listing);
    }

    #[test]
    fn rolling_output_retains_only_the_tail() {
        let mut ring = std::collections::VecDeque::new();
        assert!(!append_tail(&mut ring, b"abc", 4));
        assert!(append_tail(&mut ring, b"de", 4));
        assert_eq!(ring.make_contiguous(), b"bcde");
        assert!(append_tail(&mut ring, b"fghijk", 4));
        assert_eq!(ring.make_contiguous(), b"hijk");
        assert!(append_tail(&mut ring, b"x", 0));
        assert!(ring.is_empty());
    }

    #[test]
    fn tree_batches_external_changes_before_rescanning() {
        let root = tempfile::tempdir().unwrap();
        let placeholder = root.path().join(".aws");
        let persistent = root.path().join(".codex");
        let mut tree = FileTree::default();
        assert!(tree.rows(root.path()).is_empty());

        let start = Instant::now();
        let deadline = start + TREE_REFRESH_DELAY;
        std::fs::create_dir(&placeholder).unwrap();
        tree.schedule_refresh(start);
        assert_eq!(tree.poll_refresh(start), Some(deadline));
        assert!(tree.rows(root.path()).is_empty());

        std::fs::remove_dir(&placeholder).unwrap();
        std::fs::create_dir(&persistent).unwrap();
        let before_deadline = deadline - Duration::from_millis(1);
        tree.schedule_refresh(before_deadline);
        assert_eq!(tree.poll_refresh(before_deadline), Some(deadline));
        assert!(tree.rows(root.path()).is_empty());

        assert_eq!(tree.poll_refresh(deadline), None);
        let rows = tree.rows(root.path());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, persistent);

        std::fs::remove_dir(&persistent).unwrap();
        tree.schedule_refresh(deadline);
        tree.invalidate();
        assert_eq!(tree.poll_refresh(deadline), None);
        assert!(tree.rows(root.path()).is_empty());
    }

    #[test]
    fn safe_write_and_reverse_preserve_user_edits() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let path = workspace.root.join("sample.txt");
        workspace.atomic_write(&path, "local change", true).unwrap();
        let edit = workspace
            .write_for_agent(&path, "agent change".into())
            .unwrap()
            .unwrap();
        workspace
            .atomic_write(&path, "new local change", false)
            .unwrap();
        assert!(workspace.reverse(&edit).is_err());
        workspace
            .atomic_write(&path, "agent change", false)
            .unwrap();
        workspace.reverse(&edit).unwrap();
        assert_eq!(workspace.read(&path, 512).unwrap(), "local change");
    }

    #[test]
    #[cfg(unix)]
    fn rejects_symlinks_traversal_and_sensitive_paths() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let target = outside.path().join("private");
        std::fs::write(&target, "private").unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.root.join("link")).unwrap();
        std::os::unix::fs::symlink(&target, workspace.root.join("file-link")).unwrap();
        for path in ["../private", "link/private", "file-link"] {
            let path = workspace.root.join(path);
            assert!(workspace.read(&path, 512).is_err());
            assert!(workspace.atomic_write(&path, "replacement", false).is_err());
        }
        assert!(
            workspace
                .agent_path(&workspace.root.join(".env.local"), false)
                .is_err()
        );
        assert!(
            workspace
                .agent_path(&workspace.root.join(".git/hooks/pre-commit"), true)
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(target).unwrap(), "private");
    }
}
