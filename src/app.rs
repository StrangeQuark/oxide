use crate::{
    agents::{
        backend::{Attachment, Command, Launch},
        events::{AuthTerminal, Event, HistoryItem, Question},
        manager::AgentManager,
        session::Conversation,
    },
    config::{self, Config, Locations, Preferences, WorkspaceState},
    diagnostics,
    editor::{Document, MAX_TABS, label},
    git, search,
    terminal::{MAX_TERMINALS, Terminal},
    workspace::{FileTree, TEXT_LIMIT, Workspace},
};
use anyhow::{Context, Result, bail};
use eframe::egui::{self, Context as Gui};
use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, sync::mpsc};
use tokio_util::sync::CancellationToken;

const MAX_THREADS: usize = 12;
const MAX_HISTORY: usize = 90;
const STATE_LIMIT: usize = 5 * 1024 * 1024;
const ATTACH_LIMIT: usize = 64 * 1024;

type Watch = (notify::RecommendedWatcher, Arc<AtomicBool>);
type BufferChange = (PathBuf, u64, Result<Option<String>>);

pub enum Task {
    Watch(Result<Watch>),
    Refresh(Vec<BufferChange>),
    Git(Result<git::Status>),
    GitCommand(Result<String>),
    Diff(String, Result<git::Diff>),
    Files(Vec<PathBuf>),
    Search(u64, Result<Vec<search::Hit>>),
    Folder(Option<PathBuf>),
    Image(u64, Result<Option<Attachment>>),
    Metrics(diagnostics::Metrics),
    Notify(Result<String>),
}

pub enum Dialog {
    Switch(PathBuf),
    Trust,
    New {
        directory: bool,
        base: PathBuf,
        input: String,
    },
    Move {
        from: PathBuf,
        input: String,
    },
    Delete(PathBuf),
    CloseFile(usize),
    Quit,
    Quick {
        query: String,
    },
    Search {
        query: String,
        regex: bool,
    },
    Line {
        input: String,
    },
    Diff {
        title: String,
        lines: git::Diff,
        reverse: Option<(u64, crate::workspace::Edit)>,
    },
    Reverse(u64, crate::workspace::Edit),
    Auth {
        key: u64,
        method: AuthTerminal,
    },
    Link(String),
    DeleteSession(u64, String),
}

pub struct Pending {
    pub key: u64,
    pub question: Question,
    pub form: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sidebar {
    Files,
    Git,
}

pub struct Ide {
    pub prefs: Preferences,
    pub config: Config,
    pub locations: Locations,
    pub workspace: Option<Workspace>,
    pub tree: FileTree,
    pub selected_path: Option<PathBuf>,
    pub sidebar: Sidebar,
    pub docs: Vec<Document>,
    pub selected: Option<usize>,
    pub tabs: Vec<Terminal>,
    pub term: usize,
    pub focus_terminal: bool,
    pub git: git::Status,
    pub git_running: bool,
    pub commit: String,
    pub agent: String,
    pub conversations: Vec<Conversation>,
    pub thread: Option<u64>,
    pub history: VecDeque<HistoryItem>,
    pub questions: VecDeque<Pending>,
    pub history_open: bool,
    pub dialog: Option<Dialog>,
    pub status: String,
    pub detail: Option<String>,
    pub find: Option<(String, String)>,
    pub files: Option<Vec<PathBuf>>,
    pub hits: Vec<search::Hit>,
    pub searching: bool,
    pub diagnostics: bool,
    pub metrics: Option<(Instant, diagnostics::Metrics, f64)>,
    pub focus_dialog: bool,
    pub focus_prompt: bool,
    pub manager: AgentManager,
    ctx: Gui,
    pub runtime: Runtime,
    jobs: mpsc::Sender<(u64, Task)>,
    results: mpsc::Receiver<(u64, Task)>,
    generation: u64,
    serial: u64,
    search_id: u64,
    work_abort: CancellationToken,
    stop_search: CancellationToken,
    watcher: Option<Watch>,
    git_due: Option<Instant>,
    pending_refresh: bool,
    refresh_running: bool,
    git_refresh_running: bool,
    save_due: Option<Instant>,
    metrics_running: bool,
    auth_reconnect: Vec<(u64, Instant)>,
    last_files: Option<Instant>,
    pub close_ok: bool,
}

impl Ide {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Result<Self> {
        let locations = Locations::discover()?;
        let (config, error) = match Config::load(&locations.config) {
            Ok(config) => (config, None),
            Err(error) => (Config::load(Path::new(""))?, Some(error.to_string())),
        };
        let prefs: Preferences =
            config::load_json(&locations.state.join("preferences.json"), 512 * 1024)
                .unwrap_or_default();
        let history = config::load_json(&locations.state.join("conversations.json"), STATE_LIMIT)
            .unwrap_or_default();
        let ctx = cc.egui_ctx.clone();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(4)
            .enable_all()
            .thread_name("oxide-worker")
            .build()?;
        let wake = {
            let ctx = ctx.clone();
            Arc::new(move || ctx.request_repaint_after(Duration::from_millis(16)))
        };
        let manager = AgentManager::new(runtime.handle().clone(), wake);
        let (jobs, results) = mpsc::channel(24);
        let initial = start.or_else(|| prefs.recent.first().filter(|path| path.is_dir()).cloned());
        let mut this = Self {
            prefs,
            config,
            locations,
            workspace: None,
            tree: FileTree::default(),
            selected_path: None,
            sidebar: Sidebar::Files,
            docs: Vec::new(),
            selected: None,
            tabs: Vec::new(),
            term: 0,
            focus_terminal: false,
            git: git::Status::default(),
            git_running: false,
            commit: String::new(),
            agent: "codex".into(),
            conversations: Vec::new(),
            thread: None,
            history,
            questions: VecDeque::new(),
            history_open: false,
            dialog: None,
            status: "Ready".into(),
            detail: error,
            find: None,
            files: None,
            hits: Vec::new(),
            searching: false,
            diagnostics: false,
            metrics: None,
            focus_dialog: false,
            focus_prompt: false,
            manager,
            ctx,
            runtime,
            jobs,
            results,
            generation: 0,
            serial: 0,
            search_id: 0,
            work_abort: CancellationToken::new(),
            stop_search: CancellationToken::new(),
            watcher: None,
            git_due: None,
            pending_refresh: false,
            refresh_running: false,
            git_refresh_running: false,
            save_due: None,
            metrics_running: false,
            auth_reconnect: Vec::new(),
            last_files: None,
            close_ok: false,
        };
        this.style();
        if let Some(root) = initial
            && let Err(error) = this.open_workspace(root)
        {
            this.fail(error);
        }
        Ok(this)
    }

