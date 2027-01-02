mod agent;
mod dialogs;
mod diff;
mod large_editor;
mod markdown;
mod overview;
mod sidebar_icon;
mod workbench;
mod workspace_search;

use crate::{
    app::{Dialog, Ide, Sidebar},
    config::Preferences,
};
use eframe::egui::{
    self, Button, Color32, CursorIcon, Frame, Key, Margin, Modifiers, Panel, PointerButton,
    RichText, Sense, Ui, Vec2, ViewportCommand,
};
use sidebar_icon::Icon;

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

enum WindowIcon {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn window_button(ui: &mut Ui, icon: WindowIcon) -> bool {
    use egui::{Rect, Stroke, StrokeKind, pos2, vec2};

    let label = match icon {
        WindowIcon::Minimize => "Minimize window",
        WindowIcon::Maximize => "Maximize window",
        WindowIcon::Restore => "Restore window",
        WindowIcon::Close => "Close window",
    };
    let response = ui
        .add(Button::new("").min_size(vec2(32.0, 26.0)))
        .on_hover_text(label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));

    let bounds = Rect::from_center_size(response.rect.center(), Vec2::splat(14.0));
    let painter = ui.painter();
    let stroke = Stroke::new(1.4, ui.style().interact(&response).fg_stroke.color);
    match icon {
        WindowIcon::Minimize => {
            painter.line_segment([bounds.left_center(), bounds.right_center()], stroke);
        }
        WindowIcon::Maximize => {
            painter.rect_stroke(bounds, 1.0, stroke, StrokeKind::Middle);
        }
        WindowIcon::Restore => {
            let front =
                Rect::from_min_max(bounds.min + vec2(0.0, 4.0), bounds.max - vec2(4.0, 0.0));
            let back = Rect::from_min_max(bounds.min + vec2(4.0, 0.0), bounds.max - vec2(0.0, 4.0));
            let outline = [
                pos2(back.left(), front.top()),
                back.left_top(),
                back.right_top(),
                back.right_bottom(),
                pos2(front.right(), back.bottom()),
            ];
            for segment in outline.windows(2) {
                painter.line_segment([segment[0], segment[1]], stroke);
            }
            painter.rect_stroke(front, 1.0, stroke, StrokeKind::Middle);
        }
        WindowIcon::Close => {
            painter.line_segment([bounds.left_top(), bounds.right_bottom()], stroke);
            painter.line_segment([bounds.right_top(), bounds.left_bottom()], stroke);
        }
    }
    response.clicked()
}

fn resize_window(ui: &Ui) {
    use egui::{ResizeDirection, pos2};

    const BORDER: f32 = 6.0;
    let Some((pointer, pressed)) = ui.input(|input| {
        input
            .pointer
            .hover_pos()
            .map(|pos| (pos, input.pointer.button_pressed(PointerButton::Primary)))
    }) else {
        return;
    };
    let rect = ui.ctx().viewport_rect();
    let x = [
        rect.left(),
        rect.left() + BORDER,
        rect.right() - BORDER,
        rect.right(),
    ];
    let y = [
        rect.top(),
        rect.top() + BORDER,
        rect.bottom() - BORDER,
        rect.bottom(),
    ];
    for (column, row, direction, cursor) in [
        (0, 0, ResizeDirection::NorthWest, CursorIcon::ResizeNwSe),
        (1, 0, ResizeDirection::North, CursorIcon::ResizeVertical),
        (2, 0, ResizeDirection::NorthEast, CursorIcon::ResizeNeSw),
        (0, 1, ResizeDirection::West, CursorIcon::ResizeHorizontal),
        (2, 1, ResizeDirection::East, CursorIcon::ResizeHorizontal),
        (0, 2, ResizeDirection::SouthWest, CursorIcon::ResizeNeSw),
        (1, 2, ResizeDirection::South, CursorIcon::ResizeVertical),
        (2, 2, ResizeDirection::SouthEast, CursorIcon::ResizeNwSe),
    ] {
        let edge =
            egui::Rect::from_min_max(pos2(x[column], y[row]), pos2(x[column + 1], y[row + 1]));
        if edge.contains(pointer) && ui.rect_contains_pointer(edge) {
            ui.ctx().set_cursor_icon(cursor);
            if pressed {
                ui.send_viewport_cmd(ViewportCommand::BeginResize(direction));
            }
            break;
        }
    }
}

