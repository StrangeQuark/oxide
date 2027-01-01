use super::{button, dialogs::parse_link, heading, markdown, primary};
use crate::{
    agents::{
        backend::{Attachment, Command},
        changes::TurnChanges,
        codex::{SLASH_COMMANDS, allowed_during_turn, slash_command},
        commands::{
            AvailableCommands, EDITOR_COMMANDS, editor_aliases, editor_command, model_category,
            model_setting, provider_owns, resolve_editor_command, split_command,
        },
        events::{HistoryItem, Message, MessagePhase, Role, Setting},
        session::{Conversation, Draft, NEW_CONVERSATION, SentImage},
    },
    app::{CodexAccount, Dialog, Ide},
    git,
};
use eframe::egui::{
    self, Align, Button, CursorIcon, Frame, Key, Layout, Margin, Modifiers, Panel, RichText,
    ScrollArea, TextEdit, Ui,
};
use serde_json::Value;
use std::{
    ops::Range,
    path::{Path, PathBuf},
};

enum Action {
    Send,
    CancelSend,
    Stop,
    Connect,
    CancelSignIn,
    Auth(String),
    TerminalAuth(crate::agents::events::AuthTerminal),
    Setting(String, Value),
    Attach(bool),
    Image,
    PreviewDraftImage(usize),
    PreviewSentImage(SentImage),
    Mention(PathBuf),
    Link(String),
    ReviewChanges { turn: u64, file: usize },
}

const MESSAGE_ACTION_HEIGHT: f32 = 26.0;

fn slash_prefix<'a>(query: &egui::CompletionQuery<'a>) -> Option<&'a str> {
    (query.is_at_start() && query.word == query.text)
        .then(|| query.word.strip_prefix('/'))
        .flatten()
}

fn slash_suggestion(name: &str, description: &str) -> egui::Suggestion {
    egui::Suggestion::new(format!("/{name} "))
        .content(format!("/{name}"))
        .description(description.to_owned())
}

fn command_suggestions(
    query: &egui::CompletionQuery<'_>,
    settings: &[Setting],
    busy: bool,
    native: bool,
    available: AvailableCommands,
    advertised: &[(String, String)],
    profile: &str,
) -> Vec<egui::Suggestion> {
    if let Some(prefix) = slash_prefix(query) {
        let prefix = prefix.to_ascii_lowercase();
        if native {
            return SLASH_COMMANDS
                .iter()
                .filter(|(name, _)| {
                    name.starts_with(&prefix) && (!busy || allowed_during_turn(name))
                })
                .map(|(name, description)| slash_suggestion(name, description))
                .collect();
        }
        if busy {
            let status = if provider_owns(advertised, "status") {
                "oxide:status"
            } else {
                "status"
            };
            return status
                .starts_with(&prefix)
                .then(|| slash_suggestion(status, "Show session details"))
                .into_iter()
                .collect();
        }
        let matches = |name: &str| name.to_ascii_lowercase().starts_with(&prefix);
        return EDITOR_COMMANDS
            .iter()
            .filter_map(|(name, description)| {
                if !editor_command(name, available, settings) {
                    return None;
                }
                if provider_owns(advertised, name) {
                    let qualified = format!("oxide:{name}");
                    matches(&qualified).then(|| slash_suggestion(&qualified, description))
                } else {
                    matches(name).then(|| slash_suggestion(name, description))
                }
            })
            .chain(
                editor_aliases(profile)
                    .iter()
                    .filter_map(|(alias, target)| {
                        if !matches(alias)
                            || !editor_command(target, available, settings)
                            || provider_owns(advertised, alias)
                        {
                            return None;
                        }
                        let (_, description) =
                            EDITOR_COMMANDS.iter().find(|(name, _)| name == target)?;
                        Some(slash_suggestion(alias, description))
                    }),
            )
            .chain(
                advertised
                    .iter()
                    .filter(|(name, _)| matches(name))
                    .map(|(name, description)| slash_suggestion(name, description)),
            )
            .collect();
    }
    if busy {
        return Vec::new();
    }
    let Some((command, argument)) = query.text.split_once(char::is_whitespace) else {
        return Vec::new();
    };
    if argument.trim_start() != query.word {
        return Vec::new();
    }
    let Some(command) = command.strip_prefix('/') else {
        return Vec::new();
    };
    let command = command.to_ascii_lowercase();
    let Some(command) = resolve_editor_command(profile, advertised, &command) else {
        return Vec::new();
    };
    let prefix = query.word.to_ascii_lowercase();
    model_setting(settings, command)
        .into_iter()
        .flat_map(|item| &item.choices)
        .filter_map(|choice| {
            let value = choice.value.as_str()?;
            (value.to_ascii_lowercase().starts_with(&prefix)
                || choice.label.to_ascii_lowercase().starts_with(&prefix))
            .then(|| egui::Suggestion::new(format!("{value} ")).content(choice.label.clone()))
        })
        .collect()
}

enum MessageIcon {
    Copy,
    Reasoning,
}

fn attachment_chips(ui: &mut Ui, draft: &mut Draft, queued: bool, action: &mut Option<Action>) {
    if draft.pending_images > 0 {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.weak("Preparing image…");
        });
    }
    if draft.attachments.is_empty() {
        return;
    }
    let mut remove = None;
    let layout = Layout::left_to_right(Align::Min).with_main_wrap(true);
    ui.with_layout(layout, |ui| {
        for (index, attachment) in draft.attachments.iter().enumerate() {
            let label = match attachment {
                Attachment::Text { label, .. } | Attachment::Image { label, .. } => label,
            };
            if let Some((_, thumbnail)) = draft.previews.get(index) {
                let thumbnail_size = egui::vec2(64.0, 50.0);
                let button_size = thumbnail_size + 2.0 * ui.spacing().button_padding;
                let remove_width = 20.0;
                let chip_size = egui::vec2(
                    button_size.x + ui.spacing().item_spacing.x + remove_width,
                    button_size.y,
                );
                ui.allocate_ui_with_layout(chip_size, Layout::left_to_right(Align::Center), |ui| {
                    let image = egui::Image::new((thumbnail.id(), thumbnail.resolution_vec2()))
                        .max_size(thumbnail_size);
                    if ui
                        .add(Button::new(image).min_size(button_size))
                        .on_hover_text(format!("Preview {label}"))
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        *action = Some(Action::PreviewDraftImage(index));
                    }
                    if ui
                        .add_enabled(
                            !queued,
                            Button::new("×")
                                .small()
                                .min_size(egui::vec2(remove_width, 0.0)),
                        )
                        .on_hover_text(format!("Remove {label}"))
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
            } else if ui
                .add_enabled(!queued, Button::new(format!("{label} ×")).small())
                .on_hover_text(format!("Remove {label}"))
                .clicked()
            {
                remove = Some(index);
            }
        }
    });
    if let Some(index) = remove {
        draft.attachments.remove(index);
        if index < draft.previews.len() {
            drop(draft.previews.remove(index));
        }
    }
}

