use super::{accent, agent::diff_counts, heading, primary, workbench::diff_color};
use crate::{
    agents::{
        backend::Command,
        events::{Decision, Interaction},
        install,
    },
    app::{Dialog, Ide, Pending},
    editor::label,
    updates::Installed,
};
use eframe::egui::{
    self, Align, Button, CursorIcon, Key, Modal, RichText, ScrollArea, TextEdit, Ui,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

impl Ide {
    pub fn dialogs(&mut self, ctx: &egui::Context) {
        let Some(mut dialog) = self.dialog.take() else {
            return;
        };
        if matches!(dialog, Dialog::AppUpdate(_)) && !self.prefs.check_for_app_updates {
            return;
        }
        let mut keep = true;
        let mut next = None;
        let history_confirmation = matches!(dialog, Dialog::RemoveHistory { .. });
        let app_update = matches!(
            dialog,
            Dialog::AppUpdate(_) | Dialog::AppUpdating | Dialog::AppUpdateFinished(_)
        );
        let image_preview = matches!(dialog, Dialog::ImagePreview { .. });
        let modal = if image_preview {
            Modal::new(egui::Id::unique("image-preview-dialog"))
        } else if app_update {
            Modal::new(egui::Id::unique("app-update-dialog"))
                .frame(egui::Frame::popup(&ctx.style_of(ctx.theme())).inner_margin(16))
        } else if history_confirmation {
            Modal::new(egui::Id::unique("history-confirmation"))
                .frame(egui::Frame::popup(&ctx.style_of(ctx.theme())).inner_margin(16))
        } else {
            Modal::new(egui::Id::unique("workbench-dialog"))
        };
        let response = modal.show(ctx, |ui| {
            let viewport_width = ctx.content_rect().width();
            let preview_height = (ctx.content_rect().height() * 0.9 - 72.0).max(1.0);
            ui.set_width(if let Dialog::ImagePreview { texture, .. } = &dialog {
                let size = texture.resolution_vec2();
                let fitted_width = size.x * (preview_height / size.y).min(2.0);
                fitted_width.max(420.0).min(viewport_width * 0.9)
            } else if history_confirmation {
                360.0_f32.min((viewport_width - 48.0).max(0.0))
            } else if app_update {
                408.0_f32.min((viewport_width - 48.0).max(0.0))
            } else {
                viewport_width.mul_add(0.66, 0.0).clamp(415.0, 875.0)
            });
            let focus = std::mem::take(&mut self.focus_dialog);
            match &mut dialog {
                Dialog::AppUpdate(offer) => {
                    ui.heading("Update Oxide?");
                    ui.label(format!("Oxide {} is available. You’re running {}.", offer.version, env!("CARGO_PKG_VERSION")));
                    ui.weak(offer.install_description());
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if primary(ui, "Yes").clicked() {
                            if offer.can_install() {
                                self.install_app_update(offer.clone());
                                next = Some(Dialog::AppUpdating);
                            } else {
                                self.open_browser(offer.release_page());
                            }
                            keep = false;
                        }
                        if ui.button("No").clicked() {
                            keep = false;
                        }
                        if ui.button("No - Don't Ask Again").clicked() {
                            let result = self.set_app_update_checks(false);
                            keep = result.is_err();
                            self.report(result);
                        }
                    });
                }
                Dialog::AppUpdating => {
                    ui.heading("Updating Oxide");
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Downloading, verifying, and installing the update…");
                    });
                }
                Dialog::AppUpdateFinished(result) => match result {
                    Ok(Installed::Restart(version)) => {
                        ui.heading(format!("Oxide {version} installed"));
                        ui.label("Restart Oxide when you’re ready to use the new version.");
                    }
                    Ok(Installed::ManualDeb { path, reason }) => {
                        ui.heading("Install the verified Oxide package");
                        ui.label(reason.as_str());
                        ui.label("Open the .deb with your package installer or run sudo apt install with this file.");
                        ui.monospace(path.display().to_string());
                    }
                    Err(error) => {
                        ui.heading("Could not update Oxide");
                        ui.label(format!("{error:#}"));
                    }
                },
                Dialog::Switch(path) => {
                    ui.heading("Switch workspace?");
                    ui.label(path.display().to_string());
                    ui.weak("Oxide will keep unsaved edits for recovery and save visible conversation messages. Active agent connections will close.");
                    if ui.button("Switch workspace").clicked() {
                        let result = self.open_workspace(path.clone());
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Trust => {
                    ui.heading("Workspace trust");
                    if let Some(workspace) = &self.workspace {
                        let root = workspace.root.clone();
                        ui.monospace(root.display().to_string());
                        ui.label("Trust allows local agents to start in this folder. Agents run with the access granted by their own sandbox and your operating system.");
                        if self.trusted() {
                            if ui.add_enabled(!self.conversations.iter().any(|thread| thread.busy),
                                Button::new("Revoke trust and disconnect agents")).clicked() {
                                let result = self.set_workspace_trust(false);
                                keep = result.is_err();
                                self.report(result);
                            }
                        } else if primary(ui, "Trust this workspace").clicked() {
                            let result = self.set_workspace_trust(true);
                            keep = result.is_err();
                            self.report(result);
                        }
                    }
                }
                Dialog::AgentUpdates => {
                    ui.heading("Agent updates available");
                    let root = install::managed_root(&self.locations);
                    let mut update = None;
                    let mut available = false;
                    for spec in &self.config.agents {
                        let Some(release) = self.agent_updates.get(&spec.id) else { continue; };
                        let Some(installed) = release.package.installed(&root) else { continue; };
                        if !release.applies_to(&root, &installed.version) { continue; }
                        available = true;
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&spec.name);
                            if release.runtime_only() {
                                ui.label(format!("Node {} security update", install::NODE_VERSION));
                            } else {
                                ui.label(format!("{} to {}", installed.version, release.version));
                            }
                            if let Some(bytes) = release.download_size(&root) {
                                ui.weak(format!("{:.1} MB download", bytes as f64 / 1e6));
                            }
                            let running = self.manager.profile_running(&spec.id);
                            if ui.add_enabled(!running && self.agent_operation.is_none(), Button::new("Upgrade"))
                                .on_disabled_hover_text("Disconnect the agent or wait for setup to finish")
                                .clicked()
                            {
                                update = Some(spec.id.clone());
                            }
                            if running && !self.conversations.iter().any(|thread| thread.profile == spec.id && thread.busy)
                                && ui.button("Disconnect").clicked()
                            {
                                self.manager.close_profile(&spec.id);
                            }
                        });
                    }
                    if !available { keep = false; }
                    if let Some(id) = update {
                        let result = self.change_managed_agent(&id, false);
                        if result.is_ok() { next = Some(Dialog::Agents); keep = false; }
                        self.report(result);
                    }
                }
                Dialog::Agents => {
                    ui.heading("Agents");
                    if let Some(error) = &self.agent_setup_error {
                        ui.colored_label(ui.visuals().error_fg_color, error);
                    }
                    if let Some(operation) = &self.agent_operation {
                        if !operation.removing {
                            let downloaded = operation.downloaded.load(std::sync::atomic::Ordering::Relaxed);
                            if let Some(total) = operation.total {
                                let message = if downloaded >= total {
                                    format!("Finishing installation of {}", operation.id)
                                } else { format!("Downloading {}", operation.id) };
                                ui.add(egui::ProgressBar::new(downloaded as f32 / total as f32).text(message));
                            } else {
                                ui.label(format!("Downloading and installing {} · {:.1} MB downloaded", operation.id, downloaded as f64 / 1e6));
                            }
                            if ui.add_enabled(!operation.cancel.is_cancelled(), Button::new("Cancel download")).clicked() {
                                operation.cancel.cancel();
                            }
                        } else { ui.label("Removing agent…"); }
                    }
                    let root = install::managed_root(&self.locations);
                    let workspace = self.workspace.as_ref().map(|workspace| workspace.root.as_path()).unwrap_or(std::path::Path::new("/"));
                    let mut connect = None;
                    ScrollArea::vertical().max_height(390.0).show(ui, |ui| {
                        for spec in &self.config.agents {
                            ui.separator();
                            ui.horizontal_wrapped(|ui| {
                                ui.strong(&spec.name);
                                let package = install::for_profile(&self.config, &spec.id);
                                let installed = package.and_then(|pkg| pkg.installed(&root));
                                let local = install::resolve(&self.config, &self.locations, &spec.id, workspace, None).is_ok();
                                let running = self.manager.profile_running(&spec.id);
                                if let Some(installed) = &installed {
                                    ui.weak(format!("{} · {:.1} MB on disk", installed.version, installed.bytes as f64 / 1e6));
                                } else if local { ui.weak("Available locally"); }
                                else if let Some(package) = package {
                                    let bytes = package.release().download_size(&root).unwrap_or_default();
                                    ui.weak(format!("{:.1} MB download", bytes as f64 / 1e6));
                                } else { ui.weak("Uses an external installation"); }
                                let free = self.agent_operation.is_none();
                                if local && ui.button("Connect").clicked() {
                                    connect = Some(spec.id.clone());
                                }
                                if package.is_some() && !running {
                                    if installed.is_none() && ui.add_enabled(free, Button::new("Install…")).clicked() {
                                        next = Some(Dialog::InstallAgent(spec.id.clone()));
                                        keep = false;
                                    } else if let Some(installed) = &installed {
                                        if self.agent_release(&spec.id, Some(&installed.version)).is_some()
                                            && ui.add_enabled(free, Button::new("Update…")).clicked() {
                                            next = Some(Dialog::InstallAgent(spec.id.clone()));
                                            keep = false;
                                        }
                                        if ui.add_enabled(free, Button::new("Remove…")).clicked() {
                                            next = Some(Dialog::RemoveAgent(spec.id.clone()));
                                            keep = false;
                                        }
                                    }
                                } else if running && !self.conversations.iter().any(|thread| thread.profile == spec.id && thread.busy)
                                    && ui.button("Disconnect").clicked() {
                                    self.manager.close_profile(&spec.id);
                                }
                            });
                        }
                    });
                    if let Some(profile) = connect {
                        let result = self.start_managed_agent(profile);
                        self.report(result);
                        keep = false;
                    }
                }
                Dialog::InstallAgent(id) => {
                    let root = install::managed_root(&self.locations);
                    let installed = install::for_profile(&self.config, id).and_then(|package| package.installed(&root));
                    ui.heading(if installed.is_some() { "Update agent" } else { "Install agent" });
                    if let Some(release) = self.agent_release(id, installed.as_ref().map(|record| record.version.as_str())) {
                        if release.runtime_only() {
                            ui.label(format!("Gemini Node {} security update", install::NODE_VERSION));
                        } else {
                            ui.label(format!("{} {}", id, release.version));
                        }
                        if let Some(total) = release.download_size(&root) { ui.weak(format!("{:.1} MB download", total as f64 / 1e6)); }
                        ui.label("Oxide will verify each upstream download and install it for this user.");
                        if release.package.node {
                            ui.label(format!("Gemini uses a private Node {} runtime managed by Oxide.", install::NODE_VERSION));
                        }
                        egui::CollapsingHeader::new("Download sources and commands").show(ui, |ui| {
                            ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                                for asset in release.assets(&root) {
                                    ui.monospace(asset.install_steps());
                                }
                            });
                        }).header_response.on_hover_cursor(CursorIcon::PointingHand);
                        if primary(ui, if installed.is_some() { "Confirm update" } else { "Confirm installation" }).clicked() {
                            let result = self.change_managed_agent(id, false);
                            if result.is_ok() { next = Some(Dialog::Agents); keep = false; }
                            self.report(result);
                        }
                    }
                }
                Dialog::RemoveAgent(id) => {
                    ui.heading("Remove agent integration?");
                    ui.label(format!("Remove the Oxide-managed copy of {id}. Your account and conversation history stay available."));
                    if ui.button("Remove").clicked() {
                        let result = self.change_managed_agent(id, true);
                        if result.is_ok() { next = Some(Dialog::Agents); keep = false; }
                        self.report(result);
                    }
                }
                Dialog::New { directory, base, input } => {
                    ui.heading("Create workspace item");
                    ui.horizontal(|ui| {
                        ui.radio_value(directory, false, "File").on_hover_cursor(CursorIcon::PointingHand);
                        ui.radio_value(directory, true, "Folder").on_hover_cursor(CursorIcon::PointingHand);
                    });
                    ui.weak(base.display().to_string());
                    let enter = text_field(ui, input, "Name", focus);
                    if (primary(ui, "Create").clicked() || enter) && !input.trim().is_empty() {
                        let result = (|| {
                            let workspace = self.workspace()?.clone();
                            let parent = workspace.directory(base)?;
                            let path = parent.join(input.as_str());
                            workspace.relative(&path)?;
                            anyhow::ensure!(path != workspace.root && path != parent, "Enter a name under this directory");
                            if *directory {
                                workspace.create_directory(&path)?;
                            } else {
                                workspace.atomic_write(&path, "", true)?;
                                self.open_doc(path.clone(), None)?;
                            }
                            self.tree.invalidate();
                            self.tree.reveal(&workspace.root, &path);
                            self.invalidate_files();
                            self.selected_path = Some(path);
                            Ok(())
                        })();
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Move { from, input } => {
                    ui.heading("Rename or move");
                    ui.weak(label(from));
                    let enter = text_field(ui, input, "Workspace-relative destination", focus);
                    if primary(ui, "Move").clicked() || enter {
                        let result = self.workspace().and_then(|workspace| workspace.file_path(input))
                            .and_then(|to| self.file_action(from, Some(&to)));
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Delete(path) => {
                    ui.heading("Delete workspace item?");
                    ui.monospace(path.display().to_string());
                    ui.weak("Folders are deleted with their contents. This operation is permanent.");
                    if ui.button("Delete permanently").clicked() {
                        let result = self.file_action(path, None);
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::CloseFile(index) => {
                    ui.heading("Close unsaved file?");
                    if let Some(doc) = self.docs.get(*index) { ui.label(label(&doc.path)); }
                    if ui.button("Discard editor changes").clicked() {
                        self.close_file(*index, true);
                        keep = false;
                    }
                }
                Dialog::Comparing(_) => {ui.spinner();ui.label("Comparing recovery copy…");}
                Dialog::Recover => {
                    enum Action { Restore(usize), Compare(usize), Discard(usize) }
                    ui.heading("Recover unsaved work");
                    ui.label("Restore edits to the editor, compare them with disk, or discard the recovery copy.");
                    let mut action = None;
                    if let Some(journal) = &self.recovery {
                        ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                            for (index, backup) in journal.pending.iter().enumerate() {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(backup.relative().display().to_string());
                                    if primary(ui, "Restore").clicked() { action = Some(Action::Restore(index)); }
                                    if ui.button("Compare").clicked() { action = Some(Action::Compare(index)); }
                                    if ui.button("Discard").clicked() { action = Some(Action::Discard(index)); }
                                });
                            }
                        });
                    }
                    match action {
                        Some(Action::Restore(index)) => {
                            let result = self.restore_recovery(index);
                            self.report(result);
                        }
                        Some(Action::Compare(index)) => match self.compare_recovery(index) {
                            Ok(diff) => { next = Some(diff); keep = false; }
                            Err(error) => self.fail(error),
                        },
                        Some(Action::Discard(index)) => {
                            let result = self.recovery.as_mut().unwrap().discard(index);
                            self.report(result);
                        }
                        None => {}
                    }
                    keep &= self.recovery.as_ref().is_some_and(|journal| !journal.pending.is_empty());
                }
                Dialog::SaveCopy { source, name } => {
                    ui.heading("Save a copy of the editor version");
                    ui.label("Enter a path relative to the workspace.");
                    let enter = text_field(ui, name, "Path", focus);
                    if primary(ui, "Save copy").clicked() || enter {
                        let result = self.save_conflict_copy(source, name);
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Quit => {
                    ui.heading("Quit Oxide?");
                    ui.label("Oxide will keep unsaved edits for recovery. Active agents will disconnect.");
                    if let Some(detail) = &self.detail { ui.weak(detail); }
                    if ui.button("Quit Oxide").clicked() {
                        let result = self.keep_edits_and_quit();
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Line { input } => {
                    ui.heading("Go to Line");
                    let enter = text_field(ui, input, "Line number", focus);
                    if primary(ui, "Go").clicked() || enter {
                        if let Ok(line) = input.parse::<usize>()
                            && let Some(doc) = self.selected.and_then(|index| self.docs.get_mut(index)) {
                            doc.goto_line(line.max(1));
                            keep = false;
                        } else { self.fail("Enter a line number"); }
                    }
                }
                Dialog::Quick { query } => {
                    ui.heading("Quick Open");
                    self.refresh_files();
                    let enter = text_field(ui, query, "File name or relative path", focus);
                    let mut chosen = None;
                    if let (Some(files),Some(workspace))=(&mut self.files,&self.workspace){
                        files.rank(query);
                        let matches=files.matches();
                        if enter {chosen=matches.first().map(|i|files.paths[*i].clone());}
                        if matches.is_empty() { ui.weak("No matching files"); }
                        ScrollArea::vertical().max_height(320.0).show_rows(ui, 24.0, matches.len(), |ui, range| {
                            for i in &matches[range] {
                                let path=&files.paths[*i];
                                let label=path.strip_prefix(&workspace.root).unwrap_or(path).to_string_lossy();
                                if ui.add(Button::new(label.as_ref()).frame(false).truncate()).clicked() {
                                    chosen = Some((*path).clone());
                                }
                            }
                        });
                    } else { ui.spinner(); }
                    if let Some(path) = chosen {
                        let result = self.open_doc(path, None);
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::Diff { title, lines } | Dialog::RecoveryDiff { title, lines } => {
                    ui.heading(title.as_str());
                    copy_diff(ui, lines);
                    diff_lines(ui, lines, ui.scope_id());
                }
                Dialog::TurnDiff { key, turn, file } => {
                    ui.heading("Changes in this reply");
                    let mut open = None;
                    if let Some(changes) = self.thread_index(*key)
                        .and_then(|index| self.conversations[index].transcript.changes.get(turn))
                        .filter(|changes| !changes.files.is_empty())
                    {
                        let workspace = self.workspace.as_ref().map(|workspace| workspace.root.as_path());
                        *file = (*file).min(changes.files.len() - 1);
                        egui::ComboBox::from_id_salt("turn-diff-file")
                            .width(ui.available_width().min(480.0))
                            .selected_text(changes.files[*file].path_in(workspace).display().to_string())
                            .truncate()
                            .show_ui(ui, |ui| {
                                for (index, changed) in changes.files.iter().enumerate() {
                                    ui.selectable_value(file, index, changed.path_in(workspace).display().to_string());
                                }
                            }).response.on_hover_cursor(CursorIcon::PointingHand);
                        let selected = &changes.files[*file];
                        ui.horizontal(|ui| {
                            diff_counts(ui, selected.added, selected.removed);
                            copy_diff(ui, &selected.lines);
                            if let Some(edit) = &selected.undo {
                                if ui.button("Open file").clicked() {
                                    open = Some(edit.path.clone());
                                }
                                if ui.button("Undo edit…").clicked() {
                                    next = Some(Dialog::Reverse { key: *key, turn: *turn, edit: edit.clone() });
                                    keep = false;
                                }
                            }
                        });
                        diff_lines(ui, &selected.lines, ui.scope_id().with((*key, *turn, *file)));
                    } else {
                        ui.weak("No changes available for this reply");
                    }
                    if let Some(path) = open {
                        let result = self.open_doc(path, None);
                        self.report(result);
                        keep = false;
                    }
                }
                Dialog::Reverse { key, turn, edit } => {
                    ui.heading("Reverse this agent edit?");
                    ui.monospace(edit.path.display().to_string());
                    ui.label("Oxide will check that the file still matches the agent’s last client write.");
                    if ui.button("Reverse edit").clicked() {
                        let result = self.workspace().and_then(|workspace| workspace.reverse(edit));
                        if result.is_ok() {
                            if let Some(index) = self.thread_index(*key)
                                && let Some(changes) = self.conversations[index].transcript.changes.get_mut(turn)
                            {
                                changes.files.retain(|change| change.path != edit.path);
                            }
                            keep = false;
                        }
                        self.report(result);
                    }
                }
                Dialog::Auth { key, method } => {
                    ui.heading("Agent terminal sign-in");
                    ui.label("Start the configured agent interactively using its advertised authentication options.");
                    ui.monospace(format!("Additional arguments\n{:#?}", method.args));
                    if !method.env.is_empty() {
                        ui.monospace(format!("Environment overrides\n{}", method.env.keys().cloned().collect::<Vec<_>>().join(", ")));
                    }
                    if primary(ui, "Open authentication terminal").clicked() {
                        let result = self.start_auth(*key, method.clone());
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::ImagePreview { label, texture, zoom } => {
                    keep = !image_preview_contents(ui, label, texture, zoom, preview_height).clicked();
                }
                Dialog::Link(url) => {
                    ui.heading("Open external link?");
                    ui.monospace(url.as_str());
                    if primary(ui, "Open in browser").clicked() {
                        self.open_browser(url.clone());
                        keep = false;
                    }
                }
                Dialog::RemoveHistory { workspace, agent, entry, provider } => {
                    let confirm = if let Some((_, title)) = entry.as_ref() {
                        ui.heading("Delete conversation?");
                        ui.label(RichText::new(title.as_str()).strong());
                        ui.weak("Remove this conversation from Oxide history.");
                        "Delete conversation"
                    } else {
                        ui.heading("Clear all history?");
                        ui.label("Remove all saved Oxide conversations for this agent and workspace.");
                        "Clear all history"
                    };
                    ui.add_space(8.0);
                    ui.with_layout(egui::Layout::right_to_left(Align::Center).with_main_wrap(true), |ui| {
                        let confirm = RichText::new(confirm).color(diff_color(ui, similar::ChangeTag::Delete));
                        if ui.button(confirm).clicked() {
                            let result = self.remove_history(workspace, agent, entry.as_ref().map(|(id, _)| id.as_str()));
                            keep = result.is_err();
                            self.report(result);
                        }
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                        if let (Some(key), Some((id, _))) = (provider, entry)
                            && ui.button("Delete from agent too").clicked()
                        {
                            let result = self.manager.send(*key, Command::Delete(id.clone()));
                            keep = result.is_err();
                            self.report(result);
                        }
                    });
                }
                Dialog::CodexInfo { title, text } => {
                    ui.heading(*title);
                    ScrollArea::vertical().max_height(380.0).show(ui, |ui| { ui.label(text.as_str()); });
                }
                Dialog::CodexFeedback { key, input, classification, include_logs } => {
                    ui.heading("Codex feedback");
                    ui.horizontal_wrapped(|ui| {
                        for (value, label) in [
                            ("bug", "Bug"), ("bad_result", "Bad result"),
                            ("good_result", "Good result"), ("other", "Other"),
                        ] {
                            ui.selectable_value(classification, value, label);
                        }
                    });
                    let response = ui.add(TextEdit::multiline(input)
                        .desired_width(f32::INFINITY).desired_rows(4).char_limit(2000)
                        .hint_text("What would you like OpenAI to know?"));
                    if focus { response.request_focus(); }
                    ui.checkbox(include_logs, "Include Codex session logs").on_hover_cursor(CursorIcon::PointingHand);
                    if ui.add_enabled(!input.trim().is_empty(), Button::new("Send feedback to OpenAI")).clicked() {
                        self.send_agent(*key, Command::CodexFeedback {
                            text: input.trim().into(),
                            classification,
                            include_logs: *include_logs,
                        });
                        keep = false;
                    }
                }
                Dialog::SessionInfo(text) => {
                    ui.heading("Agent session");
                    ui.label(text.as_str());
                }
                Dialog::AgentReview { key, branch } => {
                    ui.heading("Code review");
                    ui.horizontal_wrapped(|ui| {
                        if ui.selectable_label(branch.is_none(), "Uncommitted changes").clicked() {
                            *branch = None;
                        }
                        if ui.selectable_label(branch.is_some(), "Compare with a branch").clicked() && branch.is_none() {
                            *branch = Some(String::new());
                        }
                    });
                    if let Some(branch) = branch {
                        ui.add(TextEdit::singleline(branch).char_limit(512)
                            .desired_width(f32::INFINITY).hint_text("Base branch"));
                        if !self.git.branches.is_empty() {
                            egui::ComboBox::from_id_salt("codex-review-branch")
                                .selected_text("Local branches")
                                .show_ui(ui, |ui| {
                                    for name in &self.git.branches {
                                        if ui.selectable_label(branch == name, name).clicked() {
                                            branch.clone_from(name);
                                            ui.close();
                                        }
                                    }
                                }).response.on_hover_cursor(CursorIcon::PointingHand);
                        }
                    }
                    if ui.add_enabled(branch.as_deref().is_none_or(|name| !name.trim().is_empty()), Button::new("Start review")).clicked() {
                        let result = self.review_agent_changes(*key, branch.as_deref().map(str::trim));
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::RenameConversation { key, name } => {
                    ui.heading("Rename conversation");
                    let response = ui.add(TextEdit::singleline(name).char_limit(160).desired_width(f32::INFINITY));
                    if focus { response.request_focus(); }
                    let enter = response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter));
                    let valid = !name.trim().is_empty();
                    if (ui.add_enabled(valid, Button::new("Rename")).clicked() || enter) && valid {
                        let result = self.rename_conversation(*key, name.trim());
                        keep = result.is_err();
                        self.report(result);
                    }
                }
                Dialog::CodexGoal { key, objective, status } => {
                    ui.heading("Codex goal");
                    if let Some(status) = status.as_deref() {
                        ui.weak(format!("Status · {status}"));
                    }
                    let response = ui.add(TextEdit::multiline(objective).char_limit(4000).desired_rows(3)
                        .desired_width(f32::INFINITY).hint_text("Objective"));
                    if focus { response.request_focus(); }
                    let mut command = None;
                    ui.horizontal_wrapped(|ui| {
                        if ui.add_enabled(!objective.trim().is_empty(), Button::new("Set goal")).clicked() {
                            command = Some(format!("/goal set {}", objective.trim()));
                        }
                        if let Some(status) = status.as_deref() {
                            if status == "active" && ui.button("Pause").clicked() {
                                command = Some("/goal pause".into());
                            }
                            if status == "paused" && ui.button("Resume").clicked() {
                                command = Some("/goal resume".into());
                            }
                            if ui.button("Clear goal").clicked() {
                                command = Some("/goal clear".into());
                            }
                        }
                    });
                    if let Some(command) = command {
                        let result = self.run_codex_command(*key, command);
                        keep = result.is_err();
                        self.report(result);
                    }
                }
            }
            if keep && !history_confirmation && !image_preview && !matches!(dialog, Dialog::AppUpdate(_)) {
                ui.separator();
                let close = match dialog {
                    Dialog::AgentUpdates => "Later",
                    Dialog::Comparing(_) | Dialog::RecoveryDiff { .. } => "Back to recovery",
                    _ => "Close",
                };
                if ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| ui.button(close)).inner.clicked() {
                    keep = false;
                }
            }
        });
        if response.should_close() {
            keep = false;
        }
        if keep {
            self.dialog = Some(dialog);
        } else {
            if let Some(next) = next {
                self.show_dialog(next);
            } else if matches!(dialog, Dialog::Comparing(_) | Dialog::RecoveryDiff { .. }) {
                self.show_dialog(Dialog::Recover);
            }
        }
    }

    pub fn approvals(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.questions.front_mut() else {
            return;
        };
        let agent = self
            .conversations
            .iter()
            .find(|thread| thread.key == pending.key)
            .map(|thread| thread.profile.as_str())
            .unwrap_or("Agent");
        let mut action = None;
        let window = Modal::new(egui::Id::unique("acp-interaction")).show(ctx, |ui| {
            ui.set_width(520.0);
            ui.label(RichText::new(agent).color(accent(ui)).strong());
            ScrollArea::vertical().max_height(430.0).show(ui, |ui| {
                match &pending.question.request {
                    Interaction::Permission { title, options, details } => {
                        ui.heading("Tool permission");
                        ui.label(title);
                        if !details.is_empty() {
                            egui::CollapsingHeader::new("Tool arguments")
                                .show(ui, |ui| { ui.monospace(details); })
                                .header_response.on_hover_cursor(CursorIcon::PointingHand);
                        }
                        ui.horizontal_wrapped(|ui| {
                            for option in options {
                                if ui.button(&option.label).on_hover_text(&option.description).clicked()
                                    && let Some(id) = option.value.as_str() {
                                    action = Some(Decision::Selected(id.to_owned()));
                                }
                            }
                        });
                    }
                    Interaction::Terminal { command, args, cwd, env } => {
                        ui.heading("Agent terminal command");
                        ui.label("Approve the command for this workspace. It will run under your account.");
                        ui.monospace(format!("{command:?} {args:?}"));
                        ui.weak(cwd.display().to_string());
                        if !env.is_empty() {
                            egui::CollapsingHeader::new(format!("Environment overrides ({})", env.len())).show(ui, |ui| {
                                for (key, value) in env { ui.monospace(format!("{key} = {value:?}")); }
                            }).header_response.on_hover_cursor(CursorIcon::PointingHand);
                        }
                        ui.horizontal(|ui| {
                            if primary(ui, "Run once").clicked() { action = Some(Decision::Allow); }
                            if ui.button("Deny").clicked() { action = Some(Decision::Deny); }
                        });
                    }
                    Interaction::Form { .. } => action = form(ui, pending),
                }
            });
            if ui.button("Cancel request").clicked() { action = Some(Decision::Cancel); }
        });
        if window.should_close() && action.is_none() {
            action = Some(Decision::Cancel);
        }
        if let Some(action) = action
            && let Some(pending) = self.questions.pop_front()
        {
            let _ = pending.question.answer.send(action);
        }
    }
}

pub(super) fn copy_diff(ui: &mut Ui, lines: &crate::git::Diff) {
    if ui.button("Copy diff").clicked() {
        ui.ctx().copy_text(
            lines
                .iter()
                .map(|(_, line)| line.as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
}

fn diff_lines(ui: &mut Ui, lines: &crate::git::Diff, id: egui::Id) {
    if lines.is_empty() {
        ui.weak("No text changes");
        return;
    }
    ScrollArea::both().id_salt(id).max_height(500.0).show_rows(
        ui,
        19.0,
        lines.len(),
        |ui, rows| {
            for (tag, line) in &lines[rows] {
                ui.label(RichText::new(line).monospace().color(diff_color(ui, *tag)));
            }
        },
    );
}

fn text_field(ui: &mut Ui, text: &mut String, hint: &str, focus: bool) -> bool {
    let response = ui.add(
        TextEdit::singleline(text)
            .char_limit(2048)
            .desired_width(f32::INFINITY)
            .hint_text(hint),
    );
    if focus {
        response.request_focus();
    }
    response.lost_focus() && ui.input(|input| input.key_pressed(Key::Enter))
}

fn form(ui: &mut Ui, pending: &mut Pending) -> Option<Decision> {
    let Interaction::Form { message, schema } = &pending.question.request else {
        return None;
    };
    ui.heading("Agent question");
    ui.label(message);
    let mut content = BTreeMap::new();
    let mut valid = true;
    if let Some(properties) = schema["properties"].as_object() {
        if properties.len() > 32 {
            valid = false;
            ui.weak("This form exceeds 32 fields.");
        }
        let required = schema["required"].as_array();
        for (key, property) in properties.iter().take(32) {
            let required = required.is_some_and(|list| list.contains(&json!(key)));
            let title = property["title"].as_str().unwrap_or(key);
            heading(ui, &format!("{title}{}", if required { " *" } else { "" }));
            if let Some(desc) = property["description"].as_str() {
                ui.weak(desc);
            }
            let entry =
                pending
                    .form
                    .entry(key.clone())
                    .or_insert_with(|| match &property["default"] {
                        Value::Null => String::new(),
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    });
            let kind = property["type"].as_str().unwrap_or("string");
            let mut choices: Vec<(String, String)> = property["enum"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|option| {
                    Some((option.as_str()?.to_owned(), option.as_str()?.to_owned()))
                })
                .collect();
            choices.extend(
                property["oneOf"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| {
                        Some((
                            option["const"].as_str()?.to_owned(),
                            option["title"].as_str()?.to_owned(),
                        ))
                    }),
            );
            let field = if kind == "boolean" {
                choices = vec![("true".into(), "Yes".into()), ("false".into(), "No".into())];
                choose(ui, key, entry, &choices);
                entry.parse::<bool>().ok().map(Value::Bool)
            } else if kind == "array" {
                let mut selected: Vec<String> = serde_json::from_str(entry).unwrap_or_default();
                let options = property["items"]["enum"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| {
                        Some((option.as_str()?.to_owned(), option.as_str()?.to_owned()))
                    })
                    .chain(
                        property["items"]["anyOf"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|option| {
                                Some((
                                    option["const"].as_str()?.to_owned(),
                                    option["title"].as_str()?.to_owned(),
                                ))
                            }),
                    );
                for (value, title) in options.take(60) {
                    let mut checked = selected.contains(&value);
                    if ui
                        .checkbox(&mut checked, title)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .changed()
                    {
                        if checked {
                            selected.push(value);
                        } else {
                            selected.retain(|item| item != &value);
                        }
                    }
                }
                *entry = serde_json::to_string(&selected).unwrap_or_default();
                if !required && selected.is_empty() {
                    None
                } else {
                    Some(json!(selected))
                }
            } else if !choices.is_empty() {
                choose(ui, key, entry, &choices);
                choices
                    .iter()
                    .find(|(value, _)| value == entry)
                    .map(|(value, _)| json!(value))
            } else {
                ui.add(
                    TextEdit::singleline(entry)
                        .char_limit(4096)
                        .desired_width(f32::INFINITY),
                );
                match kind {
                    "integer" => entry.parse::<i64>().ok().map(|number| json!(number)),
                    "number" => entry
                        .parse::<f64>()
                        .ok()
                        .filter(|n| n.is_finite())
                        .map(|n| json!(n)),
                    "string" if !entry.is_empty() => Some(json!(entry)),
                    _ => None,
                }
            };
            if let Some(value) = field {
                let mut field_ok = true;
                if let Some(number) = value.as_f64() {
                    field_ok &= property["minimum"].as_f64().is_none_or(|min| number >= min);
                    field_ok &= property["maximum"].as_f64().is_none_or(|max| number <= max);
                }
                if let Some(length) = value
                    .as_str()
                    .map(|text| text.chars().count())
                    .or_else(|| value.as_array().map(Vec::len))
                {
                    let (min, max) = if kind == "array" {
                        ("minItems", "maxItems")
                    } else {
                        ("minLength", "maxLength")
                    };
                    field_ok &= property[min]
                        .as_u64()
                        .is_none_or(|min| length as u64 >= min);
                    field_ok &= property[max]
                        .as_u64()
                        .is_none_or(|max| length as u64 <= max);
                }
                valid &= field_ok;
                if !field_ok {
                    ui.weak("Value is outside the allowed range.");
                }
                content.insert(key.clone(), value);
            } else if required || !entry.is_empty() {
                ui.weak("Enter a valid value.");
                valid = false;
            }
        }
    }
    ui.horizontal(|ui| {
        if ui.add_enabled(valid, Button::new("Send answer")).clicked() {
            Some(Decision::Form(content))
        } else if ui.button("Decline").clicked() {
            Some(Decision::Deny)
        } else {
            None
        }
    })
    .inner
}

fn choose(ui: &mut Ui, key: &str, entry: &mut String, choices: &[(String, String)]) {
    let title = choices
        .iter()
        .find(|(value, _)| value == entry)
        .map_or("Select…", |(_, title)| title);
    egui::ComboBox::from_id_salt(("form-select", key))
        .selected_text(title)
        .show_ui(ui, |ui| {
            ui.selectable_value(entry, String::new(), "Select…");
            for (value, title) in choices {
                ui.selectable_value(entry, value.clone(), title);
            }
        })
        .response
        .on_hover_cursor(CursorIcon::PointingHand);
}

pub fn parse_link(url: &str, root: &std::path::Path) -> Option<(PathBuf, Option<usize>)> {
    if url.contains("://") && !url.starts_with("file:///") {
        return None;
    }
    if url.contains('\0') {
        return None;
    }
    let url = url.strip_prefix("file://").unwrap_or(url);
    let (path, line) = if let Some((path, suffix)) = url.rsplit_once("#L") {
        (
            path,
            suffix.split('-').next().and_then(|line| line.parse().ok()),
        )
    } else if let Some((path, suffix)) = url.rsplit_once(':') {
        if let Ok(line) = suffix.parse() {
            if let Some((path, previous)) = path.rsplit_once(':')
                && let Ok(previous) = previous.parse()
            {
                (path, Some(previous))
            } else {
                (path, Some(line))
            }
        } else {
            (url, None)
        }
    } else {
        (url, None)
    };
    let bytes = path.as_bytes();
    let mut result = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            result.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    let path = root.join(crate::git::path_bytes(&result));
    Some((path, line))
}

fn image_preview_contents(
    ui: &mut Ui,
    label: &str,
    texture: &egui::TextureHandle,
    zoom: &mut f32,
    preview_height: f32,
) -> egui::Response {
    let viewport = egui::vec2(ui.available_width(), preview_height);
    let header = egui::vec2(viewport.x, ui.spacing().interact_size.y);
    // Reserve one row so the centered controls cannot consume the modal's height.
    let close = ui
        .allocate_ui_with_layout(header, egui::Layout::right_to_left(Align::Center), |ui| {
            let close = ui.button("×").on_hover_text("Close preview");
            let title = egui::vec2(ui.available_width(), header.y);
            ui.allocate_ui_with_layout(title, egui::Layout::left_to_right(Align::Center), |ui| {
                ui.add(egui::Label::new(RichText::new(label).heading()).truncate())
                    .on_hover_text(label);
            });
            close
        })
        .inner;

    let size = texture.resolution_vec2();
    let fit = (viewport.x / size.x).min(viewport.y / size.y).min(2.0);
    ui.horizontal(|ui| {
        if ui
            .add_enabled(*zoom > 1.0, Button::new("−"))
            .on_hover_text("Zoom out")
            .clicked()
        {
            *zoom = (*zoom / 1.25).max(1.0);
        }
        if ui
            .add_enabled(*zoom < 4.0, Button::new("+"))
            .on_hover_text("Zoom in")
            .clicked()
        {
            *zoom = (*zoom * 1.25).min(4.0);
        }
        if ui.add_enabled(*zoom != 1.0, Button::new("Fit")).clicked() {
            *zoom = 1.0;
        }
        ui.label(format!("{:.0}%", *zoom * 100.0))
            .on_hover_text("Zoom relative to fit");
    });
    ScrollArea::both()
        .id_salt("image-preview")
        .scroll_source(
            egui::scroll_area::ScrollSource::DRAG | egui::scroll_area::ScrollSource::SCROLL_BAR,
        )
        .max_width(viewport.x)
        .max_height(viewport.y)
        .min_scrolled_height(viewport.y)
        .show(ui, |ui| {
            if ui.rect_contains_pointer(ui.clip_rect()) {
                let scroll_speed = ui
                    .ctx()
                    .options(|options| options.input_options.scroll_zoom_speed);
                let zoom_delta = ui.input_mut(|input| {
                    let wheel_delta = std::mem::take(&mut input.smooth_scroll_delta.y);
                    input.zoom_delta() * (wheel_delta * scroll_speed).exp()
                });
                let new_zoom = (*zoom * zoom_delta).clamp(1.0, 4.0);
                if new_zoom != *zoom {
                    *zoom = new_zoom;
                    ui.ctx().request_repaint();
                }
            }
            let display_size = size * (fit * *zoom);
            ui.horizontal(|ui| {
                ui.add_space(((viewport.x - display_size.x) * 0.5).max(0.0));
                ui.image((texture.id(), display_size));
            });
        });
    close
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_zooms_image_preview_without_modifiers() {
        let ctx = egui::Context::default();
        let image = ctx.load_texture(
            "preview test",
            egui::ColorImage::filled([400, 300], egui::Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let mut zoom = 1.0;
        let mut render = |events| {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    events,
                    ..Default::default()
                },
                |ui| {
                    ui.set_width(400.0);
                    image_preview_contents(ui, "Clipboard.png", &image, &mut zoom, 300.0);
                },
            );
            output.textures_delta.clear();
            zoom
        };
        let wheel = |y| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, y),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
            modifiers: egui::Modifiers::NONE,
        };

        render(Vec::new());
        let zoomed = render(vec![
            egui::Event::PointerMoved(egui::pos2(120.0, 120.0)),
            wheel(100.0),
        ]);
        assert!(zoomed > 1.0);
        let reduced = render(vec![wheel(-200.0)]);
        assert!(reduced < zoomed);
        let outside = render(vec![
            egui::Event::PointerMoved(egui::pos2(120.0, 10.0)),
            wheel(100.0),
        ]);
        assert_eq!(outside, reduced);
    }

    #[test]
    fn image_preview_keeps_header_and_image_on_screen() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(2560.0, 1349.0));
        let image = ctx.load_texture(
            "preview test",
            egui::ColorImage::filled([1200, 632], egui::Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );

        for mut zoom in [1.0, 4.0] {
            let mut modal_rect = egui::Rect::NOTHING;
            let mut close_rect = egui::Rect::NOTHING;
            for frame in 0..3 {
                let mut output = ctx.run_ui(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |_| {
                        let preview =
                            Modal::new(egui::Id::unique("preview layout test")).show(&ctx, |ui| {
                                ui.set_width(screen.width() * 0.9);
                                image_preview_contents(
                                    ui,
                                    "Clipboard.png",
                                    &image,
                                    &mut zoom,
                                    screen.height() * 0.9 - 72.0,
                                )
                            });
                        modal_rect = preview.response.rect;
                        close_rect = preview.inner.rect;
                    },
                );
                output.textures_delta.clear();
                if frame != 2 {
                    continue;
                }
                assert!(screen.contains_rect(modal_rect), "{modal_rect:?}");
                assert!(close_rect.top() - modal_rect.top() < 24.0);
                assert!(modal_rect.right() - close_rect.right() < 24.0);

                let primitives = ctx.tessellate(output.shapes, output.pixels_per_point);
                let visible = primitives
                    .iter()
                    .find_map(|item| match &item.primitive {
                        egui::epaint::Primitive::Mesh(mesh) if mesh.texture_id == image.id() => {
                            Some(mesh.calc_bounds().intersect(item.clip_rect))
                        }
                        _ => None,
                    })
                    .expect("preview image should be painted");
                assert!(visible.top() > close_rect.bottom());
                assert!(
                    visible.height() > screen.height() * 0.75,
                    "zoom {zoom}: {visible:?} in {modal_rect:?}"
                );
            }
        }
    }
}