    pub fn style(&self) {
        let mut visuals = if self.prefs.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        let rgb = |r, g, b| egui::Color32::from_rgb(r, g, b);
        if self.prefs.dark {
            visuals.panel_fill = rgb(22, 27, 37);
            visuals.window_fill = rgb(24, 30, 42);
            visuals.extreme_bg_color = rgb(15, 19, 27);
            visuals.faint_bg_color = rgb(30, 38, 51);
            visuals.selection.bg_fill = rgb(47, 85, 90);
            visuals.widgets.noninteractive.bg_stroke.color = rgb(42, 52, 67);
            visuals.widgets.noninteractive.fg_stroke.color = rgb(198, 208, 223);
            visuals.widgets.inactive.bg_fill = rgb(36, 45, 60);
            visuals.widgets.inactive.weak_bg_fill = rgb(36, 45, 60);
            visuals.widgets.hovered.bg_fill = rgb(49, 62, 80);
            visuals.widgets.hovered.weak_bg_fill = rgb(49, 62, 80);
            visuals.hyperlink_color = rgb(114, 211, 197);
        } else {
            visuals.panel_fill = rgb(245, 247, 251);
            visuals.faint_bg_color = rgb(231, 237, 244);
            visuals.hyperlink_color = rgb(22, 110, 101);
        }
        self.ctx.set_visuals(visuals);
        self.ctx.style_mut_of(self.ctx.theme(), |style| {
            style.spacing.item_spacing = egui::vec2(6.0, 5.0);
            style.spacing.button_padding = egui::vec2(8.0, 4.0);
            style.animation_time = 0.0;
        });
    }

    pub fn sequence(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    fn job(&self, job: impl std::future::Future<Output = Task> + Send + 'static, global: bool) {
        let (send, ctx) = (self.jobs.clone(), self.ctx.clone());
        let generation = if global { 0 } else { self.generation };
        self.runtime.spawn(async move {
            if send.send((generation, job.await)).await.is_ok() {
                ctx.request_repaint();
            }
        });
    }

    pub fn fail(&mut self, error: impl std::fmt::Display) {
        let detail = error.to_string();
        self.status = detail
            .lines()
            .next()
            .unwrap_or("Operation failed")
            .chars()
            .take(185)
            .collect();
        self.detail = Some(detail);
        self.ctx.request_repaint();
    }

    pub fn report(&mut self, result: Result<()>) {
        if let Err(error) = result {
            self.fail(error);
        }
    }

    pub fn choose_folder(&self) {
        let recent = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.root.clone());
        self.job(
            async move {
                let mut picker = rfd::AsyncFileDialog::new().set_title("Open workspace folder");
                if let Some(root) = recent {
                    picker = picker.set_directory(root);
                }
                Task::Folder(picker.pick_folder().await.map(|file| file.path().into()))
            },
            true,
        );
    }

    pub fn request_workspace(&mut self, path: PathBuf) {
        if self.has_pending_work() {
            self.show_dialog(Dialog::Switch(path));
        } else {
            let result = self.open_workspace(path);
            self.report(result);
        }
    }

    pub fn has_pending_work(&self) -> bool {
        self.docs.iter().any(Document::dirty)
            || self.conversations.iter().any(|thread| thread.busy)
            || self.git_running
    }