impl Ide {
    pub fn assistant_panel(&mut self, ui: &mut Ui) {
        let mut start = false;
        let mut native = false;
        let mut needs_codex_account = false;
        let mut connecting = None;
        ui.horizontal(|ui| {
            let name = self
                .config
                .agents
                .iter()
                .find(|spec| spec.id == self.agent)
                .map_or(self.agent.as_str(), |spec| spec.name.as_str());
            let mut selected = self.agent.clone();
            egui::ComboBox::from_id_salt("agent-selector")
                .selected_text(name)
                .width(100.0)
                .truncate()
                .show_ui(ui, |ui| {
                    for spec in &self.config.agents {
                        ui.selectable_value(&mut selected, spec.id.clone(), &spec.name);
                    }
                })
                .response
                .on_hover_cursor(CursorIcon::PointingHand);
            if selected != self.agent {
                self.agent = selected;
                self.thread = self
                    .conversations
                    .iter()
                    .rev()
                    .find(|thread| thread.profile == self.agent)
                    .map(|thread| thread.key);
            }
            native = self.codex_native();
            needs_codex_account = native && !matches!(self.codex_account, CodexAccount::Ready);
            connecting = self
                .thread
                .and_then(|key| self.thread_index(key))
                .filter(|&index| {
                    let thread = &self.conversations[index];
                    !thread.native_codex
                        && (thread.auth_required
                            || thread.signing_in
                            || thread.signing_out
                            || (thread.online
                                && !thread.ready
                                && (thread.error.is_none() || !thread.auth.is_empty())))
                });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let available = !needs_codex_account && connecting.is_none();
                if available
                    && native
                    && ui
                        .add_enabled(
                            !self
                                .conversations
                                .iter()
                                .any(|thread| thread.native_codex && thread.busy),
                            Button::new("Sign out"),
                        )
                        .on_disabled_hover_text("Stop the active Codex turn first")
                        .clicked()
                {
                    let result = self.sign_out_codex();
                    self.report(result);
                    needs_codex_account = self.codex_account_needed();
                }
                if available
                    && !native
                    && let Some(key) = self.thread
                    && let Some(thread) = self
                        .thread_index(key)
                        .and_then(|index| self.conversations.get(index))
                    && thread.online
                    && thread.ready
                    && thread.capabilities.as_ref().is_some_and(|caps| caps.logout)
                    && ui
                        .add_enabled(
                            !thread.signing_out
                                && !self.conversations.iter().any(|other| {
                                    other.profile == thread.profile
                                        && (other.busy || other.signing_in || other.send_when_ready)
                                }),
                            Button::new("Sign out"),
                        )
                        .clicked()
                {
                    let result = self.sign_out_agent(key);
                    self.report(result);
                }
                if ui.selectable_label(self.history_open, "History").clicked() {
                    self.history_open = !self.history_open;
                }
                start = available
                    && ui
                        .add_enabled(self.workspace.is_some(), Button::new("+ New"))
                        .clicked();
            });
        });
        if self.history_open && (needs_codex_account || connecting.is_some()) {
            ui.separator();
            self.history_panel(ui, false);
            return;
        }
        if needs_codex_account {
            ui.separator();
            self.codex_account_panel(ui);
            return;
        }
        if let Some(index) = connecting {
            ui.separator();
            if let Some(action) = self.agent_connection_panel(ui, index) {
                self.apply_assistant_action(self.thread, action);
            }
            return;
        }
        if start {
            let result = self.new_conversation(None);
            if result.is_ok() {
                self.focus_prompt = true;
            }
            self.report(result);
        }
        let mut close_key = None;
        if !self.conversations.is_empty() {
            let title_width = ui.available_width() - 32.0;
            ScrollArea::horizontal()
                .id_salt("conversations")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for thread in &self.conversations {
                            let selected = self.thread == Some(thread.key);
                            let tab = ui
                                .scope(|ui| {
                                    ui.set_max_width(title_width.max(80.0));
                                    ui.add(Button::selectable(selected, &thread.title).truncate())
                                        .on_hover_text(format!(
                                            "{} · {}",
                                            thread.profile, thread.title
                                        ))
                                })
                                .inner;
                            if start && selected {
                                tab.scroll_to_me(Some(Align::Max));
                            }
                            if tab.clicked() {
                                self.thread = Some(thread.key);
                                self.agent.clone_from(&thread.profile);
                                self.history_open = false;
                            }
                            if button(ui, "×", "Close conversation").clicked() {
                                close_key = Some(thread.key);
                            }
                        }
                    });
                });
        }
        if let Some(key) = close_key {
            self.close_conversation(key);
        }
        ui.separator();
        if self.history_open {
            self.history_panel(ui, false);
            return;
        }
        let key = self.thread;
        let index = key.and_then(|key| self.thread_index(key));
        let mut action = if index.is_some() || self.assistant_setup(ui) {
            self.composer(ui, index, native)
        } else {
            None
        };
        if let Some(index) = index {
            let root = self
                .workspace
                .as_ref()
                .map(|workspace| workspace.root.as_path());
            conversation_panel(ui, &mut self.conversations[index], root, &mut action);
        } else {
            self.history_panel(ui, true);
        }

        if let Some(action) = action {
            self.apply_assistant_action(key, action);
        }
    }

    fn composer(&mut self, ui: &mut Ui, index: Option<usize>, native: bool) -> Option<Action> {
        let trusted = self.trusted();
        let workspace = self.workspace.as_ref().map(|workspace| &workspace.root);
        let files = self
            .files
            .as_ref()
            .map(|f| f.paths.as_slice())
            .unwrap_or_default();
        let focus = std::mem::take(&mut self.focus_prompt);
        let editor_active = self.selected.is_some();
        let selection = self
            .selected
            .and_then(|index| self.docs.get(index))
            .and_then(|doc| doc.selection.as_ref())
            .is_some_and(|range| !range.is_empty());
        let key = self.thread;
        let open_model_picker = key.is_some() && self.open_model_picker == key;
        if open_model_picker {
            self.open_model_picker = None;
        }
        let thread = index.map(|index| &mut self.conversations[index]);
        let native = thread.as_ref().map_or(native, |thread| thread.native_codex);
        let draft_settings = self.codex_draft_settings.as_ref().filter(|_| native);
        let ready = thread
            .as_ref()
            .map_or(!native || draft_settings.is_some(), |thread| thread.ready);
        let online = thread.as_ref().is_none_or(|thread| thread.online);
        let busy = thread.as_ref().is_some_and(|thread| thread.busy);
        let available = AvailableCommands {
            ready: key.is_some() && ready,
            fork: thread
                .as_ref()
                .and_then(|thread| thread.capabilities.as_ref())
                .is_some_and(|caps| caps.fork),
        };
        let queued = thread.as_ref().is_some_and(|thread| thread.send_when_ready);
        let auth_required = thread.as_ref().is_some_and(|thread| thread.auth_required);
        let image = native
            || thread
                .as_ref()
                .and_then(|thread| thread.capabilities.as_ref())
                .is_some_and(|caps| caps.image);
        let (draft, settings, slash) = match thread {
            Some(thread) => (
                &mut thread.draft,
                thread.settings.as_slice(),
                thread.slash.as_slice(),
            ),
            None => (
                &mut self.new_draft,
                draft_settings
                    .map(|settings| settings.choices.as_slice())
                    .unwrap_or_default(),
                [].as_slice(),
            ),
        };
        let mut action = None;
        let mut needs_files = false;
        let mut pasted = Vec::new();

        Panel::bottom(("prompt-area", key))
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::NONE
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(Margin::symmetric(0, 6)),
            )
            .show(ui, |ui| {
                attachment_chips(ui, draft, queued, &mut action);
                let id = ui.make_persistent_id(("agent-prompt", &self.agent));
                let completing_with_tab = ui.input(|input| {
                    input.key_pressed(Key::Tab) && input.modifiers.is_none()
                });
                let completion = ui.add_enabled_ui(!queued, |ui| {
                    let prompt = TextEdit::multiline(&mut draft.prompt)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3)
                        .return_key(egui::KeyboardShortcut::new(Modifiers::SHIFT, Key::Enter))
                        .char_limit(48 * 1024)
                        .hint_text("Ask the agent…  @file or /command");
                    egui::CompletionPopup::new(id).max_height(250.0).show(ui, prompt, |query| {
                        if queued {
                            return Vec::new();
                        }
                        command_suggestions(query, settings, busy, native, available, slash, &self.agent)
                    })
                }).inner;
                let response = completion.text_edit.response;
                if focus && !queued {
                    response.request_focus();
                }
                if response.has_focus() && !queued {
                    ui.input_mut(|input| {
                        input.events.retain(|event| {
                            if let egui::Event::PasteImage(source) = event {
                                pasted.push(source.clone());
                                false
                            } else {
                                true
                            }
                        });
                    });
                }
                let text = draft.prompt.trim();
                let during_turn = if native {
                    slash_command(text).is_some_and(|(command, _)| allowed_during_turn(command))
                } else {
                    split_command(text).is_some_and(|(command, _)| {
                        resolve_editor_command(&self.agent, slash, &command.to_ascii_lowercase()) == Some("status")
                    })
                };
                let send_enabled = draft.pending_images == 0 && pasted.is_empty()
                    && ready && (!busy || during_turn) && !queued
                    && (!text.is_empty() || !draft.previews.is_empty()) && text != "/";
                let accepted_command = native && !completing_with_tab
                    && completion.accepted.is_some() && slash_command(text).is_some();
                let enter = response.has_focus() && ui.input_mut(|input| {
                    let count = input.events.len();
                    input.events.retain(|event| !matches!(event,
                        egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                            if modifiers.is_none() || modifiers.matches_exact(Modifiers::COMMAND)
                    ));
                    count != input.events.len()
                });
                if send_enabled && (accepted_command
                    || (enter && !completion.is_open && completion.accepted.is_none())) {
                    action = Some(Action::Send);
                }
                if !queued && let Some(query) = draft
                    .prompt
                    .split_whitespace()
                    .last()
                    .and_then(|word| word.strip_prefix('@'))
                {
                    needs_files = files.is_empty();
                    if let Some(root) = &workspace {
                        let query = query.to_lowercase();
                        ui.horizontal_wrapped(|ui| {
                            for (path, relative) in files
                                .iter()
                                .filter_map(|path| {
                                    let rel = path.strip_prefix(root).ok()?.to_string_lossy();
                                    rel.to_lowercase().contains(&query).then_some((path, rel))
                                })
                                .take(5)
                            {
                                if ui
                                    .add_enabled(ready, Button::new(relative.as_ref()))
                                    .clicked()
                                {
                                    action = Some(Action::Mention(path.clone()));
                                }
                            }
                        });
                    }
                }
                let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
                ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
                    if queued {
                        if ui.button("Cancel send").clicked() {
                            action = Some(Action::CancelSend);
                        }
                        ui.weak(if auth_required { "Waiting for sign-in…" } else { "Connecting…" });
                    } else if busy {
                        if ui.button("Stop").clicked() {
                            action = Some(Action::Stop);
                        }
                    } else if !online {
                        if primary(ui, if trusted { "Connect" } else { "Trust workspace" }).clicked() {
                            action = Some(Action::Connect);
                        }
                    } else if ui.add_enabled(send_enabled, Button::new("Send"))
                        .on_hover_text("Enter to send · Shift+Enter for a new line")
                        .clicked()
                    {
                        action = Some(Action::Send);
                    }

                    if ready {
                        if let Some(setting_action) = model_picker(ui, key, settings, !busy, open_model_picker) {
                            action = Some(setting_action);
                        }
                        for setting in settings.iter().rev().filter(|setting| {
                            !matches!(model_category(setting), "model" | "thought_level" | "speed" | "model_config")
                                && (!native || setting.id != "plan")
                        }) {
                            if let Some(setting_action) = setting_picker(ui, key, setting, !busy) {
                                action = Some(setting_action);
                            }
                        }
                    }


                    ui.add_enabled_ui(!queued, |ui| { ui.menu_button("+", |ui| {
                        if ui.add_enabled(editor_active, Button::new("Active file")).clicked() {
                            action = Some(Action::Attach(false));
                            ui.close();
                        }
                        if ui.add_enabled(selection, Button::new("Editor selection")).clicked() {
                            action = Some(Action::Attach(true));
                            ui.close();
                        }
                        if ui.add_enabled(image, Button::new("Image…"))
                            .on_disabled_hover_text("Available once an image-capable agent is connected")
                            .clicked()
                        {
                            action = Some(Action::Image);
                            ui.close();
                        }
                    }).response.on_hover_text("Add attachment"); });
                });
            });
        for source in pasted {
            if image {
                self.queue_image(key, Some(source));
            } else {
                self.fail("Connect an image-capable agent before pasting images");
            }
        }
        if needs_files {
            self.refresh_files();
        }
        action
    }

    fn apply_assistant_action(&mut self, key: Option<u64>, action: Action) {
        match (key, action) {
            (_, Action::Send) => {
                let result = self.send_from_composer(key);
                if result.is_ok() {
                    self.focus_prompt = true;
                }
                self.report(result);
            }
            (_, Action::Attach(selection)) => {
                let result = self.attach_editor(key, selection);
                self.report(result);
            }
            (_, Action::Mention(path)) => {
                let result = self.attach_file(key, &path);
                if result.is_ok() {
                    let relative = self
                        .workspace
                        .as_ref()
                        .and_then(|workspace| path.strip_prefix(&workspace.root).ok())
                        .unwrap_or(&path);
                    let mention = format!("@{} ", relative.display());
                    if let Ok(draft) = self.draft_mut(key)
                        && let Some(position) = draft.prompt.rfind('@')
                    {
                        draft.prompt.replace_range(position.., &mention);
                    }
                    self.focus_prompt = true;
                }
                self.report(result);
            }
            (_, Action::Link(link)) => self.open_agent_link(link),
            (Some(key), Action::CancelSend) => {
                if let Some(index) = self.thread_index(key) {
                    self.conversations[index].send_when_ready = false;
                    self.focus_prompt = true;
                }
            }
            (Some(key), Action::Stop) => self.send_agent(key, Command::Stop),
            (Some(key), Action::Connect) => {
                let result = self.connect(key);
                self.report(result);
            }
            (Some(key), Action::CancelSignIn) => self.cancel_agent_sign_in(key),
            (Some(key), Action::Auth(id)) => self.authenticate_agent(key, id),
            (Some(key), Action::TerminalAuth(method)) => {
                self.show_dialog(Dialog::Auth { key, method })
            }
            (Some(key), Action::Setting(id, value)) => {
                self.send_agent(key, Command::Setting { id, value })
            }
            (None, Action::Setting(id, value)) => {
                if let Some(settings) = &mut self.codex_draft_settings {
                    let result = settings.set(&id, value);
                    self.report(result);
                }
            }
            (key, Action::Image) => self.choose_image(key),
            (key, Action::PreviewDraftImage(index)) => {
                let result = self.preview_draft_image(key, index);
                self.report(result);
            }
            (_, Action::PreviewSentImage(image)) => self.preview_sent_image(image),
            (Some(key), Action::ReviewChanges { turn, file }) => {
                self.show_dialog(Dialog::TurnDiff { key, turn, file })
            }
            (None, _) => {}
        }
    }

    fn send_from_composer(&mut self, key: Option<u64>) -> anyhow::Result<()> {
        match key {
            Some(key) => self.submit(key),
            None if self.handle_editor_command(None)? => Ok(()),
            None => self.send_new_conversation(),
        }
    }

    fn agent_connection_panel(&self, ui: &mut Ui, index: usize) -> Option<Action> {
        let thread = &self.conversations[index];
        let profile = self
            .config
            .agents
            .iter()
            .find(|agent| agent.id == thread.profile);
        let name = profile.map_or(thread.profile.as_str(), |agent| agent.name.as_str());
        ui.add_space(15.0);
        ui.label(RichText::new(format!("Connect {name}")).strong().size(19.0));
        if thread.signing_out {
            ui.label("Signing out…");
        } else if thread.signing_in {
            ui.label("Waiting for sign-in…");
            if ui.button("Cancel sign-in").clicked() {
                return Some(Action::CancelSignIn);
            }
        } else if !thread.online {
            if primary(ui, "Connect").clicked() {
                return Some(Action::Connect);
            }
        } else if thread.auth_required || thread.error.is_some() {
            if let Some(error) = &thread.error {
                ui.colored_label(ui.visuals().warn_fg_color, error);
            }
            if thread.auth.is_empty()
                && let Some(url) = profile.and_then(|agent| agent.documentation.as_ref())
                && ui.link("Agent sign-in instructions").clicked()
            {
                return Some(Action::Link(url.clone()));
            }
            for method in &thread.auth {
                if primary(ui, &method.label)
                    .on_hover_text(&method.description)
                    .clicked()
                {
                    return Some(match &method.terminal {
                        Some(method) => Action::TerminalAuth(method.clone()),
                        None => Action::Auth(method.id.clone()),
                    });
                }
            }
        } else {
            ui.label("Checking connection…");
            if ui.button("Cancel connection").clicked() {
                return Some(Action::CancelSignIn);
            }
        }
        None
    }

    fn codex_account_panel(&mut self, ui: &mut Ui) {
        if matches!(self.codex_account, CodexAccount::Unchecked) {
            self.check_codex_account(false);
        }
        ui.add_space(15.0);
        ui.label(RichText::new("Connect Codex").strong().size(19.0));
        match &self.codex_account {
            CodexAccount::Checking(_) => {
                ui.label("Checking your Codex account…");
            }
            CodexAccount::StartingSignIn(_) => {
                ui.label("Starting ChatGPT sign-in…");
                if ui.button("Cancel sign-in").clicked() {
                    self.cancel_codex_sign_in();
                }
            }
            CodexAccount::PreparingSignOut | CodexAccount::SigningOut(_) => {
                ui.label("Signing out of Codex…");
            }
            CodexAccount::Browser(_, url) => {
                let url = url.clone();
                ui.label("Waiting for sign-in…");
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Open browser again").clicked() {
                        self.open_browser(url);
                    }
                    if ui.button("Cancel sign-in").clicked() {
                        self.cancel_codex_sign_in();
                    }
                });
            }
            CodexAccount::FinishingSignIn(_) => {
                ui.label("Finishing sign-in…");
            }
            CodexAccount::NeedsSignIn(error) => {
                if let Some(error) = error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
                ui.label("Use your ChatGPT account to connect Codex.");
                if primary(ui, "Sign in with ChatGPT").clicked() {
                    self.check_codex_account(true);
                }
            }
            _ => {}
        }
    }

    fn assistant_setup(&mut self, ui: &mut Ui) -> bool {
        let Some(workspace) = &self.workspace else {
            ui.weak("Open a workspace to use the Assistant.");
            if ui.button("Open Folder…").clicked() {
                self.choose_folder();
            }
            return false;
        };
        if let Some(profile) = self
            .config
            .agents
            .iter()
            .find(|profile| profile.id == self.agent)
            && crate::agents::install::resolve(
                &self.config,
                &self.locations,
                &profile.id,
                &workspace.root,
                None,
            )
            .is_err()
        {
            if crate::agents::install::for_profile(&self.config, &profile.id).is_some() {
                ui.label("Install this agent to use it in Oxide.");
                if primary(ui, "Install agent…").clicked() {
                    self.show_dialog(Dialog::InstallAgent(self.agent.clone()));
                }
            } else {
                ui.label("Install the agent and make its executable available on PATH.");
                if let Some(doc) = &profile.documentation
                    && ui.link("Installation and sign-in").clicked()
                {
                    self.open_agent_link(doc.clone());
                }
            }
            return false;
        }
        if !self.trusted() {
            if primary(ui, "Review workspace trust").clicked() {
                self.show_dialog(Dialog::Trust);
            }
            return false;
        }
        true
    }

    fn history_panel(&mut self, ui: &mut Ui, recent: bool) {
        let root = self.workspace.as_ref().map(|workspace| &workspace.root);
        let histories: Vec<_> = self
            .history
            .entries
            .iter()
            .filter(|entry| root == Some(&entry.workspace) && entry.agent == self.agent)
            .filter(|entry| {
                !recent || !entry.messages.is_empty() || entry.title != NEW_CONVERSATION
            })
            .take(if recent { 5 } else { usize::MAX })
            .collect();
        if recent && histories.is_empty() {
            return;
        }
        let clear = if recent {
            heading(ui, "Recent conversations");
            false
        } else {
            ui.horizontal_wrapped(|ui| {
                heading(ui, "Conversation history");
                ui.add_enabled(!histories.is_empty(), Button::new("Clear All History"))
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .clicked()
            })
            .inner
        };
        let mut open: Option<HistoryItem> = None;
        let mut delete = None;
        let mut list = None;
        let connected = self.conversations.iter().rev().find(|thread| {
            !recent
                && thread.profile == self.agent
                && thread.online
                && !thread.busy
                && thread.capabilities.as_ref().is_some_and(|caps| caps.list)
        });
        if let Some(thread) = connected
            && ui
                .button(if thread.history_cursor.is_some() {
                    "Load more from agent"
                } else {
                    "List agent sessions"
                })
                .clicked()
        {
            list = Some((thread.key, thread.history_cursor.clone()));
        }
        if histories.is_empty() {
            ui.weak("No saved conversations for this agent and workspace.");
        }
        ScrollArea::vertical()
            .id_salt(("history-list", recent))
            .show(ui, |ui| {
                for entry in histories {
                    let provider = connected.filter(|thread| {
                        thread.capabilities.as_ref().is_some_and(|caps| caps.delete)
                            && !self.conversations.iter().any(|open| {
                                open.session.as_ref() == Some(&entry.id)
                                    && open.profile == entry.agent
                            })
                    });
                    ui.horizontal(|ui| {
                        let width = ui.available_width() - 44.0;
                        let title = ui
                            .scope(|ui| {
                                ui.set_max_width(width.max(80.0));
                                ui.add(Button::new(&entry.title).wrap())
                            })
                            .inner;
                        if title.clicked() {
                            open = Some(entry.clone());
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(14.0);
                            if button(ui, "×", "Delete conversation from history")
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                delete = Some((
                                    entry.id.clone(),
                                    entry.title.clone(),
                                    provider.map(|thread| thread.key),
                                ));
                            }
                        });
                    });
                    if !entry.resumable {
                        ui.weak("Cached transcript");
                    }
                }
            });
        let removal = root.filter(|_| clear || delete.is_some()).map(|workspace| {
            let (entry, provider) =
                delete.map_or((None, None), |(id, title, key)| (Some((id, title)), key));
            Dialog::RemoveHistory {
                workspace: workspace.clone(),
                agent: self.agent.clone(),
                entry,
                provider,
            }
        });
        if let Some((key, cursor)) = list {
            self.send_agent(key, Command::History(cursor));
        }
        if let Some(entry) = open {
            let result = self.new_conversation(Some(entry));
            self.report(result);
        }
        if let Some(dialog) = removal {
            self.show_dialog(dialog);
        }
    }

    fn open_agent_link(&mut self, link: String) {
        if link.starts_with("https://") || link.starts_with("http://") {
            self.show_dialog(Dialog::Link(link));
        } else if let Some(workspace) = &self.workspace
            && let Some((path, line)) = parse_link(&link, &workspace.root)
        {
            let result = self.open_doc(path, line);
            self.report(result);
        } else {
            self.fail("Unsupported link");
        }
    }
}

