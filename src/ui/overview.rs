use super::workbench::diff_color;
use crate::git::{ChangeKind, ChangeMark};
use eframe::egui::{
    Color32, CursorIcon, Frame, Id, Panel, Rect, Response, ScrollArea, Sense, Shape, Stroke, Ui,
    containers::scroll_area::ScrollAreaOutput, pos2, vec2,
};
use similar::ChangeTag;
use std::ops::Range;

const WIDTH: f32 = 28.0;

pub(super) struct Overview(Response);

impl Overview {
    pub fn reserve(ui: &mut Ui, id: Id) -> Self {
        let response = Panel::right(id)
            .exact_size(WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::NONE)
            .show(ui, |ui| {
                ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag())
                    .1
            })
            .inner;
        Self(response)
    }

    pub fn scroll(&self, scroll: ScrollArea) -> ScrollArea {
        let jump = self
            .0
            .ctx
            .data_mut(|data| data.remove_temp::<f32>(self.0.id));
        if let Some(offset) = jump {
            scroll.vertical_scroll_offset(offset)
        } else {
            scroll
        }
    }

    pub fn paint(
        self,
        ui: &Ui,
        output: &ScrollAreaOutput<impl Sized>,
        count: usize,
        marks: &[ChangeMark],
        split: bool,
    ) {
        let response = self.0;
        let track = Rect::from_min_max(
            pos2(response.rect.left(), output.inner_rect.top()),
            pos2(response.rect.right(), output.inner_rect.bottom()),
        )
        .shrink2(vec2(1.0, 0.0));
        if count == 0 || track.height() <= 0.0 {
            return;
        }
        let painter = ui.painter_at(track);
        painter.rect_filled(track, 0.0, ui.visuals().faint_bg_color);
        let span = |row: usize| track.top() + track.height() * row.min(count) as f32 / count as f32;
        let pointer = response
            .hover_pos()
            .or_else(|| response.interact_pointer_pos());
        let mut hit = None;
        for mark in marks {
            let (left, right) = if !split {
                (track.left() + 1.0, track.right() - 1.0)
            } else if mark.kind == ChangeKind::Deleted {
                (track.left(), track.center().x - 0.5)
            } else {
                (track.center().x + 0.5, track.right())
            };
            let height = (span(mark.rows.end) - span(mark.rows.start))
                .max(3.0)
                .min(track.height());
            let top = span(mark.rows.start).min(track.bottom() - height);
            let rect = Rect::from_min_max(pos2(left, top), pos2(right, top + height));
            painter.rect_filled(rect, 1.0, color(ui, mark));
            if pointer.is_some_and(|pos| rect.expand2(vec2(1.0, 1.0)).contains(pos)) {
                hit = Some(mark);
            }
        }
        let viewport = output.inner_rect.height();
        let content = output.content_size.y.max(viewport);
        if content > viewport {
            let height = (track.height() * viewport / content)
                .max(8.0)
                .min(track.height());
            let progress = output.state.clamped_offset().y / (content - viewport);
            let top = track.top() + progress.clamp(0.0, 1.0) * (track.height() - height);
            let thumb = Rect::from_min_size(pos2(track.left(), top), vec2(track.width(), height));
            painter.rect_stroke(
                thumb,
                1.0,
                Stroke::new(1.0, ui.visuals().weak_text_color()),
                eframe::egui::StrokeKind::Inside,
            );
        }
        let viewport_move =
            if let Some(pos) = pointer.filter(|_| response.clicked() || response.dragged()) {
                let position = if let Some(mark) = hit.filter(|_| response.clicked()) {
                    mark.rows.start as f32 / count as f32
                } else {
                    (pos.y - track.top()) / track.height()
                };
                Some(position * content - viewport / 2.0)
            } else if response.hovered() && content > viewport {
                let delta = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y));
                (delta != 0.0).then(|| output.state.clamped_offset().y - delta)
            } else {
                None
            };
        if let Some(offset) = viewport_move {
            let offset = offset.clamp(0.0, content - viewport);
            ui.ctx()
                .data_mut(|data| data.insert_temp(response.id, offset));
            ui.ctx().request_repaint();
        }
        let response = response.on_hover_cursor(CursorIcon::PointingHand);
        if let Some(mark) = hit.filter(|_| !response.dragged()) {
            let name = match (mark.staged, mark.kind) {
                (true, ChangeKind::Added) => "Staged addition",
                (true, ChangeKind::Modified) => "Staged modification",
                (true, ChangeKind::Deleted) => "Staged deletion",
                (false, ChangeKind::Added) => "Added lines",
                (false, ChangeKind::Modified) => "Modified lines",
                (false, ChangeKind::Deleted) => "Deleted lines",
            };
            response.on_hover_text(name);
        }
    }
}

pub(super) fn gutter(
    ui: &Ui,
    x: f32,
    visible: Range<usize>,
    count: usize,
    marks: &[ChangeMark],
    row_top: impl Fn(usize) -> f32,
) {
    let painter = ui.painter();
    let first = marks.partition_point(|mark| mark.rows.end < visible.start);
    let ends_at_eof = visible.end == count;
    for mark in &marks[first..] {
        let start = mark.rows.start.min(count);
        if start >= visible.end && !ends_at_eof {
            break;
        }
        let color = color(ui, mark);
        if mark.rows.is_empty() {
            if start >= visible.start && (start < visible.end || ends_at_eof) {
                let y = row_top(start);
                let y = if start == 0 {
                    y + 3.5
                } else if start == count {
                    y - 3.5
                } else {
                    y
                };
                painter.add(Shape::convex_polygon(
                    vec![pos2(x, y - 3.5), pos2(x + 6.0, y), pos2(x, y + 3.5)],
                    color,
                    Stroke::NONE,
                ));
            }
        } else {
            let start = start.max(visible.start);
            let end = mark.rows.end.min(visible.end);
            if start < end {
                painter.rect_filled(
                    Rect::from_min_max(pos2(x, row_top(start)), pos2(x + 3.0, row_top(end))),
                    0.0,
                    color,
                );
            }
        }
    }
}

fn color(ui: &Ui, mark: &ChangeMark) -> Color32 {
    let color = match mark.kind {
        ChangeKind::Added => diff_color(ui, ChangeTag::Insert),
        ChangeKind::Deleted => diff_color(ui, ChangeTag::Delete),
        ChangeKind::Modified if ui.visuals().dark_mode => Color32::from_rgb(120, 175, 241),
        ChangeKind::Modified => Color32::from_rgb(42, 100, 170),
    };
    if mark.staged {
        ui.visuals().extreme_bg_color.lerp_to_gamma(color, 0.63)
    } else {
        color
    }
}
