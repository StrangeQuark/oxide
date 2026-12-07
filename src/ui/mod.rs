mod agent;
mod dialogs;
mod markdown;
mod workbench;

use crate::app::{Dialog, Ide, Sidebar};
use eframe::egui::{
    self, Button, Color32, Frame, Key, Margin, Modifiers, Panel, RichText, Ui, Vec2,
};

pub fn accent(ui: &Ui) -> Color32 {
    ui.visuals().hyperlink_color
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).strong());
}

pub fn button(ui: &mut Ui, text: &str, tip: &str) -> egui::Response {
    ui.add(Button::new(text).frame(false)).on_hover_text(tip)
}

pub fn primary(ui: &mut Ui, text: &str) -> egui::Response {
    let bg = if ui.visuals().dark_mode {
        Color32::from_rgb(49, 91, 89)
    } else {
        Color32::from_rgb(205, 235, 227)
    };
    ui.add(Button::new(RichText::new(text).strong()).fill(bg))
}

impl Ide {
    pub fn render(&mut self, ui: &mut Ui) {
        self.shortcuts(ui);
        Panel::top("menu")
            .exact_size(39.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(ui.visuals().extreme_bg_color)
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| self.menu(ui));
        Panel::bottom("status")
            .exact_size(25.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(ui.visuals().extreme_bg_color)
                    .inner_margin(Margin::symmetric(8, 1)),
            )
            .show(ui, |ui| self.status_bar(ui));
        if self.prefs.explorer {
            let panel = Panel::left("explorer")
                .default_size(self.prefs.explorer_width)
                .min_size(170.0)
                .max_size(440.0)
                .resizable(true)
                .frame(
                    Frame::NONE
                        .fill(ui.visuals().panel_fill)
                        .inner_margin(Margin::symmetric(8, 7)),
                );
            let width = panel
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .selectable_label(self.sidebar == Sidebar::Files, "Explorer")
                            .clicked()
                        {
                            self.sidebar = Sidebar::Files;
                        }
                        if ui
                            .selectable_label(self.sidebar == Sidebar::Git, "Source Control")
                            .clicked()
                        {
                            self.sidebar = Sidebar::Git;
                        }
                    });
                    ui.add_space(6.0);
                    match self.sidebar {
                        Sidebar::Files => self.explorer(ui),
                        Sidebar::Git => self.source_control(ui),
                    }
                })
                .response
                .rect
                .width();
            if (self.prefs.explorer_width - width).abs() > 1.0 {
                self.prefs.explorer_width = width;
                self.schedule_save();
            }
        }
        if self.prefs.assistant {
            let panel = Panel::right("assistant")
                .default_size(self.prefs.assistant_width)
                .min_size(300.0)
                .max_size(680.0)
                .resizable(true)
                .frame(
                    Frame::NONE
                        .fill(ui.visuals().panel_fill)
                        .inner_margin(Margin::symmetric(10, 8)),
                );
            let width = panel
                .show(ui, |ui| self.assistant_panel(ui))
                .response
                .rect
                .width();
            if (self.prefs.assistant_width - width).abs() > 1.0 {
                self.prefs.assistant_width = width;
                self.schedule_save();
            }
        }
        if self.prefs.terminal {
            let panel = Panel::bottom("terminal")
                .default_size(self.prefs.terminal_height)
                .min_size(125.0)
                .max_size(500.0)
                .resizable(true)
                .frame(
                    Frame::NONE
                        .fill(ui.visuals().panel_fill)
                        .inner_margin(Margin::symmetric(7, 6)),
                );
            let height = panel
                .show(ui, |ui| self.terminal_panel(ui))
                .response
                .rect
                .height();
            if (self.prefs.terminal_height - height).abs() > 1.0 {
                self.prefs.terminal_height = height;
                self.schedule_save();
            }
        }
        for (index, terminal) in self.tabs.iter().enumerate() {
            terminal.set_visible(self.prefs.terminal && self.term == index);
        }
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(ui.visuals().extreme_bg_color))
            .show(ui, |ui| self.editor_panel(ui));
        self.dialogs(ui.ctx());
        self.approvals(ui.ctx());
        self.diagnostics_window(ui.ctx());
    }

    fn menu(&mut self, ui: &mut Ui) {
        egui::MenuBar::new().ui(ui, |ui| {
            ui.label(RichText::new("Oxide").color(accent(ui)).size(19.0).strong());
            ui.separator();
            ui.menu_button("File", |ui| {
                if ui.button("Open Folder…     Ctrl+O").clicked() {
                    self.choose_folder();
                    ui.close();
                }
                ui.menu_button("Recent Folders", |ui| {
                    let recent = self.prefs.recent.clone();
                    if recent.is_empty() {
                        ui.weak("No recent folders");
                    }
                    for folder in recent {
                        if ui.button(folder.display().to_string()).clicked() {
                            self.request_workspace(folder);
                            ui.close();
                        }
                    }
                });
                ui.separator();
                if ui
                    .add_enabled(
                        self.workspace.is_some(),
                        Button::new("Quick Open…     Ctrl+P"),
                    )
                    .clicked()
                {
                    self.quick();
                    ui.close();
                }
                if ui
                    .add_enabled(self.selected.is_some(), Button::new("Save     Ctrl+S"))
                    .clicked()
                {
                    self.save_file(false);
                    ui.close();
                }
                if ui
                    .add_enabled(
                        self.selected.is_some(),
                        Button::new("Save All     Ctrl+Shift+S"),
                    )
                    .clicked()
                {
                    self.save_file(true);
                    ui.close();
                }
                if ui.button("Quit").clicked() {
                    if self.has_pending_work() {
                        self.show_dialog(Dialog::Quit);
                    } else {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    ui.close();
                }
            });
            ui.menu_button("Edit", |ui| {
                if ui
                    .add_enabled(
                        self.selected.is_some(),
                        Button::new("Find and Replace     Ctrl+F"),
                    )
                    .clicked()
                {
                    self.find = Some(Default::default());
                    ui.close();
                }
                if ui
                    .add_enabled(
                        self.selected.is_some(),
                        Button::new("Go to Line…     Ctrl+G"),
                    )
                    .clicked()
                {
                    self.show_dialog(Dialog::Line {
                        input: String::new(),
                    });
                    ui.close();
                }
                if ui
                    .add_enabled(
                        self.workspace.is_some(),
                        Button::new("Search Workspace…     Ctrl+Shift+F"),
                    )
                    .clicked()
                {
                    self.show_dialog(Dialog::Search {
                        query: String::new(),
                        regex: false,
                    });
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                let mut changed = ui.checkbox(&mut self.prefs.explorer, "Explorer").changed();
                changed |= ui
                    .checkbox(&mut self.prefs.assistant, "Assistant")
                    .changed();
                changed |= ui.checkbox(&mut self.prefs.terminal, "Terminal").changed();
                if ui.checkbox(&mut self.prefs.dark, "Dark theme").changed() {
                    self.style();
                    changed = true;
                }
                if ui.button("Agents").clicked() {
                    self.show_dialog(Dialog::Agents);
                    ui.close();
                }
                if ui.button("Diagnostics").clicked() {
                    self.diagnostics = true;
                    ui.close();
                }
                if changed {
                    self.schedule_save();
                }
            });
            ui.menu_button("Terminal", |ui| {
                if ui
                    .add_enabled(self.workspace.is_some(), Button::new("New Terminal"))
                    .clicked()
                {
                    let result = self.new_terminal();
                    self.report(result);
                    ui.close();
                }
                if ui
                    .add_enabled(self.workspace.is_some(), Button::new("Toggle     Ctrl+`"))
                    .clicked()
                {
                    self.toggle_terminal();
                    ui.close();
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .selectable_label(self.prefs.assistant, "Assistant")
                    .on_hover_text("Ctrl+Shift+A")
                    .clicked()
                {
                    self.prefs.assistant = !self.prefs.assistant;
                    self.schedule_save();
                }
                if let Some(folder) = &self.workspace
                    && ui
                        .add(Button::new(crate::editor::label(&folder.root)).frame(false))
                        .on_hover_text(folder.root.display().to_string())
                        .clicked()
                {
                    self.choose_folder();
                }
            });
        });
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let trusted = self.trusted();
            if self.workspace.is_some()
                && button(
                    ui,
                    if trusted {
                        "Trusted"
                    } else {
                        "Workspace Trust"
                    },
                    "Manage this workspace’s agent access",
                )
                .clicked()
            {
                self.show_dialog(Dialog::Trust);
            }
            if self.git.repository && button(ui, &self.git.branch, "Show source control").clicked()
            {
                self.sidebar = Sidebar::Git;
                self.prefs.explorer = true;
                self.schedule_save();
            }
            if !self.questions.is_empty()
                && button(
                    ui,
                    &format!("{} pending", self.questions.len()),
                    "Show pending agent interaction",
                )
                .clicked()
            {
                self.prefs.assistant = true;
            }
            ui.separator();
            if ui
                .add(egui::Label::new(RichText::new(&self.status).weak().small()).truncate())
                .on_hover_text(self.detail.as_deref().unwrap_or(&self.status))
                .clicked()
            {
                self.diagnostics = true;
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if button(ui, "Diagnostics", "IDE and subprocess resource usage").clicked() {
                    self.diagnostics = true;
                }
                if let Some(doc) = self.selected.and_then(|index| self.docs.get(index)) {
                    let caret = doc.selection.as_ref().map_or(0, |selection| selection.end);
                    let (line, col) =
                        doc.text
                            .chars()
                            .take(caret)
                            .fold((1, 1), |(line, col), char| {
                                if char == '\n' {
                                    (line + 1, 1)
                                } else {
                                    (line, col + 1)
                                }
                            });
                    ui.label(
                        RichText::new(if doc.preview.is_some() {
                            "Read-only".into()
                        } else {
                            format!("Ln {line}, Col {col}   UTF-8")
                        })
                        .weak()
                        .small(),
                    );
                }
            });
        });
    }

    fn shortcuts(&mut self, ui: &Ui) {
        let command = Modifiers::COMMAND;
        let shifted = Modifiers::COMMAND | Modifiers::SHIFT;
        let take = |mods, key| ui.input_mut(|input| input.consume_key(mods, key));
        if self.dialog.is_some() || !self.questions.is_empty() {
            return;
        }
        if take(command, Key::O) {
            self.choose_folder();
        }
        if take(shifted, Key::A) {
            self.prefs.assistant = true;
            self.focus_prompt = true;
            self.schedule_save();
        }
        if self.workspace.is_none() {
            return;
        }
        if take(shifted, Key::Backtick) {
            let result = self.new_terminal();
            self.report(result);
        } else if take(command, Key::Backtick) {
            self.toggle_terminal();
        }
        let terminal = self.tabs.get(self.term).is_some_and(|term| {
            self.prefs.terminal
                && ui.ctx().memory(|memory| {
                    memory.focused().is_some_and(|id| {
                        let _ = term;
                        // The terminal records its own focus each frame.
                        self.terminal_focused(ui, id)
                    })
                })
        });
        if terminal {
            return;
        }
        if take(command, Key::P) {
            self.quick();
        }
        if take(shifted, Key::S) {
            self.save_file(true);
        } else if take(command, Key::S) {
            self.save_file(false);
        }
        if take(shifted, Key::F) {
            self.show_dialog(Dialog::Search {
                query: String::new(),
                regex: false,
            });
        } else if take(command, Key::F) && self.selected.is_some() {
            self.find = Some(Default::default());
        }
        if take(command, Key::G) && self.selected.is_some() {
            self.show_dialog(Dialog::Line {
                input: String::new(),
            });
        }
        if take(command, Key::W)
            && let Some(index) = self.selected
        {
            self.close_file(index, false);
        }
        if take(command, Key::Tab) && !self.docs.is_empty() {
            self.selected = Some((self.selected.unwrap_or(0) + 1) % self.docs.len());
            self.schedule_save();
        }
    }

    fn terminal_focused(&self, ui: &Ui, id: egui::Id) -> bool {
        ui.ctx()
            .data(|data| data.get_temp::<egui::Id>(egui::Id::unique("focused-pty")) == Some(id))
    }

    fn diagnostics_window(&mut self, ctx: &egui::Context) {
        if !self.diagnostics {
            return;
        }
        let mut open = self.diagnostics;
        egui::Window::new("Diagnostics").open(&mut open).default_size(Vec2::new(470.0, 300.0))
            .show(ctx, |ui| {
                if !cfg!(target_os = "linux") { ui.weak("Process memory metrics are available on Linux."); }
                else if let Some((_, metrics, cpu)) = &self.metrics {
                    egui::Grid::new("metrics").num_columns(3).striped(true).show(ui, |ui| {
                        ui.strong("Process"); ui.strong("PSS"); ui.strong("RSS"); ui.end_row();
                        ui.label("Oxide"); ui.label(mib(metrics.ide_pss)); ui.label(mib(metrics.ide_rss)); ui.end_row();
                        ui.label(format!("Descendants ({})", metrics.processes));
                        ui.label(mib(metrics.external_pss)); ui.label(mib(metrics.external_rss)); ui.end_row();
                        for (agent, pid, pss, rss) in &metrics.agents {
                            ui.label(format!("{agent} ({pid})")); ui.label(mib(*pss)); ui.label(mib(*rss)); ui.end_row();
                        }
                    });
                    ui.label(format!("Oxide CPU · {cpu:.2}% of one logical CPU"));
                    ui.weak("PSS apportions shared pages. Summed RSS includes shared pages per process.");
                } else { ui.spinner(); }
                ui.separator();
                ui.label(format!("Configuration · {}", self.locations.config.display()));
                ui.label(format!("State · {}", self.locations.state.display()));
                if let Some(error) = &self.detail {
                    egui::CollapsingHeader::new("Last operation details").show(ui, |ui| { ui.monospace(error); });
                }
                if let Some(index) = self.thread.and_then(|key| self.thread_index(key)) {
                    let thread = &self.conversations[index];
                    if !thread.unknown.is_empty() {
                        ui.weak(format!("Unsupported ACP updates · {}", thread.unknown.iter().cloned().collect::<Vec<_>>().join(", ")));
                    }
                }
                for tab in &self.tabs {
                    if let Some(pid) = tab.pid() { ui.weak(format!("{} · PID {pid}", tab.label)); }
                }
            });
        self.diagnostics = open;
    }
}

fn mib(kib: u64) -> String {
    format!("{:.1} MiB", kib as f64 / 1024.0)
}