fn conversation_panel(
    ui: &mut Ui,
    thread: &mut Conversation,
    workspace: Option<&Path>,
    action: &mut Option<Action>,
) {
    let key = thread.key;
    if thread.native_codex {
        let plan = thread
            .settings
            .iter()
            .any(|setting| setting.id == "plan" && setting.current == true);
        if plan || thread.draft.ide_context {
            ui.horizontal_wrapped(|ui| {
                if plan {
                    ui.weak("Plan mode");
                }
                if thread.draft.ide_context {
                    ui.weak("IDE context on");
                }
            });
        }
    }
    if let Some(error) = &thread.error {
        let color = if thread.auth_required {
            ui.visuals().warn_fg_color
        } else {
            ui.visuals().error_fg_color
        };
        ui.colored_label(color, error);
    }
    ScrollArea::vertical()
        .id_salt(("transcript", key))
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .show(ui, |ui| {
            render_transcript(ui, thread, workspace, action);
            if !thread.terminals.is_empty() {
                egui::CollapsingHeader::new("Client terminal output")
                    .show(ui, |ui| {
                        for (id, (output, exit)) in &thread.terminals {
                            egui::CollapsingHeader::new(format!(
                                "{id} · {}",
                                exit.as_deref().unwrap_or("Output")
                            ))
                            .show(ui, |ui| {
                                console_output(ui, output);
                            })
                            .header_response
                            .on_hover_cursor(CursorIcon::PointingHand);
                        }
                    })
                    .header_response
                    .on_hover_cursor(CursorIcon::PointingHand);
            }
        });
}

