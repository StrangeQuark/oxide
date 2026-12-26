use super::{
    accent, button, diff, heading, overview, primary,
    sidebar_icon::{ACTION_WIDTH, Icon},
};
use crate::{
    app::{Dialog, Ide},
    editor::{Conflict, Syntax, label},
    git::{self, Operation},
    workspace::TreeRow,
};
use eframe::egui::{
    self, Align, Align2, Button, Color32, CursorIcon, FontId, Frame, Layout, Margin, RichText,
    ScrollArea, TextEdit, Ui, pos2,
    text::{CCursor, CCursorRange},
    vec2,
};
use std::path::PathBuf;

enum TreeAction {
    Toggle(PathBuf),
    Open(PathBuf),
    New(PathBuf, bool),
    Move(PathBuf),
    Delete(PathBuf),
    Copy(PathBuf),
}

impl Ide {
    pub fn explorer(&mut self, ui: &mut Ui) {
        let Some(root) = self
            .workspace
            .as_ref()
            .map(|workspace| workspace.root.clone())
        else {
            ui.weak("Open a folder to browse files.");
            if primary(ui, "Open Folder").clicked() {
                self.choose_folder();
            }
            return;
        };
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = (ui.spacing().item_spacing.x - 2.0).max(0.0);
            let title_width = (ui.available_width()
                - 4.0 * (ACTION_WIDTH + ui.spacing().item_spacing.x))
                .max(0.0);
            ui.allocate_ui_with_layout(
                vec2(title_width, 22.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.set_min_width(title_width);
                    ui.add(
                        egui::Label::new(RichText::new(label(&root)).size(16.0).strong())
                            .truncate(),
                    )
                    .on_hover_text(root.display().to_string());
                },
            );
            for (directory, icon) in [(false, Icon::NewFile), (true, Icon::NewFolder)] {
                if icon.button(ui, None).clicked() {
                    let base = self
                        .selected_path
                        .as_deref()
                        .filter(|path| path.starts_with(&root))
                        .and_then(|path| {
                            if path.is_dir() {
                                Some(path)
                            } else {
                                path.parent()
                            }
                        })
                        .filter(|path| path.is_dir())
                        .unwrap_or(&root);
                    self.show_dialog(Dialog::New {
                        directory,
                        base: base.to_owned(),
                        input: String::new(),
                    });
                }
            }
            if Icon::Refresh.button(ui, None).clicked() {
                self.tree.invalidate();
                self.invalidate_files();
            }
            if Icon::CollapseAll.button(ui, None).clicked() {
                self.tree.collapse_all();
            }
        });
        ui.separator();
        let mut actions = None;
        let rows = self.tree.rows(&root);
        ScrollArea::vertical()
            .id_salt("files")
            .auto_shrink([false, false])
            .show_rows(ui, 23.0, rows.len(), |ui, range| {
                for row in &rows[range] {
                    tree_row(ui, row, &mut self.selected_path, &mut actions);
                }
            });
        if self.tree.truncated {
            ui.weak("Use Quick Open to find more files.");
        }
        match actions {
            Some(TreeAction::Toggle(path)) => self.tree.toggle(path),
            Some(TreeAction::Open(path)) => {
                let result = self.open_doc(path, None);
                self.report(result);
            }
            Some(TreeAction::New(base, directory)) => self.show_dialog(Dialog::New {
                directory,
                base,
                input: String::new(),
            }),
            Some(TreeAction::Move(from)) => {
                let input = from
                    .strip_prefix(&root)
                    .unwrap_or(&from)
                    .display()
                    .to_string();
                self.show_dialog(Dialog::Move { from, input });
            }
            Some(TreeAction::Delete(path)) => self.show_dialog(Dialog::Delete(path)),
            Some(TreeAction::Copy(path)) => ui.ctx().copy_text(
                path.strip_prefix(root)
                    .unwrap_or(&path)
                    .display()
                    .to_string(),
            ),
            None => {}
        }
    }

    pub fn source_control(&mut self, ui: &mut Ui) {
        if !self.git.repository {
            ui.weak("No Git repository detected in this workspace.");
            return;
        }
        let mut operation = None;
        let mut diff = None;
        ui.label(RichText::new(&self.git.branch).color(accent(ui)).strong());
        let trusted = self.trusted();
        if !trusted {
            ui.weak("Trust this workspace to enable Git changes and remotes.");
        }
        ui.add_enabled_ui(trusted && !self.git_running, |ui| {
            ui.horizontal(|ui| {
                if ui.button("Pull").clicked() {
                    operation = Some(Operation::Pull);
                }
                if ui.button("Push").clicked() {
                    operation = Some(Operation::Push);
                }
                ui.menu_button("Switch", |ui| {
                    if self.git.branches.is_empty() {
                        ui.weak("No local branches");
                    }
                    for branch in &self.git.branches {
                        if ui.button(branch).clicked() {
                            operation = Some(Operation::Switch(branch.clone()));
                            ui.close();
                        }
                    }
                });
            });
            ui.add(
                TextEdit::multiline(&mut self.commit)
                    .desired_rows(2)
                    .desired_width(f32::INFINITY)
                    .hint_text("Commit message"),
            );
            let can_commit =
                self.git.changes.iter().any(git::Change::staged) && !self.commit.trim().is_empty();
            if ui
                .add_enabled(can_commit, Button::new("Commit staged"))
                .clicked()
            {
                operation = Some(Operation::Commit(self.commit.trim().into()));
            }
        });
        if self.git_running {
            ui.spinner();
        }
        let root = self.workspace.as_ref().map(|workspace| &workspace.root);
        ScrollArea::vertical()
            .id_salt("git-changes")
            .show(ui, |ui| {
                for (staged, name) in [(true, "Staged"), (false, "Changes")] {
                    ui.separator();
                    let changes: Vec<_> = self
                        .git
                        .changes
                        .iter()
                        .filter(|entry| {
                            if staged {
                                entry.staged()
                            } else {
                                entry.unstaged()
                            }
                        })
                        .collect();
                    heading(ui, &format!("{name} ({})", changes.len()));
                    // Give each list an independent viewport for large repositories.
                    ScrollArea::vertical()
                        .id_salt(name)
                        .max_height(290.0)
                        .show_rows(ui, 25.0, changes.len(), |ui, rows| {
                            for entry in &changes[rows] {
                                ui.horizontal(|ui| {
                                    let path = root
                                        .and_then(|root| entry.path.strip_prefix(root).ok())
                                        .unwrap_or(&entry.path);
                                    let mark = if staged { entry.index } else { entry.worktree };
                                    if ui
                                        .add_enabled(
                                            trusted && !self.git_running,
                                            Button::new(if staged { "−" } else { "+" })
                                                .frame(false),
                                        )
                                        .on_hover_text(if staged { "Unstage" } else { "Stage" })
                                        .clicked()
                                    {
                                        operation = Some(if staged {
                                            Operation::Unstage(entry.path.clone())
                                        } else {
                                            Operation::Stage(entry.path.clone())
                                        });
                                    }
                                    ui.label(
                                        RichText::new(mark.to_string())
                                            .monospace()
                                            .color(accent(ui)),
                                    );
                                    if ui
                                        .add(
                                            egui::Label::new(path.display().to_string())
                                                .selectable(false)
                                                .truncate()
                                                .sense(egui::Sense::click()),
                                        )
                                        .on_hover_cursor(CursorIcon::PointingHand)
                                        .on_hover_text("Open diff")
                                        .clicked()
                                    {
                                        diff = Some((entry.path.clone(), staged, mark == '?'));
                                    }
                                });
                            }
                        });
                }
            });
        if let Some(operation) = operation {
            self.git_operation(operation);
        }
        if let Some((path, staged, untracked)) = diff {
            self.git_diff(path, staged, untracked);
        }
    }

    pub fn terminal_panel(&mut self, ui: &mut Ui) {
        let mut close = None;
        ui.horizontal(|ui| {
            heading(ui, "Terminal");
            if button(ui, "+", "New terminal").clicked() {
                let result = self.new_terminal();
                self.report(result);
            }
            if button(ui, "Hide", "Hide terminal").clicked() {
                self.prefs.terminal = false;
                self.schedule_save();
            }
            ui.separator();
            ScrollArea::horizontal()
                .id_salt("terminal-tabs")
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        for (index, terminal) in self.tabs.iter().enumerate() {
                            let title = if let Some(exit) = terminal.exit() {
                                format!(
                                    "{} · {}",
                                    terminal.label,
                                    exit.code().map_or("exited".into(), |code| code.to_string())
                                )
                            } else {
                                terminal.label.clone()
                            };
                            if ui.selectable_label(self.term == index, title).clicked() {
                                self.term = index;
                                self.focus_terminal = true;
                            }
                            if button(ui, "×", "Close terminal").clicked() {
                                close = Some(index);
                            }
                        }
                    });
                });
        });
        if let Some(index) = close {
            self.tabs.remove(index);
            self.term = if self.term > index {
                self.term - 1
            } else {
                self.term.min(self.tabs.len().saturating_sub(1))
            };
        }
        if self.tabs.is_empty() {
            ui.weak("Start a shell in this workspace.");
            return;
        }
        let mut restart = false;
        if let Some(terminal) = self.tabs.get(self.term) {
            ui.horizontal(|ui| {
                if button(ui, "Clear", "Clear screen and scrollback").clicked() {
                    terminal.clear();
                }
                if terminal.auth.is_none() && button(ui, "Restart", "Start a fresh shell").clicked()
                {
                    restart = true;
                }
                ui.label(
                    RichText::new(terminal.root.display().to_string())
                        .weak()
                        .small(),
                );
            });
            terminal.show(
                ui,
                std::mem::take(&mut self.focus_terminal),
                self.dialog.is_none() && self.questions.is_empty(),
            );
        }
        if restart {
            self.restart_terminal(self.term);
        }
    }

    pub fn editor_panel(&mut self, ui: &mut Ui) {
        if self.docs.is_empty() && self.git_diffs.is_empty() {
            self.welcome(ui);
            return;
        }
        let mut close = None;
        let mut switch = None;
        let mut close_diff = None;
        let mut switch_diff = None;
        Frame::NONE
            .fill(ui.visuals().panel_fill)
            .inner_margin(Margin::symmetric(7, 4))
            .show(ui, |ui| {
                ScrollArea::horizontal()
                    .id_salt("editor-tabs")
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (index, doc) in self.docs.iter().enumerate() {
                                let selected = self.selected == Some(index);
                                ui.push_id(index, |ui| {
                                    let title = format!(
                                        "{}{}",
                                        label(&doc.path),
                                        if doc.dirty() { " ●" } else { "" }
                                    );
                                    if ui
                                        .selectable_label(selected, title)
                                        .on_hover_text(doc.path.display().to_string())
                                        .clicked()
                                    {
                                        switch = Some(index);
                                    }
                                    if button(ui, "×", "Close file").clicked() {
                                        close = Some(index);
                                    }
                                });
                                ui.separator();
                            }
                            for (index, tab) in self.git_diffs.iter().enumerate() {
                                ui.push_id(("diff", tab.key), |ui| {
                                    let title = format!(
                                        "{} · {}",
                                        label(&tab.path),
                                        if tab.staged { "Staged" } else { "Working tree" }
                                    );
                                    if ui
                                        .selectable_label(self.selected_diff == Some(index), title)
                                        .on_hover_text(tab.path.display().to_string())
                                        .clicked()
                                    {
                                        switch_diff = Some(index);
                                    }
                                    if button(ui, "×", "Close diff").clicked() {
                                        close_diff = Some(index);
                                    }
                                });
                                ui.separator();
                            }
                        });
                    });
            });
        if let Some(index) = switch {
            self.select_doc(index);
        }
        if let Some(index) = switch_diff {
            self.select_diff(index);
        }
        if let Some(index) = close {
            self.close_file(index, false);
        }
        if let Some(index) = close_diff {
            self.close_diff(index);
        }
        if let Some(tab) = self
            .selected_diff
            .and_then(|index| self.git_diffs.get(index))
        {
            let relative = self
                .workspace
                .as_ref()
                .and_then(|workspace| workspace.relative(&tab.path).ok())
                .unwrap_or(&tab.path);
            if diff::show(ui, tab, relative) {
                let result = self.open_doc(tab.path.clone(), None);
                self.report(result);
            }
            return;
        }
        let Some(index) = self.selected else {
            return;
        };
        let Some(workspace) = self.workspace.clone() else {
            return;
        };
        let doc = &mut self.docs[index];
        let saving = self.saving.contains(&doc.path);
        let mut overwrite = false;
        let mut replace_large = None;
        let revision_at_start = doc.revision;
        let mut clear_recovery = false;
        let mut save_copy = None;
        let marks = self
            .editor_changes
            .as_ref()
            .filter(|state| self.git.repository && state.path == doc.path)
            .map_or(&[][..], |state| state.marks.as_slice());
        let mut result = Ok(());
        let mut diff = None;
        ui.horizontal(|ui| {
            ui.add_space(7.0);
            let file = doc.path.strip_prefix(&workspace.root).unwrap_or(&doc.path);
            ui.label(RichText::new(file.display().to_string()).size(12.0).weak());
        });
        ui.separator();
        if !saving && let Some(conflict) = &doc.conflict {
            let desc = match conflict {
                Conflict::Changed(_) => "Disk version changed",
                Conflict::Missing => "File was removed on disk",
                Conflict::Unreadable(error) => error,
            };
            let mut reload = None;

            Frame::NONE
                .fill(ui.visuals().faint_bg_color)
                .inner_margin(Margin::symmetric(9, 6))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(desc).strong());
                        if let Conflict::Changed(on_disk) = conflict {
                            if ui.button("Compare").clicked() {
                                diff = Some((
                                    "Disk → editor buffer".into(),
                                    git::text_diff(on_disk, &doc.content()),
                                ));
                            }
                            if ui.button("Use disk version").clicked() {
                                reload = Some(on_disk.clone());
                            }
                        }
                        if !matches!(conflict, Conflict::Unreadable(_))
                            && ui
                                .button("Write editor version")
                                .on_hover_text("Replace the current disk version")
                                .clicked()
                        {
                            overwrite = true;
                        }
                        if doc.dirty() && ui.button("Save a copy…").clicked() {
                            let relative =
                                doc.path.strip_prefix(&workspace.root).unwrap_or(&doc.path);
                            save_copy = Some(Dialog::SaveCopy {
                                source: doc.path.clone(),
                                name: format!("{}.recovered", relative.display()),
                            });
                        }
                    });
                });
            if let Some(text) = reload {
                doc.forget_widget(ui.ctx());
                doc.replace_from_disk(text);
                doc.set_dirty(&workspace);
                clear_recovery = true;
            }
        }
        if let Some((query, replace)) = &mut self.find {
            let mut reset = false;
            let mut changed = false;
            Frame::NONE
                .fill(ui.visuals().panel_fill)
                .inner_margin(Margin::symmetric(8, 4))
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let search = ui.add(
                            TextEdit::singleline(query)
                                .hint_text("Find")
                                .desired_width(125.0),
                        );
                        if search.gained_focus() || (search.changed() && query.is_empty()) {
                            doc.selection = None;
                            if let Some(large) = &mut doc.large {
                                large.anchor = large.caret;
                            }
                        }
                        if (ui.button("Next").clicked()
                            || (search.lost_focus()
                                && ui.input(|i| i.key_pressed(egui::Key::Enter))))
                            && !doc.find_next(query)
                        {
                            self.status = "No matching text".into();
                        }
                        ui.add(
                            TextEdit::singleline(replace)
                                .hint_text("Replace with")
                                .desired_width(125.0),
                        );
                        if ui.button("Replace").clicked() && !query.is_empty() {
                            let _guard = workspace.dirty.lock().unwrap();
                            changed |= doc.replace_selected(query, replace);
                            doc.find_next(query);
                        }
                        if ui.button("Replace All").clicked() && !query.is_empty() {
                            if let Some(large) = &doc.large {
                                replace_large = Some((
                                    doc.path.clone(),
                                    large.rope.clone(),
                                    query.clone(),
                                    replace.clone(),
                                ));
                            } else {
                                match crate::editor::replace_all(&doc.text, query, replace) {
                                    Ok(Some(text)) => {
                                        workspace.dirty.lock().unwrap().insert(doc.path.clone());
                                        doc.text = text;
                                        changed = true;
                                    }
                                    Ok(None) => self.status = "No replacements made".into(),
                                    Err(error) => result = Err(error),
                                }
                            }
                        }
                        if button(ui, "×", "Close find and replace").clicked() {
                            reset = true;
                        }
                    });
                });
            if changed {
                if !saving {
                    doc.set_dirty(&workspace);
                }
                doc.revision = doc.revision.wrapping_add(1);
                ui.ctx().request_repaint();
            }
            if reset {
                self.find = None;
            }
        }
        let id = doc.widget_id();
        if doc.large.is_none() {
            let incoming = if ui.memory(|m| m.has_focus(id)) {
                ui.input(|i| {
                    i.events
                        .iter()
                        .map(|event| match event {
                            egui::Event::Paste(text)
                            | egui::Event::Text(text)
                            | egui::Event::Ime(egui::ImeEvent::Commit(text)) => text.len(),
                            _ => 0,
                        })
                        .sum()
                })
            } else {
                0
            };
            if incoming > 0 || doc.revision != revision_at_start {
                doc.prepare_input(incoming);
                if doc.large.is_some() {
                    doc.forget_widget(ui.ctx());
                }
            }
        }
        if let Some(large) = &mut doc.large {
            let extension = doc.path.extension().and_then(|ext| ext.to_str());
            let mut dirty = workspace.dirty.lock().unwrap();
            if super::large_editor::show(
                ui,
                id,
                large,
                extension,
                self.runtime.handle(),
                (marks, self.git.repository),
            ) {
                doc.revision = doc.revision.wrapping_add(1);
                if saving || large.dirty() {
                    dirty.insert(doc.path.clone());
                } else {
                    dirty.remove(&doc.path);
                }
                ui.ctx().request_repaint();
            }
            if std::mem::take(&mut large.input_rejected) {
                result = Err(anyhow::anyhow!(
                    "Edit rejected. Text must fit within 16 MiB and contain no NUL characters."
                ));
            }
        } else {
            doc.highlighter();
            let overview = self
                .git
                .repository
                .then(|| overview::Overview::reserve(ui, id.with("changes")));
            let scroll = ScrollArea::both()
                .id_salt(("editor", &doc.path))
                .auto_shrink([false, false]);
            let scroll = if let Some(overview) = &overview {
                overview.scroll(scroll)
            } else {
                scroll
            };
            let output = scroll.show(ui, |ui| {
                let gutter = 45.0;
                let minimum = ui.available_size_before_wrap();
                ui.horizontal_top(|ui| {
                    let (_gutter_id, rect) = ui.allocate_space(vec2(gutter, 1.0));
                    let mut layouter = |ui: &Ui, text: &dyn egui::TextBuffer, _| {
                        let job =
                            Syntax::layout(doc.syntax.as_mut(), ui, text.as_str(), f32::INFINITY);
                        ui.fonts_mut(|fonts| fonts.layout_job(job))
                    };
                    if let Some(range) = &doc.jump {
                        let mut state = TextEdit::load_state(ui.ctx(), id).unwrap_or_default();
                        state.cursor.set_char_range(Some(CCursorRange::two(
                            CCursor::new(range.start),
                            CCursor::new(range.end),
                        )));
                        TextEdit::store_state(ui.ctx(), id, state);
                        ui.memory_mut(|memory| memory.request_focus(id));
                    }
                    let mut dirty = workspace.dirty.lock().unwrap();
                    let output = TextEdit::multiline(&mut doc.text)
                        .id(id)
                        .frame(Frame::NONE)
                        .font(FontId::monospace(13.0))
                        .margin(Margin::symmetric(3, 0))
                        .desired_width((minimum.x - gutter - 7.0).max(90.0))
                        .desired_rows(1)
                        .lock_focus(true)
                        .layouter(&mut layouter)
                        .show(ui);
                    if output.response.changed() {
                        doc.revision = doc.revision.wrapping_add(1);
                        ui.ctx().request_repaint();
                        if saving || doc.dirty() {
                            dirty.insert(doc.path.clone());
                        } else {
                            dirty.remove(&doc.path);
                        }
                    }
                    drop(dirty);
                    if let Some(cursor) = output.cursor_range {
                        let range = cursor.as_sorted_char_range();
                        doc.selection = Some(range.start.0..range.end.0);
                    }
                    let painter = ui.painter_at(ui.clip_rect());
                    let color = ui.visuals().weak_text_color();
                    let origin = output.galley_pos;
                    let rows = &output.galley.rows;
                    let clip = ui.clip_rect();
                    let first =
                        rows.partition_point(|row| row.pos.y + origin.y + row.size.y < clip.top());
                    let end = rows.partition_point(|row| row.pos.y + origin.y < clip.bottom());
                    overview::gutter(
                        ui,
                        rect.left() + 3.0,
                        first..end,
                        rows.len(),
                        marks,
                        |index| {
                            origin.y
                                + rows
                                    .get(index)
                                    .map_or(output.galley.size().y, |row| row.pos.y)
                        },
                    );
                    for (index, row) in rows
                        .iter()
                        .enumerate()
                        .skip(first)
                        .take_while(|(_, row)| row.pos.y + origin.y < clip.bottom())
                    {
                        painter.text(
                            pos2(rect.right() - 4.0, row.pos.y + origin.y + row.size.y / 2.0),
                            Align2::RIGHT_CENTER,
                            (index + 1).to_string(),
                            FontId::monospace(11.0),
                            color,
                        );
                    }
                    if let Some(range) = doc.jump.take() {
                        let rect = output
                            .galley
                            .pos_from_cursor(CCursor::new(range.start))
                            .translate(origin.to_vec2());
                        ui.scroll_to_rect(rect, Some(Align::Center));
                    }
                    rows.len()
                })
                .inner
            });
            if let Some(overview) = overview {
                overview.paint(ui, &output, output.inner, marks, false);
            }
        }
        let changed = doc.revision != revision_at_start;
        if clear_recovery {
            let path = doc.path.clone();
            result = result.and_then(|()| self.clear_recovery(&path));
        }
        if let Some((path, rope, query, replace)) = replace_large {
            self.replace_large(path, rope, query, replace);
        }
        if overwrite {
            self.start_saves(false, true);
        }
        if changed {
            self.schedule_recovery();
        }
        self.report(result);
        if let Some((title, lines)) = diff {
            self.show_dialog(Dialog::Diff { title, lines });
        }
        if let Some(dialog) = save_copy {
            self.show_dialog(dialog);
        }
    }

    fn welcome(&mut self, ui: &mut Ui) {
        let logo_color = accent(ui);
        ui.with_layout(Layout::top_down(Align::Center), |ui| {
            ui.add_space((ui.available_height() * 0.20).clamp(30.0, 180.0));
            let (mark, _) = ui.allocate_exact_size(vec2(43.0, 43.0), egui::Sense::hover());
            let center = mark.center();
            let inset = 14.0;
            ui.painter().add(egui::Shape::closed_line(
                vec![
                    center + vec2(-inset, 0.0),
                    center + vec2(0.0, -inset),
                    center + vec2(inset, 0.0),
                    center + vec2(0.0, inset),
                ],
                egui::Stroke::new(2.0, logo_color),
            ));
            ui.label(RichText::new("Oxide").size(31.0).strong());
            ui.add_space(6.0);
            ui.weak(if self.workspace.is_some() {
                "Open a file or start an agent conversation."
            } else {
                "Open a workspace to get started."
            });
            ui.add_space(13.0);
            if primary(
                ui,
                if self.workspace.is_some() {
                    "Quick Open   Ctrl+P"
                } else {
                    "Open Folder   Ctrl+O"
                },
            )
            .clicked()
            {
                if self.workspace.is_some() {
                    self.quick();
                } else {
                    self.choose_folder();
                }
            }
            if self.workspace.is_some()
                && button(
                    ui,
                    "Search Workspace   Ctrl+Shift+F",
                    "Search file contents",
                )
                .clicked()
            {
                self.show_workspace_search();
            }
            if self.workspace.is_none() && !self.prefs.recent.is_empty() {
                ui.add_space(20.0);
                heading(ui, "Recent folders");
                for path in self.prefs.recent.clone().into_iter().take(5) {
                    if ui.link(path.display().to_string()).clicked() {
                        self.request_workspace(path);
                    }
                }
            }
        });
    }
}