    pub fn trusted(&self) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|workspace| self.prefs.trusted.contains(&workspace.root))
    }

    pub fn open_workspace(&mut self, root: PathBuf) -> Result<()> {
        let workspace = Workspace::open(&root)?;
        if self
            .workspace
            .as_ref()
            .is_some_and(|old| old.root == workspace.root)
        {
            return Ok(());
        }
        self.record_files();
        self.manager.close_all();
        self.work_abort.cancel();
        self.stop_search.cancel();
        self.work_abort = CancellationToken::new();
        self.generation += 1;
        self.tabs.clear();
        self.watcher = None;
        self.conversations.clear();
        self.auth_reconnect.clear();
        self.thread = None;
        self.questions.clear();
        for doc in &self.docs {
            doc.forget_widget(&self.ctx);
        }
        self.docs.clear();
        self.selected = None;
        self.git = git::Status::default();
        self.git_running = false;
        self.git_refresh_running = false;
        self.refresh_running = false;
        self.pending_refresh = false;
        self.tree = FileTree::default();
        self.selected_path = None;
        self.files = None;
        self.last_files = None;
        self.find = None;
        self.hits.clear();
        self.searching = false;
        self.workspace = Some(workspace.clone());
        self.status = format!("Opened {}", workspace.root.display());
        self.prefs.recent.retain(|path| path != &workspace.root);
        self.prefs.recent.insert(0, workspace.root.clone());
        self.prefs.recent.truncate(15);
        if let Some(saved) = self.prefs.workspaces.get(&workspace.root) {
            let (paths, active) = (saved.files.clone(), saved.active.clone());
            for path in paths.into_iter().take(MAX_TABS) {
                if let Ok(document) = Document::load(&workspace, path) {
                    self.docs.push(document);
                }
            }
            self.selected = active
                .as_ref()
                .and_then(|path| self.docs.iter().position(|doc| &doc.path == path))
                .or_else(|| (!self.docs.is_empty()).then_some(0));
        }
        let ctx = self.ctx.clone();
        self.job(
            async move {
                Task::Watch(
                    tokio::task::spawn_blocking(move || workspace.watch(ctx))
                        .await
                        .map_err(Into::into)
                        .and_then(|result| result),
                )
            },
            false,
        );
        self.git_due = Some(Instant::now());
        self.schedule_save();
        Ok(())
    }

    fn record_files(&mut self) {
        if let Some(workspace) = &self.workspace {
            self.prefs.workspaces.insert(
                workspace.root.clone(),
                WorkspaceState {
                    files: self.docs.iter().map(|doc| doc.path.clone()).collect(),
                    active: self
                        .selected
                        .and_then(|index| self.docs.get(index))
                        .map(|doc| doc.path.clone()),
                },
            );
            let recent: HashSet<_> = self.prefs.recent.iter().collect();
            self.prefs
                .workspaces
                .retain(|root, _| recent.contains(root));
        }
    }

    pub fn schedule_save(&mut self) {
        if self.save_due.is_none() {
            let delay = Duration::from_millis(550);
            self.save_due = Some(Instant::now() + delay);
            self.ctx.request_repaint_after(delay);
        }
    }

    fn persisted(&mut self) -> Result<()> {
        self.record_files();
        config::save_json(&self.locations.state.join("preferences.json"), &self.prefs)?;
        config::save_json(
            &self.locations.state.join("conversations.json"),
            &self.history,
        )?;
        Ok(())
    }

    pub fn workspace(&self) -> Result<&Workspace> {
        self.workspace
            .as_ref()
            .context("Open a workspace folder first")
    }

    pub fn open_doc(&mut self, path: PathBuf, line: Option<usize>) -> Result<()> {
        let index = match self.docs.iter().position(|doc| doc.path == path) {
            Some(index) => index,
            None => {
                if self.docs.len() >= MAX_TABS {
                    bail!("Close a file tab before opening another file");
                }
                let document = Document::load(self.workspace()?, path.clone())
                    .with_context(|| format!("Could not open {}", path.display()))?;
                self.docs.push(document);
                self.docs.len() - 1
            }
        };
        self.selected = Some(index);
        self.selected_path = Some(path);
        if let Some(line) = line {
            self.docs[index].goto_line(line);
        }
        self.schedule_save();
        Ok(())
    }

    pub fn close_file(&mut self, index: usize, discard: bool) {
        if self.docs.get(index).is_some_and(Document::dirty) && !discard {
            self.show_dialog(Dialog::CloseFile(index));
            return;
        }
        let doc = self.docs.remove(index);
        doc.forget_widget(&self.ctx);
        if let Some(workspace) = &self.workspace {
            workspace.dirty.lock().unwrap().remove(&doc.path);
        }
        if let Some(selected) = self.selected {
            self.selected = if self.docs.is_empty() {
                None
            } else if selected > index {
                Some(selected - 1)
            } else {
                Some(selected.min(self.docs.len() - 1))
            };
        }
        self.schedule_save();
    }

    pub fn save_file(&mut self, all: bool) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let mut failures = Vec::new();
        let mut saved = 0;
        for (index, doc) in self.docs.iter_mut().enumerate() {
            if (all || self.selected == Some(index)) && doc.dirty() {
                match doc.save(&workspace, false) {
                    Ok(()) => saved += 1,
                    Err(error) => failures.push(format!("{} · {error}", label(&doc.path))),
                }
            }
        }
        if !failures.is_empty() {
            self.fail(failures.join("\n"));
        } else if saved > 0 {
            self.status = format!("Saved {saved} file{}", if saved == 1 { "" } else { "s" });
        }
    }

    pub fn file_action(&mut self, path: &Path, to: Option<&Path>) -> Result<()> {
        let workspace = self.workspace()?.clone();
        workspace.relative(path)?;
        if path == workspace.root {
            bail!("Choose an item inside the workspace");
        }
        if self
            .docs
            .iter()
            .any(|doc| doc.path.starts_with(path) && doc.dirty())
        {
            bail!("Save or close affected editor tabs before changing this path");
        }
        match to {
            Some(to) => {
                workspace.rename(path, to)?;
                for doc in &mut self.docs {
                    if let Ok(tail) = doc.path.strip_prefix(path) {
                        doc.path = if tail.as_os_str().is_empty() {
                            to.to_owned()
                        } else {
                            to.join(tail)
                        };
                    }
                }
                self.selected_path = Some(to.into());
            }
            None => {
                if path.is_dir() {
                    workspace.directory(path)?;
                    std::fs::remove_dir_all(path)?;
                } else {
                    workspace.remove_file(path)?;
                }
                for index in (0..self.docs.len()).rev() {
                    if self.docs[index].path.starts_with(path) {
                        self.close_file(index, true);
                    }
                }
                self.selected_path = None;
            }
        }
        self.tree.invalidate();
        self.files = None;
        self.bump_git();
        Ok(())
    }

    pub fn show_dialog(&mut self, dialog: Dialog) {
        self.focus_dialog = true;
        self.dialog = Some(dialog);
    }

    pub fn quick(&mut self) {
        self.refresh_files();
        self.show_dialog(Dialog::Quick {
            query: String::new(),
        });
    }

    pub fn refresh_files(&mut self) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        if self.files.is_some()
            || self
                .last_files
                .is_some_and(|last| last.elapsed() < Duration::from_millis(350))
        {
            return;
        }
        self.last_files = Some(Instant::now());
        let root = workspace.root.clone();
        let abort = self.work_abort.clone();
        self.job(
            async move {
                Task::Files(
                    tokio::task::spawn_blocking(move || search::files(&root, &abort))
                        .await
                        .unwrap_or_default(),
                )
            },
            false,
        );
    }

    pub fn search(&mut self, query: String, regex: bool) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        self.stop_search.cancel();
        self.stop_search = self.work_abort.child_token();
        self.search_id += 1;
        self.hits.clear();
        self.searching = !query.trim().is_empty();
        if !self.searching {
            return;
        }
        let root = workspace.root.clone();
        let abort = self.stop_search.clone();
        let id = self.search_id;
        self.job(
            async move {
                tokio::time::sleep(Duration::from_millis(140)).await;
                if abort.is_cancelled() {
                    return Task::Search(id, Ok(Vec::new()));
                }
                Task::Search(id, search::query(&root, &query, regex, abort).await)
            },
            false,
        );
    }

    pub fn cancel_search(&mut self) {
        self.stop_search.cancel();
        self.search_id += 1;
        self.searching = false;
    }

    fn bump_git(&mut self) {
        self.git_due = Some(Instant::now() + Duration::from_millis(180));
        self.ctx.request_repaint_after(Duration::from_millis(180));
    }

    pub fn git_operation(&mut self, operation: git::Operation) {
        if self.git_running {
            return;
        }
        if !self.trusted() {
            self.fail("Trust this workspace before running Git operations that can invoke hooks or filters");
            return;
        }
        let Some(workspace) = &self.workspace else {
            return;
        };
        let root = workspace.root.clone();
        self.git_running = true;
        self.job(
            async move { Task::GitCommand(operation.execute(&root).await) },
            false,
        );
    }

    pub fn git_diff(&self, path: PathBuf, staged: bool, untracked: bool) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let name = format!(
            "{} · {}",
            label(&path),
            if staged { "Staged" } else { "Working tree" }
        );
        self.job(
            async move {
                Task::Diff(
                    name,
                    git::file_diff(&workspace, &path, staged, untracked).await,
                )
            },
            false,
        );
    }

    pub fn new_terminal(&mut self) -> Result<()> {
        if self.tabs.len() >= MAX_TERMINALS {
            bail!("Close a terminal tab before opening another");
        }
        let root = self.workspace()?.root.clone();
        let serial = self.sequence() as usize;
        let mut terminal = Terminal::shell(serial, &self.ctx, &root, &self.config.shell())?;
        terminal.label = format!("Shell {}", self.tabs.len() + 1);
        self.tabs.push(terminal);
        self.term = self.tabs.len() - 1;
        self.prefs.terminal = true;
        self.focus_terminal = true;
        self.schedule_save();
        Ok(())
    }

    pub fn toggle_terminal(&mut self) {
        if self.tabs.is_empty() && !self.prefs.terminal {
            let result = self.new_terminal();
            self.report(result);
        } else {
            self.prefs.terminal = !self.prefs.terminal;
            self.schedule_save();
        }
    }

    pub fn restart_terminal(&mut self, index: usize) {
        if self.tabs[index].auth.is_some() {
            return;
        }
        let root = self.tabs[index].root.clone();
        let id = self.sequence() as usize;
        match Terminal::shell(id, &self.ctx, &root, &self.config.shell()) {
            Ok(mut terminal) => {
                terminal.label.clone_from(&self.tabs[index].label);
                self.tabs[index] = terminal;
                self.focus_terminal = true;
            }
            Err(error) => self.fail(error),
        }
    }

    pub fn thread_index(&self, key: u64) -> Option<usize> {
        self.conversations
            .iter()
            .position(|conversation| conversation.key == key)
    }

    pub fn new_conversation(&mut self, entry: Option<HistoryItem>) -> Result<()> {
        let root = self.workspace()?.root.clone();
        let profile = entry
            .as_ref()
            .map_or_else(|| self.agent.clone(), |entry| entry.agent.clone());
        if let Some(ref entry) = entry {
            if entry.workspace != root {
                bail!("This conversation belongs to a different workspace");
            }
            if let Some(existing) = self.conversations.iter().find(|thread| {
                thread.profile == profile && thread.session.as_ref() == Some(&entry.id)
            }) {
                self.thread = Some(existing.key);
                self.agent = profile;
                self.history_open = false;
                return Ok(());
            }
        }
        if self.conversations.len() >= MAX_THREADS {
            bail!("Close a conversation tab before opening another");
        }
        let key = self.sequence();
        let conversation = Conversation::new(key, profile.clone(), entry.as_ref());
        self.history_open = false;
        self.thread = Some(key);
        self.agent = profile;
        self.conversations.push(conversation);
        if entry.as_ref().is_none_or(|entry| entry.resumable) && self.trusted() {
            self.connect(key)?;
        }
        Ok(())
    }

    pub fn connect(&mut self, key: u64) -> Result<()> {
        if !self.trusted() {
            self.show_dialog(Dialog::Trust);
            return Ok(());
        }
        let workspace = self.workspace()?.clone();
        let index = self.thread_index(key).context("Conversation was closed")?;
        let thread = &mut self.conversations[index];
        let spec = self
            .config
            .agents
            .iter()
            .find(|agent| agent.id == thread.profile)
            .context("Agent profile is missing from configuration")?
            .clone();
        let terminal_auth = cfg!(unix) && safe_auth_target(&spec.executable);
        let idle = (self.config.idle_agent_minutes > 0).then(|| {
            Duration::from_secs(
                self.config
                    .idle_agent_minutes
                    .saturating_mul(60)
                    .min(365 * 86400),
            )
        });
        let result = self.manager.start(
            key,
            Launch {
                spec,
                workspace,
                restore: thread.session.clone(),
                idle,
                terminal_auth,
            },
        );
        if result.is_ok() {
            thread.status = "Starting agent…".into();
            thread.online = true;
        }
        result
    }

    pub fn close_conversation(&mut self, key: u64) {
        let Some(index) = self.thread_index(key) else {
            return;
        };
        if self.conversations[index].busy {
            self.fail("Stop the active turn before closing this conversation");
            return;
        }
        self.cache_thread(index);
        self.manager.close(key);
        self.conversations.remove(index);
        self.questions.retain(|question| question.key != key);
        if self.thread == Some(key) {
            self.thread = self.conversations.last().map(|thread| thread.key);
            if let Some(thread) = self.conversations.last() {
                self.agent.clone_from(&thread.profile);
            }
        }
    }

    pub fn send_agent(&mut self, key: u64, command: Command) {
        if let Err(error) = self.manager.send(key, command) {
            self.fail(error);
        }
    }

    pub fn start_auth(&mut self, key: u64, method: AuthTerminal) -> Result<()> {
        let index = self.thread_index(key).context("Conversation was closed")?;
        let spec = self
            .config
            .agents
            .iter()
            .find(|agent| agent.id == self.conversations[index].profile)
            .context("Missing agent profile")?;
        if !self.trusted() || !safe_auth_target(&spec.executable) {
            bail!("Terminal authentication is unavailable");
        }
        if self.tabs.len() >= MAX_TERMINALS {
            bail!("Close a terminal tab first");
        }
        if self
            .tabs
            .iter()
            .any(|tab| tab.auth == Some(key) && tab.exit().is_none())
        {
            bail!("This conversation already has an authentication terminal");
        }
        let root = self.workspace()?.root.clone();
        let args = [
            "--auth-terminal".into(),
            spec.id.clone(),
            root.to_string_lossy().into_owned(),
            "--".into(),
        ]
        .into_iter()
        .chain(method.args)
        .collect();
        let options = alacritty_terminal::tty::Options {
            shell: Some(alacritty_terminal::tty::Shell::new(
                std::env::current_exe()?.to_string_lossy().into_owned(),
                args,
            )),
            env: method
                .env
                .into_iter()
                .map(|(name, value)| (format!("OXIDE_AUTH_OVERRIDE_{name}"), value))
                .collect(),
            ..Default::default()
        };
        let label = format!("{} login", spec.name);
        self.persisted()?;
        let serial = self.sequence() as usize;
        self.tabs.push(Terminal::spawn(
            serial,
            &self.ctx,
            &root,
            options,
            label,
            Some(key),
        )?);
        self.term = self.tabs.len() - 1;
        self.focus_terminal = true;
        self.prefs.terminal = true;
        Ok(())
    }

    pub fn choose_image(&self, key: u64) {
        self.job(
            async move {
                let Some(file) = rfd::AsyncFileDialog::new()
                    .set_title("Attach image")
                    .add_filter("PNG or JPEG", &["png", "jpg", "jpeg"])
                    .pick_file()
                    .await
                else {
                    return Task::Image(key, Ok(None));
                };
                let path = file.path().to_owned();
                let data = tokio::task::spawn_blocking(move || -> Result<_> {
                    let bytes = config::read_bytes(&path, 2 * 1024 * 1024)?;
                    let (mime, format) = match image::guess_format(&bytes)? {
                        image::ImageFormat::Png => ("image/png", image::ImageFormat::Png),
                        image::ImageFormat::Jpeg => ("image/jpeg", image::ImageFormat::Jpeg),
                        _ => bail!("Select a PNG or JPEG image"),
                    };
                    let mut reader =
                        image::ImageReader::with_format(std::io::Cursor::new(&bytes), format);
                    let mut limits = image::Limits::default();
                    limits.max_image_width = Some(4096);
                    limits.max_image_height = Some(4096);
                    limits.max_alloc = Some(36 * 1024 * 1024);
                    reader.limits(limits);
                    let (width, height) = reader.into_dimensions()?;
                    if width > 4096 || height > 4096 {
                        bail!("Image exceeds 4096 pixels on one axis");
                    }
                    Ok(Some(Attachment::Image {
                        label: label(&path),
                        mime: mime.into(),
                        data: bytes,
                    }))
                })
                .await
                .map_err(Into::into)
                .and_then(|result| result);
                Task::Image(key, data)
            },
            false,
        );
    }

    pub fn attach_editor(&mut self, key: u64, selection: bool) -> Result<()> {
        let index = self.thread_index(key).context("Choose a conversation")?;
        let doc = self
            .selected
            .and_then(|index| self.docs.get(index))
            .context("Open a file in the editor")?;
        self.workspace()?.agent_path(&doc.path, false)?;
        if doc.preview.is_some() {
            bail!("This file is too large to attach");
        }
        let text = if selection {
            doc.selected().context("Select editor text first")?
        } else {
            doc.text.clone()
        };
        let label = if selection {
            format!("{} selection", label(&doc.path))
        } else {
            label(&doc.path)
        };
        let path = (!selection).then(|| doc.path.clone());
        if text.len() > ATTACH_LIMIT {
            bail!("Text attachments are limited to 64 KiB each");
        }
        add_attachment(
            &mut self.conversations[index],
            Attachment::Text { label, path, text },
        )
    }

    pub fn attach_file(&mut self, key: u64, path: &Path) -> Result<()> {
        let index = self.thread_index(key).context("Choose a conversation")?;
        let workspace = self.workspace()?;
        workspace.agent_path(path, false)?;
        let text = workspace.read(path, ATTACH_LIMIT)?;
        let label = workspace.relative(path)?.display().to_string();
        add_attachment(
            &mut self.conversations[index],
            Attachment::Text {
                label,
                path: Some(path.into()),
                text,
            },
        )
    }

    pub fn submit(&mut self, key: u64) -> Result<()> {
        let index = self.thread_index(key).context("Choose a conversation")?;
        let thread = &mut self.conversations[index];
        if !thread.ready || thread.busy {
            bail!("Wait until the agent is ready");
        }
        if thread.prompt.trim().is_empty() {
            bail!("Enter a prompt");
        }
        if thread.prompt.len() > 64 * 1024 {
            bail!("The prompt exceeds 64 KiB");
        }
        self.manager.send(
            key,
            Command::Prompt {
                text: thread.prompt.trim().into(),
                attachments: thread.attachments.clone(),
            },
        )?;
        thread.prompt.clear();
        thread.attachments.clear();
        thread.busy = true;
        thread.status = "Sending…".into();
        self.focus_prompt = true;
        Ok(())
    }

    fn cache_thread(&mut self, index: usize) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        let thread = &self.conversations[index];
        let previous = self.history.iter().find(|entry| {
            Some(&entry.id) == thread.session.as_ref()
                && entry.workspace == workspace.root
                && entry.agent == thread.profile
        });
        if let Some(cache) = thread.metadata(workspace.root.clone(), previous) {
            self.history.retain(|entry| {
                entry.workspace != cache.workspace
                    || entry.agent != cache.agent
                    || entry.id != cache.id
            });
            self.history.push_front(cache);
            self.trim_history();
            self.schedule_save();
        }
    }

    fn trim_history(&mut self) {
        self.history.truncate(MAX_HISTORY);
        let mut size = 0;
        for entry in &mut self.history {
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

    fn apply_agent(&mut self, key: u64, event: Event) {
        let Some(index) = self.thread_index(key) else {
            return;
        };
        match event {
            Event::Question(question) => {
                self.questions.push_back(Pending {
                    key,
                    question,
                    form: BTreeMap::new(),
                });
            }
            Event::History { items, next } => {
                for item in items {
                    if !self.history.iter().any(|entry| {
                        entry.agent == item.agent
                            && entry.id == item.id
                            && entry.workspace == item.workspace
                    }) {
                        self.history.push_front(item);
                    }
                }
                self.trim_history();
                self.schedule_save();
                self.conversations[index].history_cursor = next;
            }
            Event::Deleted(id) => {
                if let Some(workspace) = &self.workspace {
                    let profile = &self.conversations[index].profile;
                    self.history.retain(|entry| {
                        entry.workspace != workspace.root
                            || entry.agent != *profile
                            || entry.id != id
                    });
                    self.schedule_save();
                }
            }
            event => {
                let cache = matches!(
                    event,
                    Event::Ready { .. } | Event::PromptFinished(_) | Event::Disconnected(_)
                );
                if matches!(event, Event::Wrote(_) | Event::PromptFinished(_)) {
                    self.bump_git();
                }
                if matches!(event, Event::Disconnected(_) | Event::PromptFinished(_)) {
                    self.questions.retain(|question| question.key != key);
                }
                self.conversations[index].apply(event);
                if cache {
                    self.cache_thread(index);
                }
            }
        }
    }

    fn apply_job(&mut self, task: Task) {
        match task {
            Task::Watch(Ok(watch)) => self.watcher = Some(watch),
            Task::Watch(Err(error)) => self.fail(error),
            Task::Refresh(files) => {
                self.refresh_running = false;
                for (path, revision, disk) in files {
                    if let Some(doc) = self.docs.iter_mut().find(|doc| doc.path == path) {
                        if doc.revision == revision {
                            let old_id = doc.widget_id();
                            doc.refresh(disk);
                            if doc.widget_id() != old_id {
                                self.ctx.data_mut(|data| {
                                    data.remove::<egui::text_edit::TextEditState>(old_id)
                                });
                            }
                        } else {
                            self.pending_refresh = true;
                        }
                    }
                }
            }
            Task::Git(status) => {
                self.git_refresh_running = false;
                match status {
                    Ok(status) => self.git = status,
                    Err(error) => self.fail(error),
                }
            }
            Task::GitCommand(result) => {
                self.git_running = false;
                self.bump_git();
                self.pending_refresh = true;
                match result {
                    Ok(message) => {
                        self.status = message
                            .lines()
                            .next()
                            .unwrap_or("Git operation completed")
                            .into()
                    }
                    Err(error) => self.fail(error),
                }
            }
            Task::Diff(title, result) => match result {
                Ok(lines) => self.show_dialog(Dialog::Diff {
                    title,
                    lines,
                    reverse: None,
                }),
                Err(error) => self.fail(error),
            },
            Task::Files(files) => self.files = Some(files),
            Task::Search(id, result) => {
                if id == self.search_id {
                    self.searching = false;
                    match result {
                        Ok(hits) => self.hits = hits,
                        Err(error) => self.fail(error),
                    }
                }
            }
            Task::Folder(path) => {
                if let Some(path) = path {
                    self.request_workspace(path);
                }
            }
            Task::Image(key, result) => match result {
                Ok(Some(image)) => {
                    if let Some(index) = self.thread_index(key) {
                        let result = add_attachment(&mut self.conversations[index], image);
                        self.report(result);
                    }
                }
                Ok(None) => {}
                Err(error) => self.fail(error),
            },
            Task::Metrics(metrics) => {
                self.metrics_running = false;
                let now = Instant::now();
                let cpu = self.metrics.as_ref().map_or(0.0, |(last, sample, _)| {
                    100.0 * (metrics.cpu_seconds - sample.cpu_seconds)
                        / now.duration_since(*last).as_secs_f64()
                });
                self.metrics = Some((now, metrics, cpu));
                if self.diagnostics {
                    self.ctx.request_repaint_after(Duration::from_secs(3));
                }
            }
            Task::Notify(result) => match result {
                Ok(message) => self.status = message,
                Err(error) => self.fail(error),
            },
        }
    }

    pub fn agent_version(&self, spec: config::AgentSpec) {
        let Ok(workspace) = self.workspace() else {
            return;
        };
        if !self.trusted() {
            return;
        }
        let root = workspace.root.clone();
        self.job(
            async move {
                let result = async {
                    let executable = spec.executable_path(&root)?;
                    let output = crate::process::capture(
                        tokio::process::Command::new(executable)
                            .current_dir(root)
                            .env_clear()
                            .envs(config::baseline_env())
                            .arg("--version"),
                        8192,
                        Duration::from_secs(5),
                        CancellationToken::new(),
                    )
                    .await?;
                    if !output.success {
                        bail!("{} did not report a version", spec.name);
                    }
                    Ok(String::from_utf8_lossy(&output.stdout)
                        .trim()
                        .chars()
                        .take(180)
                        .collect())
                }
                .await;
                Task::Notify(result)
            },
            false,
        );
    }

    fn refresh(&mut self) {
        for _ in 0..48 {
            let Ok((key, event)) = self.manager.rx.try_recv() else {
                break;
            };
            self.apply_agent(key, event);
        }
        if !self.manager.rx.is_empty() {
            self.ctx.request_repaint_after(Duration::from_millis(16));
        }
        while let Ok((generation, task)) = self.results.try_recv() {
            if generation == 0 || generation == self.generation {
                self.apply_job(task);
            }
        }
        self.questions
            .retain(|pending| !pending.question.answer.is_closed());
        for (key, success) in self
            .tabs
            .iter_mut()
            .filter_map(|tab| {
                let status = tab.exit()?;
                Some((tab.auth.take()?, status.success()))
            })
            .collect::<Vec<_>>()
        {
            if success {
                self.manager.close(key);
                self.auth_reconnect
                    .push((key, Instant::now() + Duration::from_millis(300)));
                self.ctx.request_repaint_after(Duration::from_millis(300));
            } else {
                self.fail("Agent login command did not succeed");
            }
        }
        let now = Instant::now();
        let reconnect = std::mem::take(&mut self.auth_reconnect);
        for (key, when) in reconnect {
            if self.thread_index(key).is_some() {
                if now >= when
                    && self
                        .thread_index(key)
                        .is_some_and(|index| !self.conversations[index].online)
                {
                    let result = self.connect(key);
                    self.report(result);
                } else {
                    self.auth_reconnect.push((key, when));
                }
            }
        }
        if self
            .watcher
            .as_ref()
            .is_some_and(|(_, changed)| changed.swap(false, Ordering::AcqRel))
        {
            self.tree.invalidate();
            self.files = None;
            self.pending_refresh = true;
            self.bump_git();
        }
        let now = Instant::now();
        if self.pending_refresh
            && !self.refresh_running
            && let Some(workspace) = self.workspace.clone()
        {
            self.pending_refresh = false;
            self.refresh_running = true;
            let paths: Vec<_> = self
                .docs
                .iter()
                .map(|doc| (doc.path.clone(), doc.revision))
                .collect();
            self.job(
                async move {
                    Task::Refresh(
                        tokio::task::spawn_blocking(move || {
                            paths
                                .into_iter()
                                .map(|(path, revision)| {
                                    let disk = workspace.read_optional(&path, TEXT_LIMIT);
                                    (path, revision, disk)
                                })
                                .collect()
                        })
                        .await
                        .unwrap_or_default(),
                    )
                },
                false,
            );
        }
        if self.git_due.is_some_and(|when| now >= when)
            && !self.git_refresh_running
            && let Some(workspace) = &self.workspace
        {
            self.git_due = None;
            self.git_refresh_running = true;
            let root = workspace.root.clone();
            self.job(async move { Task::Git(git::status(&root).await) }, false);
        }
        if self.save_due.is_some_and(|when| now >= when) {
            self.save_due = None;
            if let Err(error) = self.persisted() {
                self.fail(error);
            }
        }
        if self.diagnostics
            && !self.metrics_running
            && self
                .metrics
                .as_ref()
                .is_none_or(|(last, _, _)| last.elapsed() >= Duration::from_secs(3))
        {
            self.metrics_running = true;
            let agents = self
                .conversations
                .iter()
                .filter_map(|thread| Some((thread.profile.clone(), thread.pid?)))
                .collect();
            self.job(
                async move {
                    Task::Metrics(
                        tokio::task::spawn_blocking(move || diagnostics::sample(agents))
                            .await
                            .unwrap_or_default(),
                    )
                },
                true,
            );
        }
        // egui keeps the earliest repaint request for a pass. A faster event
        // may wake it before a debounce deadline, so re-arm pending deadlines.
        let now = Instant::now();
        let git = self
            .git_due
            .filter(|_| !self.git_refresh_running && self.workspace.is_some());
        let auth = self
            .auth_reconnect
            .iter()
            .map(|(_, when)| (*when).max(now + Duration::from_millis(50)))
            .min();
        let metrics = if self.diagnostics && !self.metrics_running {
            self.metrics
                .as_ref()
                .map(|(last, _, _)| *last + Duration::from_secs(3))
        } else {
            None
        };
        if let Some(deadline) = [self.save_due, git, auth, metrics]
            .into_iter()
            .flatten()
            .min()
        {
            self.ctx
                .request_repaint_after(deadline.saturating_duration_since(now));
        }
    }
}

fn add_attachment(thread: &mut Conversation, attachment: Attachment) -> Result<()> {
    if thread.attachments.len() >= 5 {
        bail!("Attach up to five items per prompt");
    }
    if matches!(&attachment, Attachment::Image { .. })
        && thread
            .attachments
            .iter()
            .any(|item| matches!(item, Attachment::Image { .. }))
    {
        bail!("Attach one image per prompt");
    }
    thread.attachments.push(attachment);
    Ok(())
}

pub fn safe_auth_target(executable: &Path) -> bool {
    let name = label(executable).to_ascii_lowercase();
    !matches!(
        name.as_str(),
        "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "ssh" | "env" | "cmd" | "powershell"
    ) && !name.ends_with(".bat")
        && !name.ends_with(".cmd")
}

impl eframe::App for Ide {
    fn logic(&mut self, ctx: &Gui, _frame: &mut eframe::Frame) {
        self.refresh();
        if ctx.input(|input| input.viewport().close_requested())
            && !self.close_ok
            && self.has_pending_work()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.show_dialog(Dialog::Quit);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        for index in 0..self.conversations.len() {
            self.cache_thread(index);
        }
        let _ = self.persisted();
        self.tabs.clear();
        self.manager.shutdown();
    }
}