fn render_transcript(
    ui: &mut Ui,
    thread: &mut Conversation,
    workspace: Option<&Path>,
    action: &mut Option<Action>,
) {
    let transcript = &thread.transcript;
    let messages = &transcript.messages;
    let mut start = messages.len().saturating_sub(thread.history_visible);
    while start > 0 && messages[start - 1].turn == messages[start].turn {
        start -= 1;
    }
    if start > 0 && ui.button("Show earlier messages").clicked() {
        thread.history_visible += 20;
        ui.ctx().request_repaint();
    }
    while start < messages.len() {
        let turn = messages[start].turn;
        let end = start
            + messages
                .range(start..)
                .take_while(|item| item.turn == turn)
                .count();
        render_turn(ui, thread, start..end, turn, workspace, action);
        start = end;
    }
    if messages
        .back()
        .is_none_or(|item| item.turn != transcript.turn)
        && (transcript.active
            || transcript.changes.contains_key(&transcript.turn)
            || transcript
                .tools
                .iter()
                .any(|tool| tool.turn == transcript.turn))
    {
        render_turn(ui, thread, start..start, transcript.turn, workspace, action);
    }
}

fn render_turn(
    ui: &mut Ui,
    thread: &Conversation,
    range: Range<usize>,
    turn: u64,
    workspace: Option<&Path>,
    action: &mut Option<Action>,
) {
    let transcript = &thread.transcript;
    let messages = transcript.messages.range(range);
    let has_final = messages
        .clone()
        .any(|item| item.phase == MessagePhase::FinalAnswer && item.is_reply());
    let working = transcript.active && turn == transcript.turn && !has_final;
    let has_activity = messages.clone().any(Message::is_activity)
        || transcript.tools.iter().any(|tool| tool.turn == turn)
        || (turn == transcript.turn
            && transcript
                .plan
                .as_array()
                .is_some_and(|plan| !plan.is_empty()));

    ui.push_id(turn, |ui| {
        for (index, message) in messages
            .clone()
            .enumerate()
            .filter(|(_, item)| item.role == Role::User)
        {
            let images = transcript.images.get(&turn).map_or(&[][..], Vec::as_slice);
            ui.push_id(("prompt", index), |ui| {
                user_bubble(ui, message, images, action)
            });
        }

        if working {
            ui.weak("Thinking…");
            if has_activity {
                render_activity(ui, thread, turn, messages.clone(), action);
            }
            ui.add_space(6.0);
        }

        let replies = messages
            .clone()
            .enumerate()
            .filter(|(_, message)| message.is_reply());
        let last_reply = replies.clone().next_back().map(|(index, _)| index);
        for (index, message) in replies {
            ui.push_id(("reply", index), |ui| {
                let top = ui.next_widget_position();
                render_message(ui, &message.text, action);
                let hover_area = egui::Rect::from_min_max(
                    top,
                    egui::pos2(
                        ui.max_rect().right(),
                        ui.next_widget_position().y + MESSAGE_ACTION_HEIGHT,
                    ),
                );
                let final_reply = message.phase == MessagePhase::FinalAnswer
                    || (!has_final && Some(index) == last_reply);
                let has_reasoning = !working && has_activity && final_reply;
                let popup_id = ui.make_persistent_id("reasoning");
                let hovered = ui.rect_contains_pointer(hover_area);
                let popup_open = has_reasoning && egui::Popup::is_id_open(ui.ctx(), popup_id);
                message_actions(
                    ui,
                    Layout::left_to_right(Align::Center),
                    hovered || popup_open,
                    |ui| {
                        if !hovered {
                            // Keep the popup anchored while the pointer is outside the message.
                            ui.set_invisible();
                        }
                        if message_button(ui, MessageIcon::Copy).clicked() {
                            ui.ctx().copy_text(message.text.clone());
                        }
                        if has_reasoning {
                            let response = message_button(ui, MessageIcon::Reasoning);
                            activity_popup(
                                &response,
                                popup_id,
                                thread,
                                turn,
                                messages.clone(),
                                action,
                            );
                        }
                    },
                );
            });
            ui.add_space(8.0);
        }

        if !working && has_activity && last_reply.is_none() {
            let response = message_button(ui, MessageIcon::Reasoning);
            let popup_id = egui::Popup::default_response_id(&response);
            activity_popup(&response, popup_id, thread, turn, messages, action);
            ui.add_space(8.0);
        }

        if (turn != transcript.turn || !transcript.active)
            && let Some(changes) = transcript
                .changes
                .get(&turn)
                .filter(|changes| !changes.files.is_empty())
        {
            changes_card(ui, changes, turn, workspace, action);
        }
    });
}

