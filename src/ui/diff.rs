use super::{dialogs::copy_diff, overview::Overview, workbench::diff_color};
use crate::{
    app::GitDiffTab,
    git::{DiffLine, FileDiff},
};
use eframe::egui::{Align2, FontId, Painter, Rect, ScrollArea, Stroke, Ui, pos2, vec2};
use similar::ChangeTag;
use std::path::Path;

const GUTTER: f32 = 51.0;

pub(super) fn show(ui: &mut Ui, tab: &GitDiffTab, relative: &Path) -> bool {
    let mut open = false;
    ui.horizontal_wrapped(|ui| {
        ui.weak(relative.display().to_string());
        if tab.path.is_file() && ui.button("Open file").clicked() {
            open = true;
        }
        if let Some(Ok(diff)) = &tab.result {
            copy_diff(ui, &diff.patch);
        }
    });
    ui.separator();
    match &tab.result {
        None => {
            ui.spinner();
        }
        Some(Err(error)) => {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        Some(Ok(diff)) if diff.rows.is_empty() => {
            if diff.patch.is_empty() {
                ui.weak("No text changes");
            } else {
                ScrollArea::both().id_salt(tab.key).show(ui, |ui| {
                    for (_, line) in &diff.patch {
                        ui.monospace(line);
                    }
                });
            }
        }
        Some(Ok(diff)) => {
            ui.columns(2, |columns| {
                columns[0].strong(if tab.staged { "HEAD" } else { "Index" });
                columns[1].strong(if tab.staged { "Index" } else { "Working tree" });
            });
            if diff.truncated {
                ui.weak("Diff preview reached the line limit.");
            } else if diff.context_limited {
                ui.weak("Showing changed sections of this file.");
            }
            ui.separator();
            comparison(ui, diff, tab.key);
        }
    }
    open
}

fn comparison(ui: &mut Ui, diff: &FileDiff, key: u64) {
    const ROW_HEIGHT: f32 = 20.0;
    let font = FontId::monospace(13.0);
    let glyph_width = ui.fonts_mut(|fonts| fonts.glyph_width(&font, 'M'));
    let line_width = diff.max_columns as f32 * glyph_width + GUTTER + 10.0;
    let overview = Overview::reserve(ui, ui.make_persistent_id(("diff-overview", key)));
    let scroll = ScrollArea::both()
        .id_salt(("git-diff", key))
        .auto_shrink([false, false]);
    let output = overview.scroll(scroll).show_viewport(ui, |ui, viewport| {
        let pane_width = viewport.width() / 2.0;
        let overflow = (line_width - pane_width).max(0.0);
        ui.set_min_size(vec2(
            viewport.width() + overflow,
            diff.rows.len() as f32 * ROW_HEIGHT,
        ));
        let origin = ui.max_rect().min;
        let screen = viewport.translate(origin.to_vec2());
        let divider = screen.center().x;
        let left = Rect::from_min_max(screen.min, pos2(divider, screen.bottom()));
        let right = Rect::from_min_max(pos2(divider, screen.top()), screen.max);
        let painter = ui.painter_at(screen);
        painter.rect_filled(screen, 0.0, ui.visuals().extreme_bg_color);
        let first = (viewport.top() / ROW_HEIGHT).floor() as usize;
        let end = ((viewport.bottom() / ROW_HEIGHT).ceil() as usize).min(diff.rows.len());
        for index in first.min(end)..end {
            let row = &diff.rows[index];
            let y = origin.y + index as f32 * ROW_HEIGHT;
            let left_row = Rect::from_min_size(pos2(left.left(), y), vec2(pane_width, ROW_HEIGHT));
            let right_row =
                Rect::from_min_size(pos2(right.left(), y), vec2(pane_width, ROW_HEIGHT));
            if row.before.is_none() && row.after.is_none() {
                for rect in [left_row, right_row] {
                    painter.rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
                    painter.text(
                        rect.left_center() + vec2(12.0, 0.0),
                        Align2::LEFT_CENTER,
                        "⋯",
                        font.clone(),
                        ui.visuals().weak_text_color(),
                    );
                }
                continue;
            }
            draw_line(
                ui,
                &painter,
                diff,
                row.before,
                left_row,
                viewport.left(),
                &font,
            );
            draw_line(
                ui,
                &painter,
                diff,
                row.after,
                right_row,
                viewport.left(),
                &font,
            );
        }
        painter.vline(
            divider,
            screen.y_range(),
            Stroke::new(1.0, ui.visuals().widgets.noninteractive.bg_stroke.color),
        );
    });
    overview.paint(ui, &output, diff.rows.len(), &diff.marks, true);
}

fn draw_line(
    ui: &Ui,
    painter: &Painter,
    diff: &FileDiff,
    line: Option<DiffLine>,
    rect: Rect,
    offset: f32,
    font: &FontId,
) {
    let Some(line) = line else {
        painter.rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
        return;
    };
    let (tag, text) = &diff.patch[line.patch_index];
    let color = diff_color(ui, *tag);
    if *tag != ChangeTag::Equal {
        let background = ui.visuals().extreme_bg_color.lerp_to_gamma(color, 0.20);
        painter.rect_filled(rect, 0.0, background);
        painter.rect_filled(
            Rect::from_min_size(rect.min, vec2(2.0, rect.height())),
            0.0,
            color,
        );
    }
    painter.text(
        pos2(rect.left() + GUTTER - 14.0, rect.center().y),
        Align2::RIGHT_CENTER,
        line.number.to_string(),
        FontId::monospace(11.0),
        ui.visuals().weak_text_color(),
    );
    let code = Rect::from_min_max(pos2(rect.left() + GUTTER, rect.top()), rect.max);
    let text = &text[1..];
    let text = if text.contains('\t') {
        std::borrow::Cow::Owned(text.replace('\t', "    "))
    } else {
        text.into()
    };
    painter.with_clip_rect(code).text(
        pos2(code.left() + 4.0 - offset, code.center().y),
        Align2::LEFT_CENTER,
        text,
        font.clone(),
        color,
    );
}
