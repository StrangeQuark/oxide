mod easter_egg;
mod files;
mod history;
mod images;
mod recovery;

use crate::{
    agents::{
        CodexMode,
        backend::{Attachment, Command, Launch},
        changes::FileChange,
        codex::{CodexDraftSettings, allowed_during_turn, slash_command},
        commands::{
            AvailableCommands, editor_command, model_setting, resolve_editor_command, split_command,
        },
        events::{AuthTerminal, Event, HistoryItem, Question, StoredImage, Update},
        install,
        manager::AgentManager,
        session::{Conversation, Draft, SentImage},
    },
    config::{self, Config, Locations, Preferences, WorkspaceState},
    diagnostics,
    editor::{Document, FILE_LIMIT, MAX_TABS, label},
    git,
    recovery::Journal,
    search,
    terminal::{MAX_TERMINALS, Terminal},
    updates,
    workspace::{FileTree, Workspace},
};
use anyhow::{Context, Result, bail};
use eframe::egui::{self, Context as Gui};
use history::{History, TitleUpdate};
use notify::Watcher;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{runtime::Runtime, sync::mpsc};
use tokio_util::sync::CancellationToken;

const MAX_THREADS: usize = 12;
const ATTACH_LIMIT: usize = 64 * 1024;

type Watch = (notify::RecommendedWatcher, Arc<AtomicBool>);
type BufferChange = (PathBuf, u64, Result<Option<String>>);

pub enum Task {
    Watch(Result<crate::workspace::WorkspaceWatch>),
    Refresh(Vec<BufferChange>),
    Recovery(Result<()>),
    Replaced(Result<Option<Box<files::Replacement>>>),
    Saved(Result<Vec<(crate::editor::Save, Result<()>)>>),
    Deleted(PathBuf, Result<()>),
    Compared(u64, Result<(String, git::Diff)>),
    Git(Result<git::Status>),
    GitCommand(Result<String>),
    GitDiff(u64, Result<git::FileDiff>),
    AgentReview(u64, Result<String>),
    AgentChanges {
        key: u64,
        session: String,
        turn: u64,
        files: Vec<FileChange>,
    },
    EditorMarks(u64, Arc<git::EditorBaseline>, Vec<git::ChangeMark>),
    Files(search::FileIndex),
    Search(u64, Result<Vec<search::Hit>>),
    Folder(Option<PathBuf>),
    Image(Option<u64>, u64, Result<Option<images::Prepared>>),
    Metrics(diagnostics::Metrics),
    AgentChange(Result<()>),
    AgentUpdates(Vec<install::Release>),
    AppUpdateChecked(Option<updates::Offer>),
    AppUpdateFinished(Result<updates::Installed>),
    #[cfg(target_os = "linux")]
    Browser(Result<()>),
}

pub enum Dialog {
    ImagePreview {
        label: String,
        texture: egui::TextureHandle,
        zoom: f32,
    },
    Switch(PathBuf),
    Trust,
    Agents,
    AgentUpdates,
    AppUpdate(updates::Offer),
    AppUpdating,
    AppUpdateFinished(Result<updates::Installed>),
    InstallAgent(String),
    RemoveAgent(String),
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
    Recover,
    SaveCopy {
        source: PathBuf,
        name: String,
    },
    Quit,
    Comparing(u64),
    Quick {
        query: String,
    },
    Line {
        input: String,
    },
    Diff {
        title: String,
        lines: git::Diff,
    },
    RecoveryDiff {
        title: String,
        lines: git::Diff,
    },
    TurnDiff {
        key: u64,
        turn: u64,
        file: usize,
    },
    Reverse {
        key: u64,
        turn: u64,
        edit: crate::workspace::Edit,
    },
    Auth {
        key: u64,
        method: AuthTerminal,
    },
    Link(String),
    RemoveHistory {
        workspace: PathBuf,
        agent: String,
        entry: Option<(String, String)>,
        provider: Option<u64>,
    },
    CodexInfo {
        title: &'static str,
        text: String,
    },
    CodexFeedback {
        key: u64,
        input: String,
        classification: &'static str,
        include_logs: bool,
    },
    SessionInfo(String),
    AgentReview {
        key: u64,
        branch: Option<String>,
    },
    RenameConversation {
        key: u64,
        name: String,
    },
    CodexGoal {
        key: u64,
        objective: String,
        status: Option<String>,
    },
}

pub struct Pending {
    pub key: u64,
    pub question: Question,
    pub form: BTreeMap<String, String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Sidebar {
    Files,
    Search,
    Git,
}

#[derive(Default)]
pub(crate) struct WorkspaceSearch {
    pub query: String,
    pub regex: bool,
    pub focus: bool,
    pub state: SearchState,
}

#[derive(Default)]
pub(crate) enum SearchState {
    #[default]
    Idle,
    Searching,
    Results(Vec<search::Hit>),
    Failed(String),
}

pub struct AgentOperation {
    pub id: String,
    pub downloaded: Arc<AtomicU64>,
    pub total: Option<u64>,
    pub cancel: CancellationToken,
    pub removing: bool,
    replacing: bool,
    connect_at: Option<u64>,
}

pub enum CodexAccount {
    Unchecked,
    Checking(u64),
    StartingSignIn(u64),
    Browser(u64, String),
    FinishingSignIn(u64),
    PreparingSignOut,
    SigningOut(u64),
    NeedsSignIn(Option<String>),
    Ready,
}

impl CodexAccount {
    fn connection(&self) -> Option<u64> {
        match self {
            Self::Checking(key)
            | Self::StartingSignIn(key)
            | Self::Browser(key, _)
            | Self::FinishingSignIn(key)
            | Self::SigningOut(key) => Some(*key),
            _ => None,
        }
    }
}

pub struct GitDiffTab {
    pub key: u64,
    pub path: PathBuf,
    pub staged: bool,
    pub result: Option<Result<git::FileDiff, String>>,
}

pub struct EditorChanges {
    pub path: PathBuf,
    pub marks: Vec<git::ChangeMark>,
    baseline: Option<Arc<git::EditorBaseline>>,
    request: Option<(u64, (u64, u64))>,
    edit_revision: u64,
    due: Instant,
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
    pub git_diffs: Vec<GitDiffTab>,
    pub selected_diff: Option<usize>,
    pub tabs: Vec<Terminal>,
    pub term: usize,
    pub focus_terminal: bool,
    pub git: git::Status,
    pub git_running: bool,
    pub(crate) saving: std::collections::HashSet<PathBuf>,
    deleting: Option<PathBuf>,
    pub editor_changes: Option<EditorChanges>,
    pub commit: String,
    pub agent: String,
    pub conversations: Vec<Conversation>,
    pub thread: Option<u64>,
    pub new_draft: Draft,
    pub(crate) history: History,
    pub questions: VecDeque<Pending>,
    pub history_open: bool,
    pub dialog: Option<Dialog>,
    pub status: String,
    pub detail: Option<String>,
    pub find: Option<(String, String)>,
    pub files: Option<search::FileIndex>,
    pub(crate) workspace_search: WorkspaceSearch,
    pub diagnostics: bool,
    pub metrics: Option<(Instant, diagnostics::Metrics, f64)>,
    pub focus_dialog: bool,
    pub focus_prompt: bool,
    pub open_model_picker: Option<u64>,
    pub manager: AgentManager,
    pub agent_operation: Option<AgentOperation>,
    pub agent_setup_error: Option<String>,
    pub agent_updates: BTreeMap<String, install::Release>,
    agent_update_prompt: bool,
    app_update_prompt: Option<Dialog>,
    pub codex_account: CodexAccount,
    pub codex_draft_settings: Option<CodexDraftSettings>,
    connect_after_folder: Option<String>,
    ctx: Gui,
    easter_egg: easter_egg::EasterEgg,
    pub runtime: Runtime,
    jobs: mpsc::Sender<(u64, Task)>,
    results: mpsc::Receiver<(u64, Task)>,
    generation: u64,
    serial: u64,
    search_id: u64,
    work_abort: CancellationToken,
    stop_search: CancellationToken,
    watcher: Option<crate::workspace::WorkspaceWatch>,
    git_due: Option<Instant>,
    pending_refresh: bool,
    refresh_running: bool,
    git_refresh_running: bool,
    git_revision: u64,
    save_due: Option<Instant>,
    changed_workspaces: Vec<PathBuf>,
    opened_workspaces: Vec<PathBuf>,
    preferences_watch: Option<Watch>,
    pub(crate) recovery: Option<Journal>,
    recovery_due: Option<Instant>,
    recovery_busy: bool,
    metrics_running: bool,
    auth_reconnect: Vec<(u64, Instant)>,
    file_scan: Option<CancellationToken>,
    refresh_paths: std::collections::HashSet<PathBuf>,
    pub close_ok: bool,
}

impl Ide {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> Result<Self> {
        let locations = Locations::discover()?;
        let (config, error) = match Config::load(&locations.config) {
            Ok(config) => (config, None),
            Err(error) => (Config::load(Path::new(""))?, Some(error.to_string())),
        };
        let mut prefs = Preferences::load(&locations.state).unwrap_or_default();
        prefs.terminal = prefs.terminal_on_startup;
        let history = History::load(&locations.state).unwrap_or_default();
        let ctx = cc.egui_ctx.clone();
        let preferences_watch = watch_preferences(&locations.state, ctx.clone()).ok();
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
            git_diffs: Vec::new(),
            selected_diff: None,
            tabs: Vec::new(),
            term: 0,
            focus_terminal: false,
            git: git::Status::default(),
            git_running: false,
            saving: Default::default(),
            deleting: None,
            commit: String::new(),
            agent: "codex".into(),
            conversations: Vec::new(),
            thread: None,
            new_draft: Draft::default(),
            history,
            questions: VecDeque::new(),
            history_open: false,
            dialog: None,
            status: "Ready".into(),
            detail: error,
            find: None,
            files: None,
            workspace_search: WorkspaceSearch::default(),
            diagnostics: false,
            metrics: None,
            focus_dialog: false,
            focus_prompt: false,
            open_model_picker: None,
            manager,
            agent_operation: None,
            agent_setup_error: None,
            agent_updates: BTreeMap::new(),
            agent_update_prompt: false,
            app_update_prompt: None,
            codex_account: CodexAccount::Unchecked,
            codex_draft_settings: None,
            connect_after_folder: None,
            ctx,
            easter_egg: easter_egg::EasterEgg::default(),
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
            git_revision: 0,
            editor_changes: None,
            save_due: None,
            changed_workspaces: Vec::new(),
            opened_workspaces: Vec::new(),
            preferences_watch,
            recovery: None,
            recovery_due: None,
            recovery_busy: false,
            metrics_running: false,
            auth_reconnect: Vec::new(),
            file_scan: None,
            refresh_paths: Default::default(),
            close_ok: false,
        };
        this.style();
        if let Some(root) = initial
            && let Err(error) = this.open_workspace(root)
        {
            this.fail(error);
        }
        if this.workspace.is_none() {
            this.start_default_terminal();
        }
        this.check_agent_updates();
        if this.prefs.check_for_app_updates {
            this.job(
                async { Task::AppUpdateChecked(updates::check().await.ok().flatten()) },
                true,
            );
        }
        Ok(this)
    }