fn changes_card(
    ui: &mut Ui,
    changes: &TurnChanges,
    turn: u64,
    workspace: Option<&Path>,
    action: &mut Option<Action>,
) {
    const PREVIEW: usize = 3;
    let count = changes.files.len();
    let (added, removed) = changes.files.iter().fold((0, 0), |(added, removed), file| {
        (added + file.added, removed + file.removed)
    });
    let edge = ui.visuals().widgets.noninteractive.bg_stroke;
    Frame::NONE
        .fill(ui.visuals().window_fill)
        .stroke(edge)
        .corner_radius(7)
        .inner_margin(Margin::symmetric(9, 7))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.strong(if count == 1 {
                        "1 changed file".into()
                    } else {
                        format!("{count} changed files")
                    });
                    diff_counts(ui, added, removed);
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("View changes").clicked() {
                        *action = Some(Action::ReviewChanges { turn, file: 0 });
                    }
                });
            });
            ui.separator();
            let id = ui.make_persistent_id("all-changed-files");
            let expanded = ui.data(|data| data.get_temp::<bool>(id)).unwrap_or(false);
            for (index, file) in changes
                .files
                .iter()
                .take(if expanded { count } else { PREVIEW })
                .enumerate()
            {
                let path = file.path_in(workspace).display().to_string();
                ui.horizontal(|ui| {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        diff_counts(ui, file.added, file.removed);
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            if ui
                                .add(Button::new(&path).frame(false).truncate())
                                .on_hover_text(&path)
                                .clicked()
                            {
                                *action = Some(Action::ReviewChanges { turn, file: index });
                            }
                        });
                    });
                });
            }
            if count > PREVIEW {
                let label = if expanded {
                    "Show fewer files".into()
                } else if count == PREVIEW + 1 {
                    "Show 1 more file".into()
                } else {
                    format!("Show {} more files", count - PREVIEW)
                };
                if ui.small_button(label).clicked() {
                    ui.data_mut(|data| data.insert_temp(id, !expanded));
                }
            }
        });
    ui.add_space(8.0);
}

