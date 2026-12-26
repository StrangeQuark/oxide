use super::{heading, primary};
use crate::{
    app::{Ide, SearchState},
    search::{Hit, MAX_HITS},
};
use eframe::egui::{
    Align, Button, CursorIcon, Layout, RichText, Role, ScrollArea, Sense, TextEdit, TextStyle,
    TextWrapMode, Ui, WidgetInfo, WidgetText, vec2,
};
use std::path::Path;

impl Ide {
    pub(super) fn search_panel(&mut self, ui: &mut Ui) {
        heading(ui, "Search");
        if self.workspace.is_none() {
            ui.weak("Open a folder to search its files.");
            if primary(ui, "Open Folder").clicked() {
                self.choose_folder();
            }
            return;
        }
        let search = &mut self.workspace_search;
        let changed = ui
            .allocate_ui_with_layout(
                vec2(ui.available_width(), 24.0),
                Layout::right_to_left(Align::Center),
                |ui| {
                    let regex = ui
                        .add(
                            Button::selectable(search.regex, RichText::new(".*").monospace())
                                .min_size(vec2(28.0, 24.0)),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Use regular expression");
                    regex.widget_info(|| {
                        WidgetInfo::selected(
                            Role::Button,
                            ui.is_enabled(),
                            search.regex,
                            "Use regular expression",
                        )
                    });
                    if regex.clicked() {
                        search.regex = !search.regex;
                        search.focus = true;
                    }
                    let field = ui
                        .add(
                            TextEdit::singleline(&mut search.query)
                                .hint_text("Search file contents")
                                .desired_width(f32::INFINITY)
                                .min_size(vec2(0.0, 24.0)),
                        )
                        .on_hover_text("Searches files up to 1 MiB");
                    if std::mem::take(&mut search.focus) {
                        field.request_focus();
                    }
                    field.changed() || regex.clicked()
                },
            )
            .inner;
        if changed {
            self.search_workspace();
        }
        let hits = match &self.workspace_search.state {
            SearchState::Idle => &[][..],
            SearchState::Searching => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.weak("Searching…");
                });
                &[]
            }
            SearchState::Failed(error) => {
                ui.colored_label(ui.visuals().error_fg_color, error);
                &[]
            }
            SearchState::Results(hits) => {
                match hits.len() {
                    0 => ui.weak("No matches"),
                    1 => ui.weak("1 match"),
                    MAX_HITS => ui.weak(format!("{MAX_HITS} matches · limit reached")),
                    count => ui.weak(format!("{count} matches")),
                };
                hits.as_slice()
            }
        };
        let root = &self.workspace.as_ref().unwrap().root;
        let target = ScrollArea::vertical()
            .id_salt("workspace-search-results")
            .auto_shrink([false, false])
            .show_rows(ui, 36.0, hits.len(), |ui, range| {
                let mut target = None;
                for hit in &hits[range] {
                    if search_hit(ui, root, hit) {
                        target = Some((hit.path.clone(), hit.line));
                    }
                }
                target
            })
            .inner;
        if let Some((path, line)) = target {
            let result = self.open_doc(path, Some(line));
            self.report(result);
        }
    }
}

fn search_hit(ui: &mut Ui, root: &Path, hit: &Hit) -> bool {
    let path = hit.path.strip_prefix(root).unwrap_or(&hit.path);
    let location = format!("{}:{}", path.display(), hit.line);
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
    let response = response
        .on_hover_cursor(CursorIcon::PointingHand)
        .on_hover_ui(|ui| {
            ui.label(&location);
            ui.monospace(&hit.text);
        });
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), &location));
    let style = ui.style().interact(&response);
    if response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, style.corner_radius, style.weak_bg_fill);
    }
    for (text, top, color) in [
        (RichText::new(location).strong(), 2.0, style.fg_stroke.color),
        (
            RichText::new(&hit.text).monospace(),
            19.0,
            ui.visuals().weak_text_color(),
        ),
    ] {
        let galley = WidgetText::from(text).into_galley(
            ui,
            Some(TextWrapMode::Truncate),
            (rect.width() - 10.0).max(0.0),
            TextStyle::Body,
        );
        ui.painter()
            .galley(rect.min + vec2(5.0, top), galley, color);
    }
    response.clicked()
}