    pub fn style(&self) {
        let mut visuals = if self.prefs.dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        };
        visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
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
        if self.git_running {
            self.fail("Wait for the Git operation to finish before switching workspaces");
            return;
        }
        if self.has_pending_work() {
            self.show_dialog(Dialog::Switch(path));
        } else {
            let result = self.open_workspace(path);
            self.report(result);
        }
    }

    pub fn has_pending_work(&self) -> bool {
        self.docs.iter().any(Document::dirty) || self.has_active_work()
    }

    pub(crate) fn has_active_work(&self) -> bool {
        self.file_busy() || self.git_running || self.conversations.iter().any(|thread| thread.busy)
    }

    pub fn trusted(&self) -> bool {
        self.workspace
            .as_ref()
            .is_some_and(|workspace| self.prefs.trusted.contains(&workspace.root))
    }

    fn apply_trust(&mut self, trusted: Vec<PathBuf>) {
        let previously_trusted = self.trusted();
        self.prefs.trusted = trusted;
        if previously_trusted && !self.trusted() {
            self.cache_open_conversations();
            self.manager.close_all();
            for thread in &mut self.conversations {
                thread.apply(Event::Disconnected(None));
            }
            self.auth_reconnect.clear();
            self.questions.clear();
            self.tabs.retain(|tab| tab.auth.is_none());
            self.term = self.term.min(self.tabs.len().saturating_sub(1));
            self.codex_account = CodexAccount::Unchecked;
            self.codex_draft_settings = None;
            self.status = "Workspace trust revoked".into();
        }
    }

    fn reload_shared_preferences(&mut self) -> Result<()> {
        let result = Preferences::load(&self.locations.state);
        match result {
            Ok(saved) => {
                self.prefs.terminal_on_startup = saved.terminal_on_startup;
                self.prefs.check_for_app_updates = saved.check_for_app_updates;
                self.apply_trust(saved.trusted);
                Ok(())
            }
            Err(error) => {
                self.apply_trust(Vec::new());
                Err(error.context("Could not read workspace trust"))
            }
        }
    }

    pub(crate) fn set_workspace_trust(&mut self, trusted: bool) -> Result<()> {
        let saved =
            Preferences::set_trust(&self.locations.state, &self.workspace()?.root, trusted)?;
        self.apply_trust(saved);
        if trusted {
            self.status = "Workspace trusted".into();
            if let Some(key) = self.thread {
                self.connect(key)?;
            }
        }
        Ok(())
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
        anyhow::ensure!(
            !self.git_running,
            "Wait for the Git operation to finish before switching workspaces"
        );
        anyhow::ensure!(!self.file_busy(), "Wait for the file operation to finish");
        self.flush_recovery()?;
        if self.workspace.is_some() {
            self.cache_open_conversations();
            self.history.save(&self.locations.state)?;
        }
        let recovery = Journal::open(&self.locations.state, &workspace);
        self.record_files();
        self.manager.close_all();
        self.codex_account = CodexAccount::Unchecked;
        self.codex_draft_settings = None;
        self.work_abort.cancel();
        self.stop_search.cancel();
        self.work_abort = CancellationToken::new();
        self.generation += 1;
        self.tabs.clear();
        self.watcher = None;
        self.conversations.clear();
        self.auth_reconnect.clear();
        self.thread = None;
        self.new_draft = Draft::default();
        self.open_model_picker = None;
        self.questions.clear();
        for doc in &self.docs {
            doc.forget_widget(&self.ctx);
        }
        self.docs.clear();
        self.selected = None;
        self.git_diffs.clear();
        self.selected_diff = None;
        self.git = git::Status::default();
        self.editor_changes = None;
        self.git_refresh_running = false;
        self.refresh_running = false;
        self.pending_refresh = false;
        self.tree = FileTree::default();
        self.selected_path = None;
        self.invalidate_files();
        self.file_scan = None;
        self.refresh_paths.clear();
        self.find = None;
        self.workspace_search = WorkspaceSearch::default();
        self.workspace_search.focus = self.sidebar == Sidebar::Search;
        self.workspace = Some(workspace.clone());
        self.status = format!("Opened {}", workspace.root.display());
        self.recovery_due = None;
        self.recovery_busy = false;
        self.recovery = match recovery {
            Ok(journal) => Some(journal),
            Err(error) => {
                self.fail(error.context("Could not read unsaved recovery copies"));
                None
            }
        };
        self.prefs.recent.retain(|path| path != &workspace.root);
        self.prefs.recent.insert(0, workspace.root.clone());
        self.prefs.recent.truncate(15);
        self.opened_workspaces
            .retain(|path| path != &workspace.root);
        self.opened_workspaces.push(workspace.root.clone());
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
        self.start_default_terminal();
        self.schedule_save();
        if self
            .recovery
            .as_ref()
            .is_some_and(|journal| !journal.pending.is_empty())
        {
            self.show_dialog(Dialog::Recover);
        }
        Ok(())
    }

    fn record_files(&mut self) {
        if let Some(workspace) = &self.workspace {
            let tabs = WorkspaceState {
                files: self.docs.iter().map(|doc| doc.path.clone()).collect(),
                active: self
                    .selected
                    .and_then(|index| self.docs.get(index))
                    .map(|doc| doc.path.clone()),
            };
            if self.prefs.workspaces.get(&workspace.root) != Some(&tabs) {
                self.prefs.workspaces.insert(workspace.root.clone(), tabs);
                if !self.changed_workspaces.contains(&workspace.root) {
                    self.changed_workspaces.push(workspace.root.clone());
                }
            }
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
        let preferences = self
            .prefs
            .save(
                &self.locations.state,
                &self.changed_workspaces,
                &self.opened_workspaces,
            )
            .map(|mut saved| {
                self.apply_trust(std::mem::take(&mut saved.trusted));
                saved.trusted = std::mem::take(&mut self.prefs.trusted);
                self.prefs = saved;
                self.changed_workspaces.clear();
                self.opened_workspaces.clear();
            });
        preferences.and(self.history.save(&self.locations.state))
    }

    pub fn remove_history(
        &mut self,
        workspace: &Path,
        agent: &str,
        id: Option<&str>,
    ) -> Result<()> {
        self.history
            .remove(&self.locations.state, workspace, agent, id)?;
        self.status = if id.is_some() {
            "Conversation removed from history"
        } else {
            "Conversation history cleared"
        }
        .into();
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
        self.select_doc(index);
        self.selected_path = Some(path);
        if let Some(line) = line {
            self.docs[index].goto_line(line);
        }
        Ok(())
    }

    pub fn select_doc(&mut self, index: usize) {
        if self.selected != Some(index) {
            self.release_large_highlighter();
        }
        self.selected = Some(index);
        self.selected_diff = None;
        self.schedule_save();
    }

    fn release_large_highlighter(&mut self) {
        if let Some(large) = self
            .selected
            .and_then(|index| self.docs.get_mut(index))
            .and_then(|doc| doc.large.as_mut())
        {
            large.syntax = None;
            large.syntax_checked = false;
        }
    }

    pub fn close_file(&mut self, index: usize, discard: bool) {
        if self.saving.contains(&self.docs[index].path) {
            self.fail("Wait for the file to finish saving");
            return;
        }
        if self.docs.get(index).is_some_and(Document::dirty) && !discard {
            self.show_dialog(Dialog::CloseFile(index));
            return;
        }
        let path = self.docs[index].path.clone();
        if let Err(error) = self.clear_recovery(&path) {
            self.fail(error);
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
        if self.selected.is_none() && self.selected_diff.is_none() && !self.git_diffs.is_empty() {
            self.selected_diff = Some(0);
        }
        self.schedule_save();
    }

    pub fn file_action(&mut self, path: &Path, to: Option<&Path>) -> Result<()> {
        let workspace = self.workspace()?.clone();
        anyhow::ensure!(!self.file_busy(), "Wait for the file operation to finish");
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
                let path = path.to_owned();
                self.deleting = Some(path.clone());
                self.job(
                    async move {
                        let target = path.clone();
                        let result = tokio::task::spawn_blocking(move || -> Result<()> {
                            if target.is_dir() {
                                workspace.directory(&target)?;
                                std::fs::remove_dir_all(&target)?;
                            } else {
                                workspace.remove_file(&target)?;
                            }
                            Ok(())
                        })
                        .await
                        .map_err(Into::into)
                        .and_then(|r| r);
                        Task::Deleted(path, result)
                    },
                    false,
                );
                return Ok(());
            }
        }
        self.tree.invalidate();
        self.invalidate_files();
        self.bump_git();
        Ok(())
    }

    pub fn show_dialog(&mut self, dialog: Dialog) {
        self.focus_dialog = true;
        self.dialog = Some(dialog);
    }

    pub(crate) fn set_app_update_checks(&mut self, enabled: bool) -> Result<()> {
        Preferences::set_check_for_app_updates(&self.locations.state, enabled)?;
        self.prefs.check_for_app_updates = enabled;
        Ok(())
    }

    pub(crate) fn install_app_update(&self, offer: updates::Offer) {
        let state = self.locations.state.clone();
        self.job(
            async move { Task::AppUpdateFinished(updates::install(offer, state).await) },
            true,
        );
    }

    pub fn quick(&mut self) {
        self.refresh_files();
        self.show_dialog(Dialog::Quick {
            query: String::new(),
        });
    }

    pub(crate) fn invalidate_files(&mut self) {
        self.files = None;
        if let Some(scan) = &self.file_scan {
            scan.cancel();
        }
    }

    pub fn refresh_files(&mut self) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        if self.files.is_some() || self.file_scan.is_some() {
            return;
        }
        let root = workspace.root.clone();
        let abort = self.work_abort.child_token();
        self.file_scan = Some(abort.clone());
        self.job(
            async move {
                Task::Files(
                    tokio::task::spawn_blocking(move || search::FileIndex::build(&root, &abort))
                        .await
                        .unwrap_or_default(),
                )
            },
            false,
        );
    }

    pub(crate) fn search_workspace(&mut self) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        self.stop_search.cancel();
        self.search_id += 1;
        if self.workspace_search.query.trim().is_empty() {
            self.workspace_search.state = SearchState::Idle;
            return;
        }
        self.workspace_search.state = SearchState::Searching;
        self.stop_search = self.work_abort.child_token();
        let query = self.workspace_search.query.clone();
        let regex = self.workspace_search.regex;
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

    fn bump_git(&mut self) {
        self.git_due = Some(Instant::now() + Duration::from_millis(180));
        self.ctx.request_repaint_after(Duration::from_millis(180));
    }

    fn refresh_editor_marks(&mut self, now: Instant) {
        let Some(doc) = self.selected.and_then(|index| self.docs.get(index)) else {
            return;
        };
        let Some(workspace) = self.workspace.as_ref().filter(|_| self.git.repository) else {
            return;
        };
        let Ok(relative) = workspace.relative(&doc.path) else {
            return;
        };
        let state = self.editor_changes.get_or_insert_with(|| EditorChanges {
            path: PathBuf::new(),
            marks: Vec::new(),
            baseline: None,
            request: None,
            edit_revision: doc.revision,
            due: now,
        });
        if state.path != doc.path {
            state.path.clone_from(&doc.path);
            state.marks.clear();
            state.baseline = None;
            state.request = None;
            state.edit_revision = doc.revision;
            state.due = now;
        }
        if state.edit_revision != doc.revision {
            state.edit_revision = doc.revision;
            state.due = now + Duration::from_millis(160);
        }
        let stamp = (self.git_revision, doc.revision);
        if state
            .request
            .is_some_and(|(_, requested)| requested == stamp)
        {
            return;
        }
        if now < state.due {
            self.ctx.request_repaint_after(state.due - now);
            return;
        }
        let baseline = state.baseline.clone();
        let reload = state
            .request
            .is_none_or(|(_, (git_revision, _))| git_revision != self.git_revision);
        let staged = self
            .git
            .changes
            .iter()
            .find(|change| change.path == doc.path)
            .map(|change| change.index);
        let path = relative.to_owned();
        let root = workspace.root.clone();
        let rope = doc.large.as_ref().map(|large| large.rope.clone());
        let text = if rope.is_none() {
            doc.text.clone()
        } else {
            String::new()
        };
        self.serial += 1;
        let id = self.serial;
        state.request = Some((id, stamp));
        if reload {
            state.baseline = None;
        }
        self.job(
            async move {
                let baseline = match baseline.filter(|_| !reload) {
                    Some(baseline) => baseline,
                    None => Arc::new(git::EditorBaseline::load(&root, &path, staged).await),
                };
                let marks = tokio::task::spawn_blocking({
                    let baseline = baseline.clone();
                    move || baseline.marks(&rope.map_or(text, |rope| rope.to_string()))
                })
                .await
                .unwrap_or_default();
                Task::EditorMarks(id, baseline, marks)
            },
            false,
        );
    }

    pub fn git_operation(&mut self, operation: git::Operation) {
        if self.git_running {
            return;
        }
        if let Err(error) = self.reload_shared_preferences() {
            self.fail(error);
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

    pub fn git_diff(&mut self, path: PathBuf, staged: bool, untracked: bool) {
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let index = self
            .git_diffs
            .iter()
            .position(|tab| tab.path == path && tab.staged == staged);
        let index = match index {
            Some(index) => {
                self.select_diff(index);
                if self.git_diffs[index].result.take().is_none() {
                    return;
                }
                index
            }
            None => {
                if self.git_diffs.len() >= MAX_TABS {
                    self.fail("Close a diff tab before opening another");
                    return;
                }
                let key = self.sequence();
                let index = self.git_diffs.len();
                self.git_diffs.push(GitDiffTab {
                    key,
                    path: path.clone(),
                    staged,
                    result: None,
                });
                self.select_diff(index);
                index
            }
        };
        let key = self.git_diffs[index].key;
        self.job(
            async move {
                Task::GitDiff(
                    key,
                    git::file_diff(&workspace, &path, staged, untracked).await,
                )
            },
            false,
        );
    }

    pub fn select_diff(&mut self, index: usize) {
        self.release_large_highlighter();
        self.selected = None;
        self.selected_diff = Some(index);
        self.ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
        });
    }

    pub fn close_diff(&mut self, index: usize) {
        self.git_diffs.remove(index);
        if let Some(selected) = self.selected_diff {
            self.selected_diff = if self.git_diffs.is_empty() {
                None
            } else if selected > index {
                Some(selected - 1)
            } else {
                Some(selected.min(self.git_diffs.len() - 1))
            };
            if self.selected_diff.is_none() && !self.docs.is_empty() {
                self.select_doc(self.docs.len() - 1);
            }
        }
    }

    pub fn new_terminal(&mut self) -> Result<()> {
        self.open_terminal(true)
    }

    fn start_default_terminal(&mut self) {
        if self.prefs.terminal_on_startup && self.prefs.terminal {
            let result = self.open_terminal(false);
            self.report(result);
        }
    }

    fn open_terminal(&mut self, focus: bool) -> Result<()> {
        if self.tabs.len() >= MAX_TERMINALS {
            bail!("Close a terminal tab before opening another");
        }
        let root = if let Some(workspace) = &self.workspace {
            workspace.root.clone()
        } else if let Some(dirs) =
            directories::BaseDirs::new().filter(|dirs| dirs.home_dir().is_dir())
        {
            dirs.home_dir().to_owned()
        } else {
            std::env::current_dir().context("Could not find a directory for the terminal")?
        };
        let serial = self.sequence() as usize;
        let mut terminal = Terminal::shell(serial, &self.ctx, &root, &self.config.shell())?;
        terminal.label = format!("Shell {}", self.tabs.len() + 1);
        self.tabs.push(terminal);
        self.term = self.tabs.len() - 1;
        self.prefs.terminal = true;
        self.focus_terminal = focus;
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

    pub fn codex_native(&self) -> bool {
        let root = self
            .workspace
            .as_ref()
            .map_or(Path::new("/"), |ws| &ws.root);
        self.agent == "codex"
            && install::resolve(&self.config, &self.locations, "codex", root, None)
                .is_ok_and(|(_, native)| native)
    }

    pub fn codex_account_needed(&self) -> bool {
        !matches!(self.codex_account, CodexAccount::Ready) && self.codex_native()
    }

    pub fn check_codex_account(&mut self, sign_in: bool) {
        if self.codex_account.connection().is_some() {
            return;
        }
        let mode = if sign_in {
            CodexMode::SignIn
        } else {
            CodexMode::CheckAccount
        };
        let result = self.start_codex_account(mode);
        self.codex_account = match result {
            Ok(key) if sign_in => CodexAccount::StartingSignIn(key),
            Ok(key) => CodexAccount::Checking(key),
            Err(error) => CodexAccount::NeedsSignIn(Some(error.to_string())),
        };
    }

    fn start_codex_account(&mut self, mode: CodexMode) -> Result<u64> {
        self.reload_shared_preferences()?;
        let workspace = if self.trusted() {
            self.workspace()?.clone()
        } else {
            // Account-only requests do not need to enter an untrusted workspace.
            std::fs::create_dir_all(&self.locations.state)?;
            Workspace::open(&self.locations.state)?
        };
        let (spec, native) = install::resolve(
            &self.config,
            &self.locations,
            "codex",
            &workspace.root,
            None,
        )?;
        anyhow::ensure!(native, "Native Codex is unavailable");
        let lease = install::launch_lease(&self.locations, &spec)?;
        let key = self.sequence();
        self.manager.start_codex_account(
            key,
            Launch {
                spec,
                workspace,
                restore: None,
                idle: None,
                terminal_auth: false,
            },
            mode,
            lease,
        )?;
        Ok(key)
    }

    pub fn sign_out_codex(&mut self) -> Result<()> {
        anyhow::ensure!(
            matches!(self.codex_account, CodexAccount::Ready),
            "Codex is not signed in"
        );
        anyhow::ensure!(
            !self
                .conversations
                .iter()
                .any(|thread| thread.native_codex && thread.busy),
            "Stop the active Codex turn before signing out"
        );
        for thread in self
            .conversations
            .iter_mut()
            .filter(|thread| thread.native_codex)
        {
            thread.send_when_ready = false;
            self.manager.close(thread.key);
        }
        self.codex_account = CodexAccount::PreparingSignOut;
        self.advance_codex_sign_out();
        Ok(())
    }

    fn advance_codex_sign_out(&mut self) {
        if !matches!(self.codex_account, CodexAccount::PreparingSignOut) {
            return;
        }
        if self
            .conversations
            .iter()
            .any(|thread| thread.native_codex && self.manager.connection_running(thread.key))
        {
            self.ctx.request_repaint_after(Duration::from_millis(30));
            return;
        }
        match self.start_codex_account(CodexMode::SignOut) {
            Ok(key) => self.codex_account = CodexAccount::SigningOut(key),
            Err(error) => {
                self.codex_account = CodexAccount::Ready;
                self.fail(error);
            }
        }
    }

    pub fn cancel_codex_sign_in(&mut self) {
        if let Some(key) = self.codex_account.connection() {
            self.manager.close(key);
        }
        self.codex_account = CodexAccount::NeedsSignIn(None);
        self.status = "Codex sign-in canceled".into();
    }

    pub fn new_conversation(&mut self, entry: Option<HistoryItem>) -> Result<()> {
        self.open_conversation(entry, false)
    }

    pub fn send_new_conversation(&mut self) -> Result<()> {
        anyhow::ensure!(
            self.new_draft.pending_images == 0,
            "Wait for the image to finish processing"
        );
        validate_draft(&self.new_draft)?;
        self.open_conversation(None, true)
    }

    fn open_conversation(&mut self, entry: Option<HistoryItem>, send_draft: bool) -> Result<()> {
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
        let mut conversation = Conversation::new(key, profile.clone(), entry.as_ref());
        self.restore_chat_images(&mut conversation);
        if entry.is_none() {
            conversation.draft.ide_context = self.new_draft.ide_context;
            if profile == "codex"
                && let Some(settings) = &self.codex_draft_settings
            {
                conversation.initial_codex_settings = settings.initial_values();
            }
        }
        if send_draft {
            conversation.draft = std::mem::take(&mut self.new_draft);
            conversation.send_when_ready = true;
        }
        self.history_open = false;
        self.thread = Some(key);
        self.agent = profile;
        self.conversations.push(conversation);
        if entry.as_ref().is_none_or(|entry| entry.resumable)
            && let Err(error) = self.connect(key)
        {
            if let Some(index) = self.thread_index(key) {
                self.conversations[index].send_when_ready = false;
                self.conversations[index].error = Some(error.to_string());
            }
            return Err(error);
        }
        Ok(())
    }

    pub fn connect(&mut self, key: u64) -> Result<()> {
        self.reload_shared_preferences()?;
        if !self.trusted() {
            self.show_dialog(Dialog::Trust);
            return Ok(());
        }
        let workspace = self.workspace()?.clone();
        let index = self.thread_index(key).context("Conversation was closed")?;
        let thread = &self.conversations[index];
        let profile = thread.profile.clone();
        let native = thread.session.as_ref().map(|_| thread.native_codex);
        if self
            .agent_operation
            .as_ref()
            .is_some_and(|operation| operation.id == profile)
        {
            bail!("Wait for agent setup to finish");
        }
        let (spec, native) = match install::resolve(
            &self.config,
            &self.locations,
            &profile,
            &workspace.root,
            native,
        ) {
            Ok(resolved) => resolved,
            Err(error) => {
                if install::for_profile(&self.config, &profile).is_some_and(|package| {
                    native != Some(false)
                        || package.needs_runtime(&install::managed_root(&self.locations))
                }) {
                    self.show_dialog(Dialog::InstallAgent(profile));
                } else {
                    self.conversations[index].error = Some(error.to_string());
                    return Err(error);
                }
                return Ok(());
            }
        };
        let terminal_auth = cfg!(unix) && !native && safe_auth_target(&spec.executable);
        let lease = install::launch_lease(&self.locations, &spec)?;
        let thread = &mut self.conversations[index];
        let idle = (self.config.idle_agent_minutes > 0).then(|| {
            Duration::from_secs(
                self.config
                    .idle_agent_minutes
                    .saturating_mul(60)
                    .min(365 * 86400),
            )
        });
        let launch = Launch {
            spec,
            workspace,
            restore: thread.session.clone(),
            idle,
            terminal_auth,
        };
        let result = if native {
            self.manager.start_codex_conversation(
                key,
                launch,
                thread.initial_codex_settings.clone(),
                lease,
            )
        } else {
            self.manager.start_backend(key, launch, false, lease)
        };
        if result.is_ok() {
            thread.native_codex = native;
            thread.error = None;
            thread.online = true;
        }
        result
    }

    pub fn start_managed_agent(&mut self, profile: String) -> Result<()> {
        self.agent.clone_from(&profile);
        self.history_open = false;
        self.prefs.assistant = true;
        if self.codex_account_needed() {
            self.thread = self
                .conversations
                .iter()
                .rev()
                .find(|thread| thread.native_codex)
                .map(|thread| thread.key);
            return Ok(());
        }
        if self.workspace.is_none() {
            self.connect_after_folder = Some(profile);
            self.choose_folder();
            return Ok(());
        }
        if let Some(key) = self
            .conversations
            .iter()
            .rev()
            .find(|thread| thread.profile == profile && (thread.online || thread.session.is_none()))
            .map(|thread| thread.key)
        {
            self.thread = Some(key);
            if self
                .thread_index(key)
                .is_some_and(|index| self.conversations[index].online)
            {
                return Ok(());
            }
            return self.connect(key);
        }
        self.new_conversation(None)
    }

    fn check_agent_updates(&self) {
        let root = install::managed_root(&self.locations);
        let installed: Vec<_> = self
            .config
            .agents
            .iter()
            .filter_map(|spec| {
                let package = install::for_profile(&self.config, &spec.id)?;
                Some((package, package.installed(&root)?.version))
            })
            .collect();
        if !installed.is_empty() {
            self.job(
                async move {
                    Task::AgentUpdates(
                        install::updates::check(&root, installed, CancellationToken::new()).await,
                    )
                },
                true,
            );
        }
    }

    pub fn agent_release(&self, id: &str, installed: Option<&str>) -> Option<install::Release> {
        let package = install::for_profile(&self.config, id)?;
        let Some(installed) = installed else {
            return Some(package.release());
        };
        let root = install::managed_root(&self.locations);
        if let Some(release) = self.agent_updates.get(id)
            && release.applies_to(&root, installed)
        {
            return Some(release.clone());
        }
        package.catalog_update(&root, installed)
    }

    pub fn change_managed_agent(&mut self, id: &str, remove: bool) -> Result<()> {
        if self.agent_operation.is_some() {
            bail!("Another agent setup is in progress");
        }
        if self.manager.profile_running(id) {
            bail!("Disconnect this agent before changing its installation");
        }
        let package = install::for_profile(&self.config, id)
            .context("Managed installation is unavailable for this agent")?;
        let root = install::managed_root(&self.locations);
        let installed = package.installed(&root).map(|record| record.version);
        let release = if remove {
            None
        } else {
            Some(
                self.agent_release(id, installed.as_deref())
                    .context("This agent is already up to date")?,
            )
        };
        let downloaded = Arc::new(AtomicU64::new(0));
        let total = release
            .as_ref()
            .and_then(|release| release.download_size(&root));
        let reconnect = !remove
            && (installed.is_none()
                || (package.needs_runtime(&root)
                    && self
                        .thread
                        .and_then(|key| self.thread_index(key))
                        .is_some_and(|index| self.conversations[index].profile == id)));
        let cancel = CancellationToken::new();
        self.agent_setup_error = None;
        self.agent_operation = Some(AgentOperation {
            id: id.into(),
            downloaded: downloaded.clone(),
            total,
            cancel: cancel.clone(),
            removing: remove,
            replacing: installed.is_some(),
            connect_at: reconnect.then_some(self.generation),
        });
        let ctx = self.ctx.clone();
        self.job(
            async move {
                if let Some(release) = release {
                    Task::AgentChange(
                        install::install(
                            &root,
                            &release,
                            installed.as_deref(),
                            cancel,
                            move |bytes, _| {
                                downloaded.store(bytes, Ordering::Relaxed);
                                ctx.request_repaint();
                            },
                        )
                        .await,
                    )
                } else {
                    Task::AgentChange(
                        tokio::task::spawn_blocking(move || install::remove(&root, package))
                            .await
                            .map_err(Into::into)
                            .and_then(|result| result),
                    )
                }
            },
            true,
        );
        Ok(())
    }

    pub fn authenticate_agent(&mut self, key: u64, method: String) {
        match self.manager.send(key, Command::Authenticate(method)) {
            Ok(()) => {
                if let Some(index) = self.thread_index(key) {
                    let thread = &mut self.conversations[index];
                    thread.signing_in = true;
                    thread.error = None;
                }
            }
            Err(error) => self.fail(error),
        }
    }

    pub fn sign_out_agent(&mut self, key: u64) -> Result<()> {
        let index = self.thread_index(key).context("Conversation was closed")?;
        let thread = &self.conversations[index];
        anyhow::ensure!(
            thread.online
                && !thread.signing_out
                && thread.capabilities.as_ref().is_some_and(|caps| caps.logout),
            "This agent does not offer sign-out here"
        );
        anyhow::ensure!(
            !self
                .conversations
                .iter()
                .any(|other| other.profile == thread.profile
                    && (other.busy || other.signing_in || other.send_when_ready)),
            "Finish the active conversation or sign-in before signing out"
        );
        self.manager.send(key, Command::SignOut)?;
        self.conversations[index].signing_out = true;
        Ok(())
    }

    pub fn cancel_agent_sign_in(&mut self, key: u64) {
        self.tabs.retain(|tab| tab.auth != Some(key));
        self.term = self.term.min(self.tabs.len().saturating_sub(1));
        self.auth_reconnect.retain(|(thread, _)| *thread != key);
        self.manager.close(key);
        if let Some(index) = self.thread_index(key) {
            let thread = &mut self.conversations[index];
            thread.signing_in = false;
            thread.send_when_ready = false;
        }
    }

    pub fn close_conversation(&mut self, key: u64) {
        let Some(index) = self.thread_index(key) else {
            return;
        };
        if self.conversations[index].busy {
            self.fail("Stop the active turn before closing this conversation");
            return;
        }
        self.cache_thread(index, TitleUpdate::Fallback, false);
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
        let profile = &self.conversations[index].profile;
        let (spec, _) = install::resolve(
            &self.config,
            &self.locations,
            profile,
            &self.workspace()?.root,
            None,
        )?;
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
        self.conversations[index].signing_in = true;
        self.conversations[index].error = None;
        self.term = self.tabs.len() - 1;
        self.focus_terminal = true;
        self.prefs.terminal = true;
        Ok(())
    }

    pub fn draft_mut(&mut self, key: Option<u64>) -> Result<&mut Draft> {
        match key {
            Some(key) => {
                let index = self.thread_index(key).context("Conversation was closed")?;
                Ok(&mut self.conversations[index].draft)
            }
            None => Ok(&mut self.new_draft),
        }
    }

    pub fn attach_editor(&mut self, key: Option<u64>, selection: bool) -> Result<()> {
        let doc = self
            .selected
            .and_then(|index| self.docs.get(index))
            .context("Open a file in the editor")?;
        self.workspace()?.agent_path(&doc.path, false)?;
        let text = if selection {
            doc.selected().context("Select editor text first")?
        } else {
            anyhow::ensure!(doc.large.is_none(), "This file is too large to attach");
            doc.content().into_owned()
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
        add_attachment(self.draft_mut(key)?, Attachment::Text { label, path, text })
    }

    pub fn attach_file(&mut self, key: Option<u64>, path: &Path) -> Result<()> {
        let workspace = self.workspace()?;
        workspace.agent_path(path, false)?;
        let text = workspace.read(path, ATTACH_LIMIT)?;
        let label = workspace.relative(path)?.display().to_string();
        add_attachment(
            self.draft_mut(key)?,
            Attachment::Text {
                label,
                path: Some(path.into()),
                text,
            },
        )
    }

    pub fn submit(&mut self, key: u64) -> Result<()> {
        self.reload_shared_preferences()?;
        anyhow::ensure!(
            self.trusted(),
            "Trust this workspace before sending a prompt"
        );
        let index = self.thread_index(key).context("Choose a conversation")?;
        if self.handle_editor_command(Some(key))? {
            return Ok(());
        }
        let thread = &self.conversations[index];
        let during_turn = thread.native_codex
            && slash_command(&thread.draft.prompt)
                .is_some_and(|(command, _)| allowed_during_turn(command));
        if !thread.ready || (thread.busy && !during_turn) {
            bail!("Wait until the agent is ready");
        }
        if self.conversations[index].native_codex
            && let Some((command, argument)) =
                slash_command(&self.conversations[index].draft.prompt)
        {
            if matches!(command, "model" | "reasoning") && argument.is_empty() {
                self.conversations[index].draft.prompt.clear();
                self.open_model_picker = Some(key);
                return Ok(());
            }
            if command == "review" && argument.is_empty() {
                self.conversations[index].draft.prompt.clear();
                self.show_dialog(Dialog::AgentReview { key, branch: None });
                return Ok(());
            }
            if command == "rename" && argument.is_empty() {
                let name = self.conversations[index].title.clone();
                self.conversations[index].draft.prompt.clear();
                self.show_dialog(Dialog::RenameConversation { key, name });
                return Ok(());
            }
            if command == "fork" && self.conversations.len() >= MAX_THREADS {
                bail!("Close a conversation tab before branching this chat");
            }
            if command == "feedback" {
                anyhow::ensure!(
                    argument.chars().count() <= 2000,
                    "Feedback is limited to 2,000 characters"
                );
                let input = argument.to_owned();
                self.conversations[index].draft.prompt.clear();
                self.show_dialog(Dialog::CodexFeedback {
                    key,
                    input,
                    classification: "other",
                    include_logs: false,
                });
                return Ok(());
            }
        }
        let thread = &self.conversations[index];
        anyhow::ensure!(
            thread.draft.pending_images == 0,
            "Wait for the image to finish processing"
        );
        validate_draft(&thread.draft)?;
        let sends_attachments = !thread.native_codex
            || slash_command(&thread.draft.prompt).is_none_or(|(command, argument)| {
                command == "init"
                    || (command == "plan"
                        && !matches!(argument.to_ascii_lowercase().as_str(), "" | "on" | "off"))
            });
        if sends_attachments && !thread.native_codex {
            let bytes: usize = thread
                .draft
                .attachments
                .iter()
                .map(|a| match a {
                    Attachment::Image { data, .. } => data.len(),
                    _ => 0,
                })
                .sum();
            anyhow::ensure!(
                bytes == 0 || thread.capabilities.as_ref().is_some_and(|caps| caps.image),
                "This agent does not accept images"
            );
            anyhow::ensure!(
                bytes <= 2 * 1024 * 1024,
                "ACP image attachments must total at most 2 MiB"
            );
        }
        let mut attachments = if sends_attachments {
            thread.draft.attachments.clone()
        } else {
            Vec::new()
        };
        if sends_attachments
            && thread.draft.ide_context
            && let Some(context) = self.editor_context_attachment()
        {
            attachments.push(context);
        }
        let text = thread.draft.prompt.trim().into();
        let command = if during_turn {
            Command::CodexCommand(text)
        } else {
            Command::Prompt { text, attachments }
        };
        self.manager.send(key, command)?;
        let thread = &mut self.conversations[index];
        thread.draft.prompt.clear();
        if sends_attachments {
            let timestamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            thread.pending_prompt_images = thread
                .draft
                .attachments
                .drain(..)
                .zip(thread.draft.previews.drain(..))
                .filter_map(|(attachment, (serial, thumbnail))| match attachment {
                    Attachment::Image { label, data, .. } => Some(SentImage {
                        stored: StoredImage {
                            id: format!("{timestamp}-{}-{serial}", std::process::id()),
                            label,
                            data: data.into(),
                        },
                        thumbnail,
                    }),
                    Attachment::Text { .. } => None,
                })
                .collect();
        }
        thread.busy = true;
        thread.error = None;
        Ok(())
    }

    pub(crate) fn handle_editor_command(&mut self, key: Option<u64>) -> Result<bool> {
        if !self.draft_mut(key)?.prompt.trim_start().starts_with('/') {
            return Ok(false);
        }
        let text = self.draft_mut(key)?.prompt.clone();
        let Some((name, argument)) = split_command(&text) else {
            return Ok(false);
        };
        let name = name.to_ascii_lowercase();
        let thread = key
            .and_then(|key| self.thread_index(key))
            .map(|index| &self.conversations[index]);
        let native = thread.map_or_else(|| self.codex_native(), |thread| thread.native_codex);
        let profile = thread.map_or(self.agent.as_str(), |thread| thread.profile.as_str());
        let Some(name) = (if native {
            Some(name.as_str())
        } else {
            resolve_editor_command(profile, thread.map_or(&[], |thread| &thread.slash), &name)
        }) else {
            return Ok(false);
        };
        if name == "ide-context" {
            let draft = self.draft_mut(key)?;
            draft.ide_context = match argument.to_ascii_lowercase().as_str() {
                "" => !draft.ide_context,
                "on" => true,
                "off" => false,
                _ => bail!("Use /ide-context, /ide-context on, or /ide-context off"),
            };
            self.status = if draft.ide_context {
                "IDE context on"
            } else {
                "IDE context off"
            }
            .into();
        } else if native
            || !editor_command(
                name,
                AvailableCommands {
                    ready: thread.is_some_and(|thread| thread.ready),
                    fork: thread
                        .and_then(|thread| thread.capabilities.as_ref())
                        .is_some_and(|caps| caps.fork),
                },
                thread.map_or(&[], |thread| &thread.settings),
            )
        {
            return Ok(false);
        } else if name == "status" {
            anyhow::ensure!(argument.is_empty(), "Use /status without arguments");
            let info = self.session_info(thread);
            self.show_dialog(Dialog::SessionInfo(info));
        } else {
            let thread = thread.context("Start a conversation first")?;
            anyhow::ensure!(!thread.busy, "Wait for the current turn to finish");
            let key = thread.key;
            match name {
                "rename" if argument.is_empty() => {
                    self.show_dialog(Dialog::RenameConversation {
                        key,
                        name: thread.title.clone(),
                    });
                }
                "rename" => self.rename_conversation(key, argument)?,
                "review" if argument.is_empty() => {
                    self.show_dialog(Dialog::AgentReview { key, branch: None });
                }
                "review" => self.review_agent_changes(key, Some(argument))?,
                "fork" => {
                    anyhow::ensure!(argument.is_empty(), "Use /fork without arguments");
                    anyhow::ensure!(
                        self.conversations.len() < MAX_THREADS,
                        "Close a conversation tab before branching this chat"
                    );
                    let index = self.thread_index(key).context("Conversation closed")?;
                    self.manager.send(key, Command::Fork)?;
                    self.conversations[index].busy = true;
                }
                _ => {
                    let setting =
                        model_setting(&thread.settings, name).context("Setting unavailable")?;
                    if argument.is_empty() && name == "fast" && setting.current.is_boolean() {
                        self.manager.send(
                            key,
                            Command::Setting {
                                id: setting.id.clone(),
                                value: serde_json::Value::Bool(setting.current != true),
                            },
                        )?;
                    } else if argument.is_empty() {
                        self.open_model_picker = Some(key);
                    } else {
                        let choice = setting
                            .choices
                            .iter()
                            .find(|choice| {
                                choice.label.eq_ignore_ascii_case(argument)
                                    || choice
                                        .value
                                        .as_str()
                                        .is_some_and(|value| value.eq_ignore_ascii_case(argument))
                            })
                            .context("Choose an option offered by this agent")?;
                        self.manager.send(
                            key,
                            Command::Setting {
                                id: setting.id.clone(),
                                value: choice.value.clone(),
                            },
                        )?;
                    }
                }
            }
        }
        self.draft_mut(key)?.prompt.clear();
        Ok(true)
    }

    fn session_info(&self, thread: Option<&Conversation>) -> String {
        use std::fmt::Write as _;
        let profile = thread.map_or(self.agent.as_str(), |thread| thread.profile.as_str());
        let name = self
            .config
            .agents
            .iter()
            .find(|spec| spec.id == profile)
            .map_or(profile, |spec| spec.name.as_str());
        let mut info = name.to_owned();
        if let Some(workspace) = &self.workspace {
            let _ = write!(info, "\nWorkspace · {}", workspace.root.display());
        }
        if let Some(thread) = thread {
            let connection = if thread.ready {
                "Ready"
            } else if thread.auth_required {
                "Sign-in required"
            } else if thread.online {
                "Connecting"
            } else {
                "Disconnected"
            };
            let _ = write!(info, "\nConnection · {connection}");
            if let Some(id) = &thread.session {
                let _ = write!(info, "\nSession · {id}");
            }
            for setting in thread.settings.iter().filter(|setting| {
                matches!(
                    setting.category.as_str(),
                    "model" | "mode" | "thought_level" | "speed"
                )
            }) {
                if let Some(choice) = setting
                    .choices
                    .iter()
                    .find(|choice| choice.value == setting.current)
                {
                    let _ = write!(info, "\n{} · {}", setting.label, choice.label);
                }
            }
            if let Some(usage) = &thread.usage {
                let _ = write!(info, "\nContext · {} / {} tokens", usage.used, usage.size);
                if let Some((cost, unit)) = &usage.cost {
                    let _ = write!(info, "\nSession cost · {cost} {unit}");
                }
            }
        }
        info
    }

    pub fn rename_conversation(&mut self, key: u64, name: &str) -> Result<()> {
        let index = self.thread_index(key).context("Conversation was closed")?;
        if self.conversations[index].native_codex {
            return self.run_codex_command(key, format!("/rename {name}"));
        }
        self.conversations[index].title = crate::agents::session::conversation_title(name);
        self.conversations[index].local_title = true;
        self.cache_thread(index, TitleUpdate::Explicit, false);
        Ok(())
    }

    pub fn review_agent_changes(&mut self, key: u64, branch: Option<&str>) -> Result<()> {
        let index = self.thread_index(key).context("Conversation was closed")?;
        if self.conversations[index].native_codex {
            let command = branch.map_or_else(|| "/review".into(), |name| format!("/review {name}"));
            return self.run_codex_command(key, command);
        }
        let workspace = self.workspace()?.clone();
        let branch = branch.map(str::to_owned);
        self.job(
            async move { Task::AgentReview(key, git::review_diff(workspace, branch.as_deref()).await) },
            false,
        );
        Ok(())
    }

    pub fn run_codex_command(&mut self, key: u64, text: String) -> Result<()> {
        let index = self.thread_index(key).context("Conversation was closed")?;
        let thread = &mut self.conversations[index];
        let during_turn =
            slash_command(&text).is_some_and(|(command, _)| allowed_during_turn(command));
        anyhow::ensure!(
            thread.native_codex && thread.ready && (!thread.busy || during_turn),
            "Wait until Codex is ready"
        );
        validate_prompt(&text)?;
        let command = if during_turn {
            Command::CodexCommand(text)
        } else {
            Command::Prompt {
                text,
                attachments: Vec::new(),
            }
        };
        self.manager.send(key, command)?;
        thread.error = None;
        thread.busy = true;
        Ok(())
    }

    fn editor_context_attachment(&self) -> Option<Attachment> {
        use std::fmt::Write as _;

        let workspace = self.workspace.as_ref()?;
        let mut text = String::new();
        for (index, doc) in self.docs.iter().enumerate() {
            if workspace.agent_path(&doc.path, false).is_err() {
                continue;
            }
            let Ok(path) = workspace.relative(&doc.path) else {
                continue;
            };
            let marker = if self.selected == Some(index) {
                "Active file"
            } else {
                "Open file"
            };
            let start = text.len();
            let _ = writeln!(text, "{marker} · {}", path.display());
            if text.len() > ATTACH_LIMIT {
                text.truncate(start);
                break;
            }
        }
        if text.is_empty() {
            return None;
        }
        if let Some(doc) = self.selected.and_then(|index| self.docs.get(index))
            && workspace.agent_path(&doc.path, false).is_ok()
            && let Some(selection) = doc.selected()
        {
            const HEADING: &str = "\nEditor selection:\n";
            let remaining = ATTACH_LIMIT.saturating_sub(text.len() + HEADING.len());
            let end = selection.floor_char_boundary(remaining.min(selection.len()));
            if end > 0 {
                text.push_str(HEADING);
                text.push_str(&selection[..end]);
            }
        }
        Some(Attachment::Text {
            label: "IDE context".into(),
            path: None,
            text,
        })
    }

    fn cache_open_conversations(&mut self) {
        for index in 0..self.conversations.len() {
            self.cache_thread(index, TitleUpdate::Fallback, false);
        }
    }

    fn cache_thread(&mut self, index: usize, title: TitleUpdate, refresh: bool) {
        let Some(workspace) = &self.workspace else {
            return;
        };
        let thread = &mut self.conversations[index];
        if !refresh && !thread.cache_messages && title == TitleUpdate::Fallback {
            return;
        }
        if thread.session.as_ref().is_some_and(|id| {
            self.history
                .was_removed(&workspace.root, &thread.profile, id)
        }) {
            return;
        }
        let previous = self.history.entries.iter().find(|entry| {
            Some(&entry.id) == thread.session.as_ref()
                && entry.workspace == workspace.root
                && entry.agent == thread.profile
        });
        if let Some(cache) =
            thread.metadata(workspace.root.clone(), previous, thread.cache_messages)
        {
            let origin = std::mem::take(&mut thread.cache_messages).then(|| {
                let stamp = HistoryItem::transcript_stamp(Some(&cache));
                std::mem::replace(&mut thread.cache_origin, stamp)
            });
            self.history.record(cache, title, origin, true);
            self.history.trim();
            self.schedule_save();
        }
    }

    fn apply_agent(&mut self, key: u64, event: Event) {
        if self.codex_account.connection() == Some(key) {
            match event {
                Event::CodexAccount(settings) => {
                    let ready = settings.is_some();
                    self.codex_draft_settings = settings;
                    if ready && matches!(self.codex_account, CodexAccount::FinishingSignIn(_)) {
                        self.status = "Codex signed in".into();
                        if self.agent == "codex" {
                            self.history_open = false;
                            if self.thread.is_some_and(|key| {
                                self.conversations.iter().any(|thread| {
                                    thread.key == key && thread.native_codex && !thread.online
                                })
                            }) {
                                self.thread = None;
                            }
                        }
                        if !self.ctx.input(|input| input.focused) {
                            self.ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                            self.ctx.send_viewport_cmd(
                                egui::ViewportCommand::RequestUserAttention(
                                    egui::UserAttentionType::Informational,
                                ),
                            );
                        }
                    }
                    if !ready && matches!(self.codex_account, CodexAccount::SigningOut(_)) {
                        self.status = "Signed out of Codex".into();
                    }
                    self.codex_account = if ready {
                        CodexAccount::Ready
                    } else {
                        CodexAccount::NeedsSignIn(None)
                    };
                }
                Event::OpenLogin(url)
                    if matches!(self.codex_account, CodexAccount::StartingSignIn(_)) =>
                {
                    self.open_browser(url.clone());
                    self.codex_account = CodexAccount::Browser(key, url);
                    self.status = "Waiting for Codex sign-in…".into();
                }
                Event::CodexFinishingSignIn
                    if matches!(self.codex_account, CodexAccount::Browser(..)) =>
                {
                    self.codex_account = CodexAccount::FinishingSignIn(key);
                    self.status = "Finishing Codex sign-in…".into();
                }
                Event::Error { message, .. } => {
                    if matches!(self.codex_account, CodexAccount::SigningOut(_)) {
                        self.codex_account = CodexAccount::Ready;
                        self.fail(message);
                    } else {
                        self.status = "Codex account setup failed".into();
                        self.codex_account = CodexAccount::NeedsSignIn(Some(message));
                    }
                }
                Event::Disconnected(_) => {
                    self.codex_account =
                        if matches!(self.codex_account, CodexAccount::SigningOut(_)) {
                            CodexAccount::Ready
                        } else {
                            CodexAccount::NeedsSignIn(None)
                        };
                }
                _ => {}
            }
            return;
        }
        let Some(index) = self.thread_index(key).filter(|_| self.trusted()) else {
            return;
        };
        if self.conversations[index].native_codex {
            match &event {
                Event::Ready { .. }
                    if !matches!(
                        self.codex_account,
                        CodexAccount::PreparingSignOut | CodexAccount::SigningOut(_)
                    ) =>
                {
                    self.codex_account = CodexAccount::Ready
                }
                Event::Error {
                    auth_required: true,
                    ..
                } => {
                    if self.codex_account.connection().is_none()
                        && !matches!(self.codex_account, CodexAccount::PreparingSignOut)
                    {
                        self.codex_account = CodexAccount::NeedsSignIn(None);
                    }
                    self.manager.close(key);
                }
                _ => {}
            }
        }
        match event {
            Event::AgentSignedOut => {
                let profile = self.conversations[index].profile.clone();
                for thread in self
                    .conversations
                    .iter_mut()
                    .filter(|thread| !thread.native_codex && thread.profile == profile)
                {
                    self.manager.close(thread.key);
                    thread.apply(Event::Disconnected(None));
                    thread.apply(Event::SignInRequired);
                }
                self.status = format!("Signed out of {}", profile);
            }
            Event::Notice(text) => self.status = text,
            Event::CodexGoal { objective, status } => {
                self.conversations[index].busy = self.conversations[index].transcript.active;
                if self.thread == Some(key) && self.dialog.is_none() {
                    self.show_dialog(Dialog::CodexGoal {
                        key,
                        objective,
                        status,
                    });
                }
            }
            Event::CodexCommandFinished { title, text } => {
                self.conversations[index].busy = self.conversations[index].transcript.active;
                if let Some(title) = title {
                    if self.thread == Some(key) && self.dialog.is_none() {
                        self.show_dialog(Dialog::CodexInfo { title, text });
                    }
                } else {
                    self.status = text;
                }
            }
            Event::AgentFork(entry) => {
                self.conversations[index].busy = false;
                self.history.record(
                    entry.clone(),
                    TitleUpdate::Provider,
                    Some(HistoryItem::transcript_stamp(None)),
                    true,
                );
                self.history.trim();
                self.schedule_save();
                if self.thread == Some(key) {
                    let result = self.new_conversation(Some(entry));
                    if result.is_ok() {
                        self.focus_prompt = true;
                    }
                    self.report(result);
                }
            }
            Event::OpenLogin(url) => {
                if self.trusted() && self.conversations[index].signing_in {
                    self.open_browser(url);
                }
            }
            Event::Question(question) => {
                self.questions.push_back(Pending {
                    key,
                    question,
                    form: BTreeMap::new(),
                });
            }
            Event::History { items, next, named } => {
                for item in items {
                    let has_name = named.contains(&item.id);
                    if let Some(entry) = self.history.merge_listed(item, has_name)
                        && has_name
                        && let Some(open) = self.conversations.iter_mut().find(|thread| {
                            thread.profile == entry.agent
                                && thread.session.as_ref() == Some(&entry.id)
                        })
                        && !open.local_title
                    {
                        open.title.clone_from(&entry.title);
                    }
                }
                self.history.trim();
                self.schedule_save();
                self.conversations[index].history_cursor = next;
            }
            Event::Deleted(id) => {
                if let Some(workspace) = &self.workspace {
                    let result = self.history.remove(
                        &self.locations.state,
                        &workspace.root,
                        &self.conversations[index].profile,
                        Some(&id),
                    );
                    self.report(result);
                }
            }
            event => {
                let ready = matches!(event, Event::Ready { .. });
                let finished_sign_in = ready
                    && (self.conversations[index].auth_required
                        || self.conversations[index].signing_in);
                let cache = matches!(
                    event,
                    Event::Ready { .. }
                        | Event::PromptFinished(_)
                        | Event::Disconnected(_)
                        | Event::Update(Update::Title(_))
                );
                let title = if matches!(&event, Event::Update(Update::Title(title)) if !title.trim().is_empty())
                {
                    TitleUpdate::Provider
                } else {
                    TitleUpdate::Fallback
                };
                if matches!(event, Event::Wrote(_) | Event::PromptFinished(_)) {
                    self.bump_git();
                }
                if matches!(event, Event::Disconnected(_) | Event::PromptFinished(_)) {
                    self.questions.retain(|question| question.key != key);
                }
                if matches!(event, Event::PromptFinished(_))
                    && !self.conversations[index].native_codex
                    && let Some(workspace) = self.workspace.clone()
                    && let Some(session) = self.conversations[index].session.clone()
                {
                    let thread = &self.conversations[index];
                    let turn = thread.transcript.turn;
                    let edits = thread.reported_edits(&workspace);
                    if !edits.is_empty() {
                        self.job(
                            async move {
                                let files = tokio::task::spawn_blocking(move || {
                                    edits
                                        .into_iter()
                                        .filter_map(|edit| edit.verify(&workspace))
                                        .collect()
                                })
                                .await
                                .unwrap_or_default();
                                Task::AgentChanges {
                                    key,
                                    session,
                                    turn,
                                    files,
                                }
                            },
                            false,
                        );
                    }
                }
                self.conversations[index].apply(event);
                if finished_sign_in && self.thread == Some(key) {
                    self.focus_prompt = true;
                }
                if ready && std::mem::take(&mut self.conversations[index].send_when_ready) {
                    let result = self.submit(key);
                    if let Err(error) = &result {
                        self.conversations[index].error = Some(error.to_string());
                    }
                    self.report(result);
                }
                if cache {
                    self.cache_thread(index, title, ready);
                }
            }
        }
    }

    fn apply_job(&mut self, task: Task) {
        match task {
            Task::AppUpdateChecked(offer) => {
                if self.prefs.check_for_app_updates {
                    self.app_update_prompt = offer.map(Dialog::AppUpdate);
                }
            }
            Task::AppUpdateFinished(result) => {
                if matches!(self.dialog, Some(Dialog::AppUpdating)) {
                    self.dialog = None;
                }
                self.app_update_prompt = Some(Dialog::AppUpdateFinished(result));
            }
            Task::AgentUpdates(releases) => {
                let root = install::managed_root(&self.locations);
                for release in releases {
                    if release
                        .package
                        .installed(&root)
                        .is_some_and(|record| release.applies_to(&root, &record.version))
                    {
                        self.agent_updates
                            .insert(release.package.id.into(), release);
                    }
                }
                self.agent_update_prompt = !self.agent_updates.is_empty();
            }
            Task::AgentChange(result) => {
                if let Some(operation) = self.agent_operation.take() {
                    match result {
                        Ok(()) => {
                            self.agent_updates.remove(&operation.id);
                            if operation.id == "codex" {
                                self.codex_account = CodexAccount::Unchecked;
                                self.codex_draft_settings = None;
                            }
                            self.status = if operation.removing {
                                "Agent removed"
                            } else if operation.replacing {
                                "Agent updated"
                            } else {
                                "Agent installed"
                            }
                            .into();
                            if operation.connect_at == Some(self.generation) {
                                if matches!(self.dialog, Some(Dialog::Agents)) {
                                    self.dialog = None;
                                }
                                let result = self.start_managed_agent(operation.id);
                                self.report(result);
                            }
                        }
                        Err(_) if operation.cancel.is_cancelled() => {
                            self.status = "Installation cancelled".into();
                        }
                        Err(error) => {
                            self.agent_setup_error = Some(error.to_string());
                            self.fail(error);
                        }
                    }
                }
            }
            Task::Replaced(result) => {
                let result = self.finish_replace(result);
                self.report(result);
            }
            Task::Saved(result) => self.finish_saves(result),
            Task::Deleted(path, result) => {
                self.deleting = None;
                if result.is_ok() {
                    for index in (0..self.docs.len()).rev() {
                        let doc = &self.docs[index];
                        if doc.path.starts_with(&path) && !doc.dirty() {
                            self.close_file(index, true);
                        }
                    }
                    if self
                        .selected_path
                        .as_ref()
                        .is_some_and(|p| p.starts_with(&path))
                    {
                        self.selected_path = None;
                    }
                }
                self.report(result);
                self.tree.invalidate();
                self.invalidate_files();
                self.bump_git();
                self.pending_refresh = true;
            }
            Task::Compared(id, result) => {
                if matches!(self.dialog, Some(Dialog::Comparing(current)) if current == id) {
                    match result {
                        Ok((title, lines)) => {
                            self.show_dialog(Dialog::RecoveryDiff { title, lines })
                        }
                        Err(error) => {
                            self.fail(error);
                            self.show_dialog(Dialog::Recover);
                        }
                    }
                }
            }
            Task::Watch(Ok(watch)) => self.watcher = Some(watch),
            Task::Watch(Err(error)) => self.fail(error),
            Task::Recovery(result) => self.finish_recovery(result),
            Task::Refresh(files) => {
                self.refresh_running = false;
                for (path, revision, disk) in files {
                    if let Some(doc) = self.docs.iter_mut().find(|doc| doc.path == path) {
                        if self.saving.contains(&path) {
                            continue;
                        }
                        if doc.revision == revision {
                            let old_id = doc.widget_id();
                            doc.refresh(disk);
                            if doc.widget_id() != old_id {
                                self.ctx.data_mut(|data| {
                                    data.remove::<egui::text_edit::TextEditState>(old_id)
                                });
                            }
                        } else {
                            self.refresh_paths.insert(path);
                        }
                    }
                }
            }
            Task::Git(status) => {
                self.git_refresh_running = false;
                match status {
                    Ok(status) => {
                        self.git = status;
                        self.git_revision = self.git_revision.wrapping_add(1);
                    }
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
            Task::GitDiff(key, result) => {
                if let Some(tab) = self.git_diffs.iter_mut().find(|tab| tab.key == key) {
                    tab.result = Some(result.map_err(|error| error.to_string()));
                }
            }
            Task::EditorMarks(id, baseline, marks) => {
                if let Some(state) = &mut self.editor_changes
                    && let Some((request, (git_revision, edit_revision))) = state.request
                    && request == id
                    && git_revision == self.git_revision
                {
                    state.baseline = Some(baseline);
                    if self
                        .docs
                        .iter()
                        .any(|doc| doc.path == state.path && doc.revision == edit_revision)
                    {
                        state.marks = marks;
                    }
                }
            }
            Task::AgentReview(key, diff) => {
                let result = diff.and_then(|diff| {
                    let index = self.thread_index(key).context("Conversation was closed")?;
                    let thread = &mut self.conversations[index];
                    anyhow::ensure!(thread.ready && !thread.busy && !thread.signing_out, "Wait for the agent to be ready");
                    self.manager.send(key, Command::Prompt {
                        text: "Review the selected Git changes. Report findings with file references. Do not modify files.".into(),
                        attachments: vec![Attachment::Text { label: "Git diff".into(), path: None, text: diff }],
                    })?;
                    thread.busy = true;
                    thread.error = None;
                    Ok(())
                });
                self.report(result);
            }
            Task::AgentChanges {
                key,
                session,
                turn,
                files,
            } => {
                if let Some(index) = self.thread_index(key) {
                    let thread = &mut self.conversations[index];
                    if thread.session.as_deref() == Some(session.as_str())
                        && thread.transcript.turn >= turn
                    {
                        thread.record_reported_edits(turn, files);
                    }
                }
            }
            Task::Files(files) => {
                if self
                    .file_scan
                    .take()
                    .is_some_and(|scan| !scan.is_cancelled())
                {
                    self.files = Some(files);
                }
            }
            Task::Search(id, result) => {
                if id == self.search_id {
                    self.workspace_search.state = match result {
                        Ok(hits) => SearchState::Results(hits),
                        Err(error) => SearchState::Failed(error.to_string()),
                    };
                }
            }
            Task::Folder(path) => {
                let connect = self.connect_after_folder.take();
                if let Some(path) = path {
                    self.request_workspace(path);
                    if let Some(profile) = connect
                        && self.workspace.is_some()
                    {
                        let result = self.start_managed_agent(profile);
                        self.report(result);
                    }
                }
            }
            Task::Image(key, serial, result) => {
                let result = self.finish_image(key, serial, result);
                self.report(result);
            }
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
            #[cfg(target_os = "linux")]
            Task::Browser(result) => self.report(result),
        }
    }

    pub fn open_browser(&self, url: String) {
        #[cfg(target_os = "linux")]
        self.job(
            async move {
                let result = async {
                    let mut launcher = tokio::process::Command::new("xdg-open")
                        .arg(url)
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .spawn()
                        .context("Could not start the desktop browser launcher (xdg-open)")?;
                    if let Ok(status) =
                        tokio::time::timeout(Duration::from_secs(5), launcher.wait()).await
                        && !status.context("Could not open the browser")?.success()
                    {
                        bail!("The desktop could not open the browser");
                    }
                    Ok(())
                }
                .await;
                Task::Browser(result)
            },
            true,
        );
        #[cfg(not(target_os = "linux"))]
        self.ctx.open_url(egui::OpenUrl::new_tab(url));
    }

    fn refresh(&mut self) {
        if self
            .preferences_watch
            .as_ref()
            .is_some_and(|(_, changed)| changed.swap(false, Ordering::AcqRel))
        {
            let result = self.reload_shared_preferences();
            self.report(result);
        }
        for _ in 0..48 {
            let Ok((key, event)) = self.manager.rx.try_recv() else {
                break;
            };
            self.apply_agent(key, event);
        }
        self.advance_codex_sign_out();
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
        if self.dialog.is_none()
            && self.questions.is_empty()
            && let Some(dialog) = self.app_update_prompt.take()
            && (self.prefs.check_for_app_updates || !matches!(dialog, Dialog::AppUpdate(_)))
        {
            self.show_dialog(dialog);
        }
        if self.agent_update_prompt
            && self.dialog.is_none()
            && self.questions.is_empty()
            && self.agent_operation.is_none()
            && self.codex_account.connection().is_none()
            && !self.conversations.iter().any(|thread| thread.busy)
        {
            self.agent_update_prompt = false;
            if !self.agent_updates.is_empty() {
                self.show_dialog(Dialog::AgentUpdates);
            }
        }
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
                if let Some(index) = self.thread_index(key) {
                    self.conversations[index].signing_in = false;
                    self.conversations[index].error = Some("Agent login did not complete".into());
                }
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
        if let Some((_, changes)) = &self.watcher {
            let batch = std::mem::take(&mut *changes.lock().unwrap());
            if batch.listing {
                self.tree.schedule_refresh(Instant::now());
                self.invalidate_files();
            }
            if batch.all || !batch.paths.is_empty() {
                self.bump_git();
                for doc in &self.docs {
                    if batch.all || doc.path.ancestors().any(|path| batch.paths.contains(path)) {
                        self.refresh_paths.insert(doc.path.clone());
                    }
                }
            }
        }
        let now = Instant::now();
        if (self.pending_refresh || !self.refresh_paths.is_empty())
            && !self.refresh_running
            && let Some(workspace) = self.workspace.clone()
        {
            let all = std::mem::take(&mut self.pending_refresh);
            let changed = std::mem::take(&mut self.refresh_paths);
            self.refresh_running = true;
            let paths: Vec<_> = self
                .docs
                .iter()
                .filter(|doc| all || changed.contains(&doc.path))
                .map(|doc| (doc.path.clone(), doc.revision))
                .collect();
            self.job(
                async move {
                    Task::Refresh(
                        tokio::task::spawn_blocking(move || {
                            paths
                                .into_iter()
                                .map(|(path, revision)| {
                                    let disk = workspace.read_optional(&path, FILE_LIMIT);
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
        self.refresh_editor_marks(now);
        self.refresh_recovery(now);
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
        let recovery = self.recovery_due.filter(|_| !self.recovery_busy);
        let tree = self.tree.poll_refresh(now);
        if let Some(deadline) = [self.save_due, recovery, git, auth, metrics, tree]
            .into_iter()
            .flatten()
            .min()
        {
            self.ctx
                .request_repaint_after(deadline.saturating_duration_since(now));
        }
    }
}

fn validate_draft(draft: &Draft) -> Result<()> {
    if draft.prompt.trim().is_empty() && !draft.previews.is_empty() {
        return Ok(());
    }
    validate_prompt(&draft.prompt)
}

fn validate_prompt(prompt: &str) -> Result<()> {
    if prompt.trim().is_empty() {
        bail!("Enter a prompt");
    }
    if prompt.len() > 64 * 1024 {
        bail!("The prompt exceeds 64 KiB");
    }
    Ok(())
}

fn add_attachment(draft: &mut Draft, attachment: Attachment) -> Result<()> {
    if draft.attachments.len() + draft.pending_images >= 5 {
        bail!("Attach up to five items per prompt");
    }
    draft.attachments.push(attachment);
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

fn watch_preferences(state: &Path, ctx: Gui) -> Result<Watch> {
    std::fs::create_dir_all(state)?;
    let state = std::fs::canonicalize(state)?;
    let file = Preferences::path(&state);
    let changed = Arc::new(AtomicBool::new(false));
    let changed_in_callback = changed.clone();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_err()
            || event.is_ok_and(|event| !event.kind.is_access() && event.paths.contains(&file))
        {
            changed_in_callback.store(true, Ordering::Release);
            ctx.request_repaint();
        }
    })?;
    watcher.watch(&state, notify::RecursiveMode::NonRecursive)?;
    Ok((watcher, changed))
}

impl eframe::App for Ide {
    fn raw_input_hook(&mut self, ctx: &Gui, input: &mut egui::RawInput) {
        self.easter_egg.input(ctx, input);
    }

    fn logic(&mut self, ctx: &Gui, _frame: &mut eframe::Frame) {
        self.refresh();
        if ctx.input(|input| input.viewport().close_requested()) && !self.close_ok {
            if self.has_active_work() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.show_dialog(Dialog::Quit);
            } else if let Err(error) = self.flush_recovery() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.fail(error);
                self.show_dialog(Dialog::Quit);
            } else {
                self.close_ok = true;
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        if !self.easter_egg.paint(ui) {
            self.render(ui);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.cache_open_conversations();
        let _ = self.persisted();
        self.tabs.clear();
        if let Some(operation) = &self.agent_operation {
            operation.cancel.cancel();
        }
        self.manager.shutdown();
    }
}