pub(super) fn diff_counts(ui: &mut Ui, added: usize, removed: usize) {
    use similar::ChangeTag;

    ui.horizontal(|ui| {
        let mut counts = [
            (format!("+{added}"), ChangeTag::Insert),
            (format!("−{removed}"), ChangeTag::Delete),
        ];
        if ui.layout().prefer_right_to_left() {
            counts.reverse();
        }
        for (label, tag) in counts {
            ui.label(
                RichText::new(label)
                    .size(11.0)
                    .color(super::workbench::diff_color(ui, tag)),
            );
        }
    });
}

fn user_bubble(ui: &mut Ui, message: &Message, images: &[SentImage], action: &mut Option<Action>) {
    let bubble = ui
        .with_layout(Layout::right_to_left(Align::Min), |ui| {
            let width = ui.available_width() * 0.8;
            ui.allocate_ui_with_layout(egui::vec2(width, 0.0), Layout::top_down(Align::Max), |ui| {
                Frame::NONE
                    .fill(ui.visuals().faint_bg_color)
                    .corner_radius(10)
                    .inner_margin(Margin::symmetric(11, 8))
                    .show(ui, |ui| {
                        for image in images {
                            let texture = &image.thumbnail;
                            let size = texture.resolution_vec2();
                            let scale = (ui.available_width() / size.x).min(1.0);
                            let thumbnail = egui::Image::new((texture.id(), size * scale))
                                .sense(egui::Sense::click());
                            if ui
                                .add(thumbnail)
                                .on_hover_text(format!("Preview {}", image.stored.label))
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .clicked()
                            {
                                *action = Some(Action::PreviewSentImage(image.clone()));
                            }
                        }
                        if images.is_empty() || message.text != "[Image]" {
                            render_message(ui, &message.text, action);
                        }
                    })
                    .response
                    .rect
            })
            .inner
        })
        .inner;
    let controls = egui::Rect::from_min_max(
        egui::pos2(bubble.right() - bubble.width().max(118.0), bubble.top()),
        egui::pos2(
            bubble.right(),
            ui.next_widget_position().y + MESSAGE_ACTION_HEIGHT,
        ),
    );
    let show = ui.rect_contains_pointer(controls);
    message_actions(ui, Layout::right_to_left(Align::Center), show, |ui| {
        if message_button(ui, MessageIcon::Copy).clicked() {
            ui.ctx().copy_text(message.text.clone());
        }
        if let Some(sent_at) = message.sent_at {
            ui.label(RichText::new(format_timestamp(sent_at)).small().weak());
        }
    });
    ui.add_space(4.0);
}

fn message_actions(ui: &mut Ui, layout: Layout, show: bool, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), MESSAGE_ACTION_HEIGHT),
        layout,
        |ui| {
            ui.set_min_height(MESSAGE_ACTION_HEIGHT);
            if show {
                add(ui);
            }
        },
    );
}

fn message_button(ui: &mut Ui, icon: MessageIcon) -> egui::Response {
    use egui::{Rect, Stroke, StrokeKind, pos2, vec2};

    let label = match icon {
        MessageIcon::Copy => "Copy message",
        MessageIcon::Reasoning => "View reasoning",
    };
    let response = ui
        .add(
            Button::new("")
                .min_size(vec2(28.0, MESSAGE_ACTION_HEIGHT))
                .frame(true),
        )
        .on_hover_text(label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));

    let center = response.rect.center();
    let painter = ui.painter();
    let stroke = Stroke::new(1.25, ui.style().interact(&response).fg_stroke.color);
    match icon {
        MessageIcon::Copy => {
            let front = Rect::from_center_size(center + vec2(1.75, 1.75), vec2(8.0, 10.0));
            let back = front.translate(vec2(-3.5, -3.5));
            let outline = [
                pos2(front.left(), back.bottom()),
                back.left_bottom(),
                back.left_top(),
                back.right_top(),
                pos2(back.right(), front.top()),
            ];
            for segment in outline.windows(2) {
                painter.line_segment([segment[0], segment[1]], stroke);
            }
            painter.rect_stroke(front, 1.0, stroke, StrokeKind::Middle);
        }
        MessageIcon::Reasoning => {
            let note = Rect::from_center_size(center, vec2(12.0, 14.0));
            painter.rect_stroke(note, 2.0, stroke, StrokeKind::Middle);
            for (y, right) in [(-3.0, 3.0), (0.0, 3.0), (3.0, 0.5)] {
                painter.line_segment([center + vec2(-3.0, y), center + vec2(right, y)], stroke);
            }
        }
    }
    response
}