impl Ide {
    pub fn render(&mut self, ui: &mut Ui) {
        self.shortcuts(ui);
        let (maximized, fullscreen) = ui.input(|input| {
            let viewport = input.viewport();
            (
                viewport.maximized == Some(true),
                viewport.fullscreen == Some(true),
            )
        });
        Panel::top("menu")
            .exact_size(39.0)
            .resizable(false)
            .frame(
                Frame::NONE
                    .fill(ui.visuals().extreme_bg_color)
                    .inner_margin(Margin::symmetric(10, 4)),
            )
            .show(ui, |ui| self.menu(ui, maximized));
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
                        for (view, icon) in [
                            (Sidebar::Files, Icon::Explorer),
                            (Sidebar::Search, Icon::Search),
                            (Sidebar::Git, Icon::Git),
                        ] {
                            if icon.button(ui, Some(self.sidebar == view)).clicked() {
                                if view == Sidebar::Search {
                                    self.show_workspace_search();
                                } else {
                                    self.sidebar = view;
                                }
                            }
                        }
                    });
                    ui.separator();
                    ui.add_space(6.0);
                    match self.sidebar {
                        Sidebar::Files => self.explorer(ui),
                        Sidebar::Search => self.search_panel(ui),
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
                .show(ui, |ui| {
                    // Keep the splitter at its assigned width even when a chat widget overflows.
                    let rect = ui.available_rect_before_wrap();
                    ui.take_available_space();
                    let mut content = ui.new_child(egui::UiBuilder::new().max_rect(rect));
                    content.shrink_clip_rect(rect);
                    self.assistant_panel(&mut content);
                })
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
        if !maximized && !fullscreen {
            resize_window(ui);
        }
        self.dialogs(ui.ctx());
        self.approvals(ui.ctx());
        self.diagnostics_window(ui.ctx());
    }

    fn menu(&mut self, ui: &mut Ui, maximized: bool) {
        let toolbar = ui.max_rect();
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
                if self
                    .recovery
                    .as_ref()
                    .is_some_and(|journal| !journal.pending.is_empty())
                    && ui.button("Recover Unsaved Work…").clicked()
                {
                    self.show_dialog(Dialog::Recover);
                    ui.close();
                }
                if ui.button("Quit").clicked() {
                    self.request_quit();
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
                    self.show_workspace_search();
                    ui.close();
                }
            });
            ui.menu_button("View", |ui| {
                let mut changed = ui
                    .checkbox(&mut self.prefs.explorer, "Explorer")
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed();
                changed |= ui
                    .checkbox(&mut self.prefs.assistant, "Assistant")
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed();
                if ui
                    .checkbox(&mut self.prefs.dark, "Dark theme")
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed()
                {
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
                ui.separator();
                let mut check_updates = self.prefs.check_for_app_updates;
                if ui
                    .checkbox(&mut check_updates, "Check for Oxide Updates at Startup")
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed()
                {
                    let result = self.set_app_update_checks(check_updates);
                    self.report(result);
                }
                if changed {
                    self.schedule_save();
                }
            });
            ui.menu_button("Terminal", |ui| {
                if ui.button("New Terminal").clicked() {
                    let result = self.new_terminal();
                    self.report(result);
                    ui.close();
                }
                if ui.button("Toggle     Ctrl+`").clicked() {
                    self.toggle_terminal();
                    ui.close();
                }
                ui.separator();
                let mut startup = self.prefs.terminal_on_startup;
                if ui
                    .checkbox(&mut startup, "Open Terminal at Startup")
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .changed()
                {
                    let result =
                        Preferences::set_terminal_on_startup(&self.locations.state, startup);
                    if result.is_ok() {
                        self.prefs.terminal_on_startup = startup;
                    }
                    self.report(result);
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if window_button(ui, WindowIcon::Close) {
                    self.request_quit();
                }
                let icon = if maximized {
                    WindowIcon::Restore
                } else {
                    WindowIcon::Maximize
                };
                if window_button(ui, icon) {
                    ui.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                }
                if window_button(ui, WindowIcon::Minimize) {
                    ui.send_viewport_cmd(ViewportCommand::Minimized(true));
                }

                let mut drag_area = ui.available_rect_before_wrap();
                drag_area.min.y = toolbar.top();
                drag_area.max.y = toolbar.bottom();
                let title_bar = ui.interact(
                    drag_area,
                    ui.scope_id().with("window-drag"),
                    Sense::click_and_drag(),
                );
                if title_bar.double_clicked_by(PointerButton::Primary) {
                    ui.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
                } else if title_bar.drag_started_by(PointerButton::Primary) {
                    // The window manager takes over and can consume the mouse release.
                    ui.ctx().stop_dragging();
                    ui.send_viewport_cmd(ViewportCommand::StartDrag);
                }
            });
        });
    }

    fn request_quit(&mut self) {
        if self.has_active_work() {
            self.show_dialog(Dialog::Quit);
        } else if let Err(error) = self.keep_edits_and_quit() {
            self.fail(error);
            self.show_dialog(Dialog::Quit);
        }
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
                    let (line, col) = if let Some(large) = &doc.large {
                        let (row, column) = large.position(large.caret);
                        (row + 1, column + 1)
                    } else {
                        let caret = doc.selection.as_ref().map_or(0, |selection| selection.end);
                        doc.text
                            .chars()
                            .take(caret)
                            .fold((1, 1), |(line, col), char| {
                                if char == '\n' {
                                    (line + 1, 1)
                                } else {
                                    (line, col + 1)
                                }
                            })
                    };
                    ui.label(
                        RichText::new(format!("Ln {line}, Col {col}   UTF-8"))
                            .weak()
                            .small(),
                    );
                }
            });
        });
    }

    fn show_workspace_search(&mut self) {
        self.sidebar = Sidebar::Search;
        self.workspace_search.focus = true;
        if !self.prefs.explorer {
            self.prefs.explorer = true;
            self.schedule_save();
        }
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
        if take(shifted, Key::F) {
            self.show_workspace_search();
        }
        if take(shifted, Key::Backtick) {
            let result = self.new_terminal();
            self.report(result);
        } else if take(command, Key::Backtick) {
            self.toggle_terminal();
        }
        if self.workspace.is_none() {
            return;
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
        if take(command, Key::F) && self.selected.is_some() {
            self.find = Some(Default::default());
        }
        if take(command, Key::G) && self.selected.is_some() {
            self.show_dialog(Dialog::Line {
                input: String::new(),
            });
        }
        if take(command, Key::W) {
            if let Some(index) = self.selected_diff {
                self.close_diff(index);
            } else if let Some(index) = self.selected {
                self.close_file(index, false);
            }
        }
        let document_count = self.docs.len();
        let tab_count = document_count + self.git_diffs.len();
        if take(command, Key::Tab) && tab_count > 0 {
            let index = self
                .selected
                .or_else(|| self.selected_diff.map(|diff| document_count + diff))
                .map_or(0, |index| (index + 1) % tab_count);
            if index < document_count {
                self.select_doc(index);
            } else {
                self.select_diff(index - document_count);
            }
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
                    egui::CollapsingHeader::new("Last operation details")
                        .show(ui, |ui| { ui.monospace(error); })
                        .header_response.on_hover_cursor(CursorIcon::PointingHand);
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
