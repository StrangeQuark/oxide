use super::{accent, button, dialogs::parse_link, heading, markdown, primary};
use crate::{
    agents::{
        backend::{Attachment, Command},
        events::{HistoryItem, Role},
    },
    app::{CodexAccount, Dialog, Ide},
    editor, git,
    workspace::Edit,
};
use eframe::egui::{
    self, Align, Button, Frame, Key, Layout, Margin, Panel, RichText, ScrollArea, TextEdit, Ui,
};
use serde_json::Value;
use std::path::PathBuf;

enum Action {
    Send,
    Stop,
    Connect,
    Disconnect,
    Auth(String),
    TerminalAuth(crate::agents::events::AuthTerminal),
    Setting(String, Value),
    Version,
    Attach(bool),
    Image,
    Mention(PathBuf),
    Link(String),
    Review(Edit),
    Git,
}

impl Ide {
    pub fn assistant_panel(&mut self, ui: &mut Ui) {
        let mut start = false;
        let mut needs_codex_account = self.codex_account_needed();
        ui.horizontal(|ui| {
            heading(ui, "Assistant");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, "×", "Hide assistant").clicked() {
                    self.prefs.assistant = false;
                    self.schedule_save();
                }
                if !needs_codex_account
                    && ui.selectable_label(self.history_open, "History").clicked()
                {
                    self.history_open = !self.history_open;
                }
                if !needs_codex_account
                    && ui
                        .add_enabled(self.workspace.is_some(), Button::new("+ New"))
                        .clicked()
                {
                    start = true;
                }
            });
        });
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
                .width(155.0)
                .show_ui(ui, |ui| {
                    for spec in &self.config.agents {
                        ui.selectable_value(&mut selected, spec.id.clone(), &spec.name);
                    }
                });
            if selected != self.agent {
                self.agent = selected;
                needs_codex_account = self.codex_account_needed();
                self.thread = self
                    .conversations
                    .iter()
                    .rev()
                    .find(|thread| thread.profile == self.agent)
                    .map(|thread| thread.key);
            }
            let mut can_sign_out = false;
            if let Some(spec) = self.config.agents.iter().find(|spec| spec.id == self.agent) {
                let root = self
                    .workspace
                    .as_ref()
                    .map(|workspace| workspace.root.as_path())
                    .unwrap_or(std::path::Path::new("/"));
                let resolved = crate::agents::install::resolve(
                    &self.config,
                    &self.locations,
                    &spec.id,
                    root,
                    None,
                );
                can_sign_out = matches!(&resolved, Ok((_, true)))
                    && matches!(self.codex_account, CodexAccount::Ready);
                let label = match &resolved {
                    Ok((agent, _))
                        if agent
                            .executable
                            .starts_with(crate::agents::install::managed_root(&self.locations)) =>
                    {
                        "Installed"
                    }
                    Ok(_) => "Available locally",
                    Err(_) => "Setup needed",
                };
                ui.label(RichText::new(label).weak().small());
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if button(ui, "Agents", "Install, update, or remove agents").clicked() {
                    self.show_dialog(Dialog::Agents);
                }
                if can_sign_out
                    && ui
                        .add_enabled(
                            !self
                                .conversations
                                .iter()
                                .any(|thread| thread.native_codex && thread.busy),
                            Button::new("Sign out"),
                        )
                        .on_hover_text("Sign out of Codex in Oxide")
                        .on_disabled_hover_text("Stop the active Codex turn first")
                        .clicked()
                {
                    let result = self.sign_out_codex();
                    self.report(result);
                    needs_codex_account = self.codex_account_needed();
                }
            });
        });
        if needs_codex_account {
            ui.separator();
            self.codex_account_panel(ui);
            return;
        }
        if start {
            let result = self.new_conversation(None);
            self.report(result);
        }
        let mut close_key = None;
        if !self.conversations.is_empty() {
            ScrollArea::horizontal()
                .id_salt("conversations")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for thread in &self.conversations {
                            let title: String = thread.title.chars().take(22).collect();
                            if ui
                                .selectable_label(self.thread == Some(thread.key), title)
                                .on_hover_text(format!("{} · {}", thread.profile, thread.title))
                                .clicked()
                            {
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
            self.history_panel(ui);
            return;
        }
        let Some(key) = self.thread else {
            self.assistant_empty(ui);
            return;
        };
        let Some(index) = self.thread_index(key) else {
            return;
        };
        let spec = self
            .config
            .agents
            .iter()
            .find(|profile| profile.id == self.conversations[index].profile)
            .cloned();
        let trusted = self.trusted();
        let mut action = None;
        let workspace = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.root.clone());
        let files = self.files.as_deref().unwrap_or_default();
        let thread = &mut self.conversations[index];
        let focus = std::mem::take(&mut self.focus_prompt);
        let editor_active = self.selected.is_some();
        let selection = self
            .selected
            .and_then(|index| self.docs.get(index))
            .and_then(|doc| doc.selection.as_ref())
            .is_some_and(|range| !range.is_empty());
        let mut needs_files = false;

        Panel::bottom(("prompt-area", key))
            .resizable(false)
            .show_separator_line(true)
            .frame(
                Frame::NONE
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(Margin::symmetric(0, 6)),
            )
            .show(ui, |ui| {
                if !thread.settings.is_empty() && thread.ready {
                    ui.horizontal_wrapped(|ui| {
                        for setting in &thread.settings {
                            let value = setting
                                .choices
                                .iter()
                                .find(|choice| choice.value == setting.current)
                                .map_or(setting.label.as_str(), |choice| choice.label.as_str());
                            egui::ComboBox::from_id_salt((key, &setting.id))
                                .selected_text(value)
                                .width(100.0)
                                .show_ui(ui, |ui| {
                                    ui.weak(&setting.label);
                                    for choice in &setting.choices {
                                        if ui
                                            .add_enabled(
                                                !thread.busy,
                                                Button::selectable(
                                                    choice.value == setting.current,
                                                    &choice.label,
                                                ),
                                            )
                                            .on_hover_text(&choice.description)
                                            .clicked()
                                        {
                                            action = Some(Action::Setting(
                                                setting.id.clone(),
                                                choice.value.clone(),
                                            ));
                                        }
                                    }
                                })
                                .response
                                .on_hover_text(&setting.description);
                        }
                    });
                }
                if !thread.attachments.is_empty() {
                    let mut remove = None;
                    ui.horizontal_wrapped(|ui| {
                        for (index, attachment) in thread.attachments.iter().enumerate() {
                            let label = match attachment {
                                Attachment::Text { label, .. }
                                | Attachment::Image { label, .. } => label,
                            };
                            if ui
                                .small_button(format!("{label} ×"))
                                .on_hover_text("Remove attachment")
                                .clicked()
                            {
                                remove = Some(index);
                            }
                        }
                    });
                    if let Some(index) = remove {
                        thread.attachments.remove(index);
                    }
                }
                let response = ui.add(
                    TextEdit::multiline(&mut thread.prompt)
                        .desired_width(f32::INFINITY)
                        .desired_rows(3)
                        .char_limit(48 * 1024)
                        .hint_text("Ask the agent…  @file or /command"),
                );
                if focus {
                    response.request_focus();
                }
                if response.has_focus()
                    && ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND, Key::Enter))
                    && thread.ready
                    && !thread.busy
                {
                    action = Some(Action::Send);
                }
                if let Some(query) = thread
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
                                    .add_enabled(thread.ready, Button::new(relative.as_ref()))
                                    .clicked()
                                {
                                    action = Some(Action::Mention(path.clone()));
                                }
                            }
                        });
                    }
                } else if thread.prompt.starts_with('/')
                    && !thread.prompt.contains(char::is_whitespace)
                {
                    ui.horizontal_wrapped(|ui| {
                        for (name, description) in thread
                            .slash
                            .iter()
                            .filter(|(name, _)| {
                                name.starts_with(thread.prompt.trim_start_matches('/'))
                            })
                            .take(5)
                        {
                            if ui
                                .small_button(format!("/{name}"))
                                .on_hover_text(description)
                                .clicked()
                            {
                                thread.prompt = format!("/{name} ");
                                response.request_focus();
                                break;
                            }
                        }
                    });
                }
                ui.horizontal(|ui| {
                    ui.menu_button("Attach", |ui| {
                        if ui
                            .add_enabled(editor_active, Button::new("Active file"))
                            .clicked()
                        {
                            action = Some(Action::Attach(false));
                            ui.close();
                        }
                        if ui
                            .add_enabled(selection, Button::new("Editor selection"))
                            .clicked()
                        {
                            action = Some(Action::Attach(true));
                            ui.close();
                        }
                        let image = thread.capabilities.as_ref().is_some_and(|caps| caps.image);
                        if ui
                            .add_enabled(image, Button::new("Image…"))
                            .on_hover_text(if image {
                                "Attach a PNG or JPEG"
                            } else {
                                "The agent must advertise image support"
                            })
                            .clicked()
                        {
                            action = Some(Action::Image);
                            ui.close();
                        }
                    });
                    if thread.busy {
                        ui.spinner();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if thread.busy {
                            if ui.button("Stop").clicked() {
                                action = Some(Action::Stop);
                            }
                        } else if !thread.ready && !thread.online {
                            if primary(
                                ui,
                                if trusted {
                                    "Connect"
                                } else {
                                    "Trust workspace"
                                },
                            )
                            .clicked()
                            {
                                action = Some(Action::Connect);
                            }
                        } else if ui
                            .add_enabled(
                                thread.ready && !thread.prompt.trim().is_empty(),
                                Button::new("Send"),
                            )
                            .on_hover_text("Ctrl+Enter")
                            .clicked()
                        {
                            action = Some(Action::Send);
                        }
                    });
                });
            });
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(&thread.status)
                    .small()
                    .color(if thread.auth_required {
                        ui.visuals().warn_fg_color
                    } else {
                        ui.visuals().weak_text_color()
                    }),
            );
            if !thread.version.is_empty() {
                ui.weak(RichText::new(&thread.version).small());
            }
            if thread.ready
                && let Some(caps) = &thread.capabilities
            {
                let hint = if caps.embedded {
                    "File attachments use ACP embedded resources."
                } else {
                    "File attachments use text blocks."
                };
                ui.label(
                    RichText::new(if caps.image {
                        "Images supported"
                    } else {
                        "Text context"
                    })
                    .small()
                    .weak(),
                )
                .on_hover_text(hint);
            }
        });
        if !thread.native_codex
            && thread.online
            && !thread.signing_in
            && (thread.auth_required || !thread.ready)
        {
            ui.horizontal_wrapped(|ui| {
                for method in &thread.auth {
                    if ui
                        .button(&method.label)
                        .on_hover_text(&method.description)
                        .clicked()
                    {
                        action = Some(match &method.terminal {
                            Some(method) => Action::TerminalAuth(method.clone()),
                            None => Action::Auth(method.id.clone()),
                        });
                    }
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if thread.online
                && !thread.busy
                && button(
                    ui,
                    if thread.signing_in {
                        "Cancel sign-in"
                    } else {
                        "Disconnect"
                    },
                    "Stop this agent process",
                )
                .clicked()
            {
                action = Some(Action::Disconnect);
            }
            if !thread.online
                && spec.is_some()
                && trusted
                && button(
                    ui,
                    "Check version",
                    "Run the installed agent’s version command",
                )
                .clicked()
            {
                action = Some(Action::Version);
            }
            let documentation = if thread.native_codex {
                Some("https://learn.chatgpt.com/docs/app-server")
            } else {
                spec.as_ref()
                    .and_then(|profile| profile.documentation.as_deref())
            };
            if let Some(doc) = documentation
                && ui.link("Agent setup").clicked()
            {
                action = Some(Action::Link(doc.to_owned()));
            }
        });

        ScrollArea::vertical().id_salt(("transcript", key)).auto_shrink([false, false])
            .stick_to_bottom(true).show(ui, |ui| {
                if thread.transcript.messages.len() > thread.history_visible && ui.button("Show earlier messages").clicked() {
                    thread.history_visible += 20;
                }
                let first = thread.transcript.messages.len().saturating_sub(thread.history_visible);
                for (id, message) in thread.transcript.messages.iter().enumerate().skip(first) {
                    ui.push_id(("message", id), |ui| {
                        let fill = if message.role == Role::User { ui.visuals().faint_bg_color }
                            else { ui.visuals().panel_fill };
                        Frame::NONE.fill(fill).corner_radius(5).inner_margin(Margin::symmetric(8, 5)).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(message.role.label()).color(accent(ui)).strong());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if button(ui, "Copy", "Copy message text").clicked() { ui.ctx().copy_text(message.text.clone()); }
                                });
                            });
                            if message.role == Role::Thought {
                                egui::CollapsingHeader::new("Show reasoning").show(ui, |ui|
                                    render_message(ui, &message.text, &mut action));
                            } else { render_message(ui, &message.text, &mut action); }
                        });
                    });
                }
                if thread.transcript.messages.is_empty() && !thread.busy {
                    ui.add_space(9.0);
                    ui.weak("Messages, tool activity, and change reviews appear here.");
                }
                if let Some(plan) = thread.transcript.plan.as_array().filter(|items| !items.is_empty()) {
                    egui::CollapsingHeader::new("Plan").default_open(true).show(ui, |ui| {
                        for task in plan {
                            let status = task["status"].as_str().unwrap_or("pending");
                            let marker = match status { "completed" => "Done", "in_progress" => "In progress", _ => "Pending" };
                            ui.label(format!("{marker} · {}", task["content"].as_str().unwrap_or_default())).on_hover_text(status);
                        }
                    });
                }
                for (id, fields) in &thread.transcript.tools {
                    let title = fields["title"].as_str().unwrap_or("Tool call");
                    let state = fields["status"].as_str().unwrap_or("pending").replace('_', " ");
                    egui::CollapsingHeader::new(format!("{title} · {state}")).id_salt((key, id)).show(ui, |ui| {
                        if let Some(locations) = fields["locations"].as_array() {
                            for location in locations.iter().take(32) {
                                if let Some(path) = location["path"].as_str() {
                                    let link = location["line"].as_u64().map_or_else(|| path.to_owned(),
                                        |line| format!("{path}#L{}", line.max(1)));
                                    if ui.link(&link).clicked() { action = Some(Action::Link(link)); }
                                }
                            }
                        }
                        if let Some(content) = fields["content"].as_array() {
                            for block in content.iter().take(24) {
                                match block["type"].as_str().unwrap_or_default() {
                                    "content" => {
                                        if let Some(text) = block["content"]["text"].as_str() {
                                            render_message(ui, text, &mut action);
                                        }
                                    }
                                    "diff" => {
                                        let path = block["path"].as_str().unwrap_or_default();
                                        if ui.link(path).clicked() { action = Some(Action::Link(path.into())); }
                                        egui::CollapsingHeader::new("Agent-reported diff").show(ui, |ui| {
                                            let diff = git::text_diff(block["oldText"].as_str().unwrap_or_default(),
                                                block["newText"].as_str().unwrap_or_default());
                                            ScrollArea::both().max_height(210.0).show_rows(ui, 19.0, diff.len(), |ui, rows| {
                                                for (tag, line) in &diff[rows] {
                                                    ui.label(RichText::new(line).monospace().color(super::workbench::diff_color(ui, *tag)));
                                                }
                                            });
                                        });
                                    }
                                    "terminal" => {
                                        if let Some(id) = block["terminalId"].as_str()
                                            && let Some((output, exit)) = thread.terminals.get(id) {
                                            if let Some(exit) = exit { ui.weak(exit); }
                                            console_output(ui, output);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                        if !fields["rawOutput"].is_null() {
                            let detail = fields["rawOutput"].as_str().map_or_else(|| fields["rawOutput"].to_string(), str::to_owned);
                            console_output(ui, &detail);
                        }
                    });
                }
                if !thread.terminals.is_empty() {
                    egui::CollapsingHeader::new("Client terminal output").show(ui, |ui| {
                        for (id, (output, exit)) in &thread.terminals {
                            egui::CollapsingHeader::new(format!("{id} · {}", exit.as_deref().unwrap_or("Output"))).show(ui, |ui| {
                                console_output(ui, output);
                            });
                        }
                    });
                }
                if !thread.changes.is_empty() || !thread.transcript.messages.is_empty() {
                    ui.separator();
                    if !thread.changes.is_empty() {
                        heading(ui, "Changes made through Oxide");
                        for edit in &thread.changes {
                            if ui.link(editor::label(&edit.path)).clicked() { action = Some(Action::Review(edit.clone())); }
                        }
                    }
                    if ui.link("Review workspace diff").on_hover_text("Includes edits made directly by the agent and other workspace changes").clicked() {
                        action = Some(Action::Git);
                    }
                }
            });

        if needs_files {
            self.refresh_files();
        }
        if let Some(action) = action {
            match action {
                Action::Send => {
                    let result = self.submit(key);
                    self.report(result);
                }
                Action::Stop => self.send_agent(key, Command::Stop),
                Action::Connect => {
                    let result = self.connect(key);
                    self.report(result);
                }
                Action::Disconnect => self.manager.close(key),
                Action::Auth(id) => self.authenticate_agent(key, id),
                Action::TerminalAuth(method) => self.show_dialog(Dialog::Auth { key, method }),
                Action::Setting(id, value) => self.send_agent(key, Command::Setting { id, value }),
                Action::Version => {
                    if let Some(spec) = spec {
                        self.agent_version(spec);
                    }
                }
                Action::Attach(selection) => {
                    let result = self.attach_editor(key, selection);
                    self.report(result);
                }
                Action::Image => self.choose_image(key),
                Action::Mention(path) => {
                    let result = self.attach_file(key, &path);
                    if result.is_ok()
                        && let Some(index) = self.thread_index(key)
                    {
                        let thread = &mut self.conversations[index];
                        if let Some(position) = thread.prompt.rfind('@') {
                            let rel = workspace
                                .as_ref()
                                .and_then(|root| path.strip_prefix(root).ok())
                                .unwrap_or(&path);
                            thread
                                .prompt
                                .replace_range(position.., &format!("@{} ", rel.display()));
                        }
                        self.focus_prompt = true;
                    }
                    self.report(result);
                }
                Action::Link(link) => self.open_agent_link(link),
                Action::Review(edit) => self.show_dialog(Dialog::Diff {
                    title: format!("Agent edit · {}", editor::label(&edit.path)),
                    lines: git::text_diff(edit.before.as_deref().unwrap_or_default(), &edit.after),
                    reverse: Some((key, edit)),
                }),
                Action::Git => {
                    self.prefs.explorer = true;
                    self.sidebar = crate::app::Sidebar::Git;
                    self.schedule_save();
                }
            }
        }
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

    fn assistant_empty(&mut self, ui: &mut Ui) {
        ui.add_space(15.0);
        ui.label(RichText::new("Start a conversation").strong().size(19.0));
        if let Some(workspace) = &self.workspace {
            let trusted = self.trusted();
            let mut docs = None;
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
                    ui.label("Install this agent to start a conversation.");
                    if primary(ui, "Install agent…").clicked() {
                        self.show_dialog(Dialog::InstallAgent(self.agent.clone()));
                    }
                    return;
                }
                ui.label("Install the agent and make its executable available on PATH.");
                if ui.link("Installation and sign-in").clicked() {
                    docs.clone_from(&profile.documentation);
                }
            }
            if let Some(docs) = docs {
                self.open_agent_link(docs);
            }
            ui.add_space(9.0);
            if trusted {
                if primary(ui, "New conversation").clicked() {
                    let result = self.new_conversation(None);
                    self.report(result);
                }
            } else if primary(ui, "Review workspace trust").clicked() {
                self.show_dialog(Dialog::Trust);
            }
        } else {
            ui.weak("Choose an agent and open a workspace to start.");
            if primary(ui, "Choose an agent").clicked() {
                self.show_dialog(Dialog::Agents);
            }
        }
    }

    fn history_panel(&mut self, ui: &mut Ui) {
        heading(ui, "Conversation history");
        let mut open: Option<HistoryItem> = None;
        let mut delete = None;
        let mut list = None;
        let connected = self.conversations.iter().rev().find(|thread| {
            thread.profile == self.agent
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
        let root = self.workspace.as_ref().map(|workspace| &workspace.root);
        let histories: Vec<_> = self
            .history
            .iter()
            .filter(|entry| root == Some(&entry.workspace) && entry.agent == self.agent)
            .collect();
        if histories.is_empty() {
            ui.weak("No saved conversations for this agent and workspace.");
        }
        ScrollArea::vertical().id_salt("history-list").show_rows(
            ui,
            37.0,
            histories.len(),
            |ui, rows| {
                for entry in &histories[rows] {
                    ui.horizontal(|ui| {
                        if ui.add(Button::new(&entry.title).truncate()).clicked() {
                            open = Some((*entry).clone());
                        }
                        if let Some(connected) = connected
                            && connected
                                .capabilities
                                .as_ref()
                                .is_some_and(|caps| caps.delete)
                            && !self.conversations.iter().any(|thread| {
                                thread.session.as_ref() == Some(&entry.id)
                                    && thread.profile == entry.agent
                            })
                            && button(ui, "×", "Delete session from agent history").clicked()
                        {
                            delete = Some((connected.key, entry.id.clone()));
                        }
                    });
                    if !entry.resumable {
                        ui.weak("Cached transcript");
                    }
                }
            },
        );
        if let Some((key, cursor)) = list {
            self.send_agent(key, Command::History(cursor));
        }
        if let Some(entry) = open {
            let result = self.new_conversation(Some(entry));
            self.report(result);
        }
        if let Some((key, id)) = delete {
            self.show_dialog(Dialog::DeleteSession(key, id));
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

fn render_message(ui: &mut Ui, text: &str, action: &mut Option<Action>) {
    const PREVIEW: usize = 6 * 1024;
    let mut link = None;
    if text.len() > PREVIEW {
        let start = text.ceil_char_boundary(text.len() - PREVIEW);
        let start = text[start..]
            .find('\n')
            .map_or(start, |offset| start + offset + 1);
        let full = egui::CollapsingHeader::new("Full cached message").show(ui, |ui| {
            ScrollArea::vertical()
                .id_salt("expanded-message")
                .max_height(300.0)
                .show(ui, |ui| markdown::render(ui, text, &mut link));
        });
        if full.body_response.is_none() {
            markdown::render(ui, &text[start..], &mut link);
        }
    } else {
        markdown::render(ui, text, &mut link);
    }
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