fn format_timestamp(timestamp: u64) -> String {
    let seconds = timestamp % 86_400;
    let (hour, minute) = (seconds / 3600, seconds / 60 % 60);
    #[cfg(unix)]
    let (hour, minute) = {
        let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
        // localtime_r writes the result to caller-owned storage.
        match libc::time_t::try_from(timestamp) {
            Ok(time) => unsafe { libc::localtime_r(&time, local.as_mut_ptr()).as_ref() }
                .map_or((hour, minute), |time| {
                    (time.tm_hour as u64, time.tm_min as u64)
                }),
            Err(_) => (hour, minute),
        }
    };
    let suffix = if hour < 12 { "AM" } else { "PM" };
    format!("{}:{minute:02} {suffix}", (hour + 11) % 12 + 1)
}

fn activity_popup<'a>(
    button: &egui::Response,
    popup_id: egui::Id,
    thread: &Conversation,
    turn: u64,
    messages: impl Iterator<Item = &'a Message>,
    action: &mut Option<Action>,
) {
    let width = button.ctx.content_rect().width().min(500.0);
    egui::Popup::menu(button)
        .id(popup_id)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(width)
        .show(|ui| {
            ScrollArea::vertical().max_height(340.0).show(ui, |ui| {
                ui.set_max_width(width);
                render_activity(ui, thread, turn, messages, action);
            });
        });
}