fn tree_row(
    ui: &mut Ui,
    item: &TreeRow,
    selected: &mut Option<PathBuf>,
    action: &mut Option<TreeAction>,
) {
    let TreeRow {
        path,
        directory,
        depth,
        expanded,
    } = item;
    let response = ui
        .push_id(path, |ui| {
            ui.horizontal(|ui| {
                ui.add_space(*depth as f32 * 11.0);
                let marker = if *expanded {
                    "v"
                } else if *directory {
                    "›"
                } else {
                    "·"
                };
                let foreground = if *directory {
                    accent(ui)
                } else {
                    ui.visuals().weak_text_color()
                };
                ui.add(
                    Button::selectable(selected.as_ref() == Some(path), label(path))
                        .left_text(RichText::new(marker).color(foreground).monospace())
                        .truncate(),
                )
            })
        })
        .inner
        .inner;
    if response.clicked() {
        *selected = Some(path.clone());
        *action = Some(if *directory {
            TreeAction::Toggle(path.clone())
        } else {
            TreeAction::Open(path.clone())
        });
    }
    response.context_menu(|ui| {
        let base = if *directory {
            path.as_path()
        } else {
            path.parent().unwrap_or(path)
        };
        for (directory, name) in [(false, "New File…"), (true, "New Folder…")] {
            if ui.button(name).clicked() {
                *action = Some(TreeAction::New(base.into(), directory));
                ui.close();
            }
        }
        if ui.button("Rename or Move…").clicked() {
            *action = Some(TreeAction::Move(path.clone()));
            ui.close();
        }
        if ui.button("Delete…").clicked() {
            *action = Some(TreeAction::Delete(path.clone()));
            ui.close();
        }
        if ui.button("Copy Relative Path").clicked() {
            *action = Some(TreeAction::Copy(path.clone()));
            ui.close();
        }
    });
}

pub fn diff_color(ui: &Ui, tag: similar::ChangeTag) -> Color32 {
    match tag {
        similar::ChangeTag::Insert => {
            if ui.visuals().dark_mode {
                Color32::from_rgb(161, 210, 170)
            } else {
                Color32::from_rgb(39, 105, 57)
            }
        }
        similar::ChangeTag::Delete => {
            if ui.visuals().dark_mode {
                Color32::from_rgb(232, 160, 171)
            } else {
                Color32::from_rgb(158, 38, 59)
            }
        }
        similar::ChangeTag::Equal => ui.visuals().text_color(),
    }
}