fn render_activity<'a>(
    ui: &mut Ui,
    thread: &Conversation,
    turn: u64,
    messages: impl Iterator<Item = &'a Message>,
    action: &mut Option<Action>,
) {
    for (index, message) in messages.enumerate().filter(|(_, item)| item.is_activity()) {
        ui.push_id(("activity", index), |ui| {
            render_message(ui, &message.text, action)
        });
    }
    if turn == thread.transcript.turn
        && let Some(plan) = thread
            .transcript
            .plan
            .as_array()
            .filter(|items| !items.is_empty())
    {
        egui::CollapsingHeader::new("Plan")
            .default_open(true)
            .show(ui, |ui| {
                for task in plan {
                    let status = task["status"].as_str().unwrap_or("pending");
                    let marker = match status {
                        "completed" => "Done",
                        "in_progress" => "In progress",
                        _ => "Pending",
                    };
                    ui.label(format!(
                        "{marker} · {}",
                        task["content"].as_str().unwrap_or_default()
                    ))
                    .on_hover_text(status);
                }
            })
            .header_response
            .on_hover_cursor(CursorIcon::PointingHand);
    }
    for tool in thread
        .transcript
        .tools
        .iter()
        .filter(|tool| tool.turn == turn)
    {
        let fields = &tool.fields;
        let title = fields["title"].as_str().unwrap_or("Tool call");
        let state = fields["status"]
            .as_str()
            .unwrap_or("pending")
            .replace('_', " ");
        let label = format!("{title} · {state}");
        egui::CollapsingHeader::new(&label)
            .id_salt(&tool.id)
            .wrap_mode(egui::TextWrapMode::Truncate)
            .show(ui, |ui| {
                if let Some(query) = fields["query"].as_str().filter(|query| !query.is_empty()) {
                    ui.label(query);
                }
                if let Some(locations) = fields["locations"].as_array() {
                    for location in locations.iter().take(32) {
                        if let Some(path) = location["path"].as_str() {
                            let link = location["line"].as_u64().map_or_else(
                                || path.to_owned(),
                                |line| format!("{path}#L{}", line.max(1)),
                            );
                            if ui.link(&link).clicked() {
                                *action = Some(Action::Link(link));
                            }
                        }
                    }
                }
                if let Some(content) = fields["content"].as_array() {
                    for block in content.iter().take(24) {
                        match block["type"].as_str().unwrap_or_default() {
                            "content" => {
                                if let Some(text) = block["content"]["text"].as_str() {
                                    render_message(ui, text, action);
                                }
                            }
                            "diff" => {
                                let path = block["path"].as_str().unwrap_or_default();
                                if ui.link(path).clicked() {
                                    *action = Some(Action::Link(path.into()));
                                }
                                egui::CollapsingHeader::new("Agent-reported diff")
                                    .show(ui, |ui| {
                                        let diff = git::text_diff(
                                            block["oldText"].as_str().unwrap_or_default(),
                                            block["newText"].as_str().unwrap_or_default(),
                                        );
                                        ScrollArea::both().max_height(210.0).show_rows(
                                            ui,
                                            19.0,
                                            diff.len(),
                                            |ui, rows| {
                                                for (tag, line) in &diff[rows] {
                                                    ui.label(
                                                        RichText::new(line).monospace().color(
                                                            super::workbench::diff_color(ui, *tag),
                                                        ),
                                                    );
                                                }
                                            },
                                        );
                                    })
                                    .header_response
                                    .on_hover_cursor(CursorIcon::PointingHand);
                            }
                            "terminal" => {
                                if let Some(id) = block["terminalId"].as_str()
                                    && let Some((output, exit)) = thread.terminals.get(id)
                                {
                                    if let Some(exit) = exit {
                                        ui.weak(exit);
                                    }
                                    console_output(ui, output);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !fields["rawOutput"].is_null() {
                    let detail = fields["rawOutput"]
                        .as_str()
                        .map_or_else(|| fields["rawOutput"].to_string(), str::to_owned);
                    console_output(ui, &detail);
                }
            })
            .header_response
            .on_hover_cursor(CursorIcon::PointingHand)
            .on_hover_text(label);
    }
}

fn setting_label(setting: &Setting) -> &str {
    setting
        .choices
        .iter()
        .find(|choice| choice.value == setting.current)
        .map_or(setting.label.as_str(), |choice| choice.label.as_str())
}

fn model_picker(
    ui: &mut Ui,
    key: Option<u64>,
    settings: &[Setting],
    enabled: bool,
    open: bool,
) -> Option<Action> {
    let model = model_setting(settings, "model");
    let effort = model_setting(settings, "reasoning");
    let speed = model_setting(settings, "fast");
    let extra = |setting: &&Setting| {
        model_category(setting) == "model_config"
            || (matches!(model_category(setting), "model" | "thought_level" | "speed")
                && [model, effort, speed]
                    .into_iter()
                    .flatten()
                    .all(|primary| primary.id != setting.id))
    };
    if model.is_none()
        && effort.is_none()
        && speed.is_none()
        && !settings
            .iter()
            .any(|setting| model_category(setting) == "model_config")
    {
        return None;
    }
    let label = match (model, effort) {
        (Some(model), Some(effort)) => {
            format!("{} · {}", setting_label(model), setting_label(effort))
        }
        (Some(setting), None) | (None, Some(setting)) => setting_label(setting).to_owned(),
        _ => "Model".into(),
    };
    let label = match speed {
        Some(setting) if setting.current == true => format!("{label} · Fast"),
        Some(setting) if setting.current.is_string() => {
            format!("{label} · {}", setting_label(setting))
        }
        _ => label,
    };
    if ui.available_size_before_wrap().x < 175.0 {
        ui.end_row();
    }
    let trigger = ui
        .add_enabled(enabled, Button::new(&label).truncate())
        .on_hover_text("Model, reasoning effort, and speed");
    let popup = egui::Popup::menu(&trigger)
        .align(egui::RectAlign::TOP_END)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .width(235.0);
    let id = egui::Popup::default_response_id(&trigger);
    if !enabled {
        egui::Popup::close_id(ui.ctx(), id);
        return None;
    }
    if open {
        egui::Popup::open_id(ui.ctx(), id);
    }
    popup
        .show(|ui| {
            let mut action = None;
            if let Some(model) = model {
                ui.weak("Model");
                ScrollArea::vertical().max_height(165.0).show(ui, |ui| {
                    for choice in &model.choices {
                        if ui
                            .add(
                                Button::selectable(choice.value == model.current, &choice.label)
                                    .truncate(),
                            )
                            .on_hover_text(&choice.description)
                            .clicked()
                        {
                            action = Some(Action::Setting(model.id.clone(), choice.value.clone()));
                        }
                    }
                });
            }
            if let Some(effort) = effort {
                if model.is_some() {
                    ui.separator();
                }
                ui.weak("Reasoning effort");
                ui.horizontal_wrapped(|ui| {
                    for choice in &effort.choices {
                        if ui
                            .selectable_label(choice.value == effort.current, &choice.label)
                            .on_hover_text(&choice.description)
                            .clicked()
                        {
                            action = Some(Action::Setting(effort.id.clone(), choice.value.clone()));
                        }
                    }
                });
            }
            if let Some(speed) = speed {
                if model.is_some() || effort.is_some() {
                    ui.separator();
                }
                if let Some(fast) = speed.current.as_bool() {
                    if ui
                        .selectable_label(fast, &speed.label)
                        .on_hover_text(&speed.description)
                        .clicked()
                    {
                        action = Some(Action::Setting(speed.id.clone(), Value::Bool(!fast)));
                    }
                } else if let Some(choice) = setting_picker(ui, key, speed, true) {
                    action = Some(choice);
                }
            }
            for setting in settings.iter().filter(extra) {
                if let Some(choice) = setting_picker(ui, key, setting, true) {
                    action = Some(choice);
                }
            }
            action
        })
        .and_then(|response| response.inner)
}

fn setting_picker(
    ui: &mut Ui,
    key: Option<u64>,
    setting: &Setting,
    enabled: bool,
) -> Option<Action> {
    let width = match setting.category.as_str() {
        "model" => 94.0,
        "thought_level" => 54.0,
        _ => 100.0,
    };
    if ui.available_size_before_wrap().x < width {
        ui.end_row();
    }
    let label = setting_label(setting);
    ui.add_enabled_ui(enabled, |ui| {
        let picker = egui::ComboBox::from_id_salt((key, &setting.id))
            .selected_text(label)
            .width(width)
            .truncate()
            .show_ui(ui, |ui| {
                ui.weak(&setting.label);
                setting.choices.iter().find_map(|choice| {
                    ui.selectable_label(choice.value == setting.current, &choice.label)
                        .on_hover_text(&choice.description)
                        .clicked()
                        .then(|| Action::Setting(setting.id.clone(), choice.value.clone()))
                })
            });
        picker.response.on_hover_cursor(CursorIcon::PointingHand);
        picker.inner.flatten()
    })
    .inner
}

fn render_message(ui: &mut Ui, text: &str, action: &mut Option<Action>) {
    let mut link = None;
    markdown::render(ui, text, &mut link);
    if let Some(link) = link {
        *action = Some(Action::Link(link));
    }
}

fn console_output(ui: &mut Ui, output: &str) {
    let output: String = output
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
        .take(16 * 1024)
        .collect();
    ScrollArea::both().max_height(170.0).show(ui, |ui| {
        ui.monospace(output);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicking_a_sent_thumbnail_requests_the_image_preview() {
        let ctx = egui::Context::default();
        let image = SentImage {
            stored: crate::agents::events::StoredImage {
                id: "test".into(),
                label: "Screenshot.png".into(),
                data: Default::default(),
            },
            thumbnail: ctx.load_texture(
                "sent thumbnail",
                egui::ColorImage::filled([64, 34], egui::Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
        };
        let message = Message::new(Role::User, "[Image]".into(), None);
        let mut action = None;
        let mut render = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| user_bubble(ui, &message, std::slice::from_ref(&image), &mut action),
            );
            output.textures_delta.clear();
            ctx.tessellate(output.shapes, output.pixels_per_point)
        };

        let position = render(Vec::new())
            .iter()
            .find_map(|item| match &item.primitive {
                egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == image.thumbnail.id() => {
                    Some(mesh.calc_bounds().center())
                }
                _ => None,
            })
            .expect("sent thumbnail should be painted");

        for pressed in [true, false] {
            render(vec![
                egui::Event::PointerMoved(position),
                egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        assert!(
            matches!(action, Some(Action::PreviewSentImage(image)) if image.stored.label == "Screenshot.png")
        );
    }

    #[test]
    fn attachment_thumbnails_align_and_wrap() {
        let ctx = egui::Context::default();
        let mut draft = Draft::default();
        for index in 0..5 {
            let texture = ctx.load_texture(
                "test thumbnail",
                egui::ColorImage::filled([64, 34], egui::Color32::WHITE),
                egui::TextureOptions::LINEAR,
            );
            draft.attachments.push(Attachment::Image {
                label: format!("Image {index}"),
                mime: "image/png".into(),
                data: Vec::new(),
            });
            draft.previews.push((index, texture));
        }

        for (width, images_per_row) in [(650.0, 5), (300.0, 2)] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 300.0),
                    )),
                    ..Default::default()
                },
                |ui| attachment_chips(ui, &mut draft, false, &mut None),
            );
            output.textures_delta.clear();
            let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
            let positions: Vec<_> = draft
                .previews
                .iter()
                .map(|(_, texture)| {
                    primitives
                        .iter()
                        .find_map(|item| match &item.primitive {
                            egui::epaint::Primitive::Mesh(mesh)
                                if mesh.texture_id == texture.id() =>
                            {
                                Some(mesh.calc_bounds().min)
                            }
                            _ => None,
                        })
                        .expect("thumbnail should be painted")
                })
                .collect();

            for row in positions.chunks(images_per_row) {
                assert!(
                    row.iter().all(|position| position.y == row[0].y),
                    "{width}: {positions:?}"
                );
                assert!(row.windows(2).all(|pair| pair[0].x < pair[1].x));
            }
            if images_per_row < positions.len() {
                assert!(positions[images_per_row].y > positions[0].y);
                assert_eq!(positions[images_per_row].x, positions[0].x);
            }
        }
    }
}
