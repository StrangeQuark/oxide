use super::overview;
use crate::{
    editor::{LargeDocument, Syntax},
    git::ChangeMark,
};
use eframe::egui::{
    self, Align2, CursorIcon, Event, FontId, Id, ImeEvent, Key, Modifiers, Rect, ScrollArea, Sense,
    Ui, pos2, text::CCursor, vec2,
};
use tokio::runtime::Handle;

const ROW_HEIGHT: f32 = 19.0;
const GUTTER: f32 = 62.0;

pub(super) fn show(
    ui: &mut Ui,
    id: Id,
    document: &mut LargeDocument,
    extension: Option<&str>,
    runtime: &Handle,
    marks: (&[ChangeMark], bool),
) -> bool {
    let (marks, repository) = marks;
    let overview = repository.then(|| overview::Overview::reserve(ui, id.with("changes")));
    let mut scroll = ScrollArea::both().id_salt(id).auto_shrink([false, false]);
    if let Some(overview) = &overview {
        scroll = overview.scroll(scroll);
    }
    let font = FontId::monospace(13.0);
    let cell = ui.fonts_mut(|fonts| fonts.glyph_width(&font, '0')).max(1.0);
    let output = scroll.show_viewport(ui, |ui, viewport| {
        let body = ui
            .interact(ui.clip_rect(), id, Sense::click_and_drag())
            .on_hover_cursor(CursorIcon::Text);
        if body.clicked() || body.drag_started() || std::mem::take(&mut document.focus) {
            body.request_focus();
        }
        let mut changed = false;
        if body.has_focus() {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        ..Default::default()
                    },
                )
            });
            let events = ui.input(|input| input.events.clone());
            let page = (viewport.height() / ROW_HEIGHT).max(1.0) as usize;
            for event in events {
                changed |= input(ui, document, event, page);
            }
        }
        let count = document.rope.len_lines();
        let width = GUTTER + (document.columns as f32 + 4.0) * cell;
        let (_, rect) = ui.allocate_space(vec2(width, count as f32 * ROW_HEIGHT));
        let first = ((viewport.min.y / ROW_HEIGHT).max(0.0) as usize).min(count - 1);
        let end = ((viewport.max.y / ROW_HEIGHT).ceil() as usize + 1).clamp(first + 1, count);
        // Pull a small margin around the visible columns for cursor and horizontal scroll.
        let left = ((viewport.min.x - GUTTER) / cell).max(0.0) as usize;
        let right = ((viewport.max.x - GUTTER) / cell).max(0.0) as usize + 40;
        let columns = left.saturating_sub(8)..right;
        let visible = |document: &LargeDocument, row: usize| {
            let line = document.line_range(row);
            let start = line.start + columns.start.min(line.len());
            start..line.start + columns.end.min(line.len())
        };
        let byte_range = document.rope.char_to_byte(visible(document, first).start)
            ..document.rope.char_to_byte(visible(document, end - 1).end);
        let spans = document.visible_syntax(runtime, ui.ctx(), extension, byte_range);
        let painter = ui.painter_at(ui.clip_rect());
        let gesture = if body.drag_started() {
            ui.input(|input| input.pointer.press_origin())
                .or(body.interact_pointer_pos())
        } else if body.clicked() || body.dragged() || body.drag_stopped() {
            body.interact_pointer_pos()
        } else {
            None
        };
        let pointer_row = gesture.map(|point| {
            (((point.y - rect.top()) / ROW_HEIGHT).floor().max(0.0) as usize).clamp(first, end - 1)
        });
        for row in first..end {
            let range = visible(document, row);
            let line = document.rope.slice(range.clone()).to_string();
            let line_start = document.rope.line_to_char(row);
            let origin = pos2(
                rect.left() + GUTTER + (range.start - line_start) as f32 * cell,
                rect.top() + row as f32 * ROW_HEIGHT,
            );
            let job = Syntax::layout_spans(
                &line,
                document.rope.char_to_byte(range.start),
                spans.as_deref().unwrap_or(&[]),
                f32::INFINITY,
                ui.visuals().text_color(),
                ui.visuals().dark_mode,
            );
            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
            if let Some(point) = gesture.filter(|_| pointer_row == Some(row)) {
                let column = galley
                    .cursor_from_pos(point - origin)
                    .index
                    .0
                    .min(range.len());
                let extend = (body.dragged() && !body.drag_started() || body.drag_stopped())
                    || ui.input(|input| input.modifiers.shift);
                let caret = range.start + column;
                if body.triple_clicked() {
                    document.anchor = line_start;
                    document.caret = document.rope.line_to_char(row + 1);
                } else if body.double_clicked() {
                    select_word(document, caret, row);
                } else {
                    document.move_to(caret, extend);
                }
                document.reveal = body.dragged();
            }
            let x_at = |index: usize| {
                let cursor = CCursor::new(index.clamp(range.start, range.end) - range.start);
                origin.x + galley.pos_from_cursor(cursor).left()
            };
            let selection = document.selection();
            if selection.start < range.end && selection.end > range.start {
                let left = x_at(selection.start);
                let right = x_at(selection.end);
                painter.rect_filled(
                    Rect::from_min_max(pos2(left, origin.y), pos2(right, origin.y + ROW_HEIGHT)),
                    0.0,
                    ui.visuals().selection.bg_fill,
                );
            }
            painter.galley(origin, galley.clone(), ui.visuals().text_color());
            let caret = document.caret;
            if body.has_focus()
                && document.position(caret).0 == row
                && range.start <= caret
                && caret <= range.end
            {
                let x = x_at(caret);
                let caret_rect =
                    Rect::from_min_size(pos2(x, origin.y + 1.0), vec2(1.5, ROW_HEIGHT - 2.0));
                painter.rect_filled(caret_rect, 0.0, ui.visuals().text_color());
                ui.output_mut(|output| {
                    output.ime = Some(egui::output::IMEOutput {
                        purpose: egui::IMEPurpose::Normal,
                        rect: ui.clip_rect(),
                        cursor_rect: caret_rect,
                        should_interrupt_composition: false,
                    })
                });
            }
        }
        // Position the jump from the rope index even when the caret is outside the current rows.
        if std::mem::take(&mut document.reveal) {
            let (caret_row, caret_column) = document.position(document.caret);
            let x = rect.left() + GUTTER + caret_column as f32 * cell;
            let y = rect.top() + caret_row as f32 * ROW_HEIGHT;
            ui.scroll_to_rect(
                Rect::from_min_size(pos2(x, y), vec2(cell, ROW_HEIGHT)),
                None,
            );
        }
        let gutter_x = rect.left() + viewport.min.x;
        painter.rect_filled(
            Rect::from_min_max(
                pos2(gutter_x, painter.clip_rect().top()),
                pos2(gutter_x + GUTTER - 7.0, painter.clip_rect().bottom()),
            ),
            0.0,
            ui.visuals().panel_fill,
        );
        for row in first..end {
            let y = rect.top() + row as f32 * ROW_HEIGHT;
            painter.text(
                pos2(gutter_x + GUTTER - 11.0, y + ROW_HEIGHT / 2.0),
                Align2::RIGHT_CENTER,
                (row + 1).to_string(),
                font.clone(),
                ui.visuals().weak_text_color(),
            );
        }
        overview::gutter(ui, gutter_x + 3.0, first..end, count, marks, |row| {
            rect.top() + row as f32 * ROW_HEIGHT
        });
        changed
    });
    if let Some(overview) = overview {
        overview.paint(ui, &output, document.rope.len_lines(), marks, false);
    }
    output.inner
}

fn input(ui: &Ui, document: &mut LargeDocument, event: Event, page: usize) -> bool {
    match event {
        Event::Text(text) | Event::Paste(text) | Event::Ime(ImeEvent::Commit(text)) => {
            document.replace(document.selection(), &text)
        }
        Event::Copy | Event::Cut => {
            let range = document.selection();
            if range.is_empty() {
                return false;
            }
            ui.ctx()
                .copy_text(document.rope.slice(range.clone()).to_string());
            matches!(event, Event::Cut) && document.replace(range, "")
        }
        Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } => key_press(document, key, modifiers, page),
        Event::Ime(ImeEvent::DeleteSurrounding {
            before_chars,
            after_chars,
        }) => {
            let start = document.caret.saturating_sub(before_chars);
            let end = (document.caret + after_chars).min(document.rope.len_chars());
            document.replace(start..end, "")
        }
        _ => false,
    }
}

fn key_press(document: &mut LargeDocument, key: Key, modifiers: Modifiers, page: usize) -> bool {
    let (row, column) = document.position(document.caret);
    let selection = document.selection();
    let end = document.rope.len_chars();
    let command = modifiers.command;
    if command {
        match key {
            Key::A => {
                document.anchor = 0;
                document.caret = end;
                return false;
            }
            Key::Z => return document.undo(modifiers.shift),
            Key::Y => return document.undo(true),
            _ => {}
        }
    }
    let line = document.line_range(row);
    let target = match key {
        Key::Home if command => 0,
        Key::End if command => end,
        Key::Home => line.start,
        Key::End => line.end,
        Key::ArrowLeft if !modifiers.shift && !selection.is_empty() => selection.start,
        Key::ArrowRight if !modifiers.shift && !selection.is_empty() => selection.end,
        Key::ArrowLeft if modifiers.ctrl || modifiers.alt => word_start(document, document.caret),
        Key::ArrowRight if modifiers.ctrl || modifiers.alt => word_end(document, document.caret),
        Key::ArrowLeft => previous(document, document.caret),
        Key::ArrowRight => next(document, document.caret),
        Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown => {
            let last = document.rope.len_lines() - 1;
            let destination = match key {
                Key::ArrowUp => row.saturating_sub(1),
                Key::ArrowDown => (row + 1).min(last),
                Key::PageUp => row.saturating_sub(page),
                _ => (row + page).min(last),
            };
            let range = document.line_range(destination);
            let column = document.preferred_column.unwrap_or(column);
            document.move_to(range.start + column.min(range.len()), modifiers.shift);
            document.preferred_column = Some(column);
            return false;
        }
        Key::Backspace if selection.is_empty() => {
            return document.replace(previous(document, document.caret)..document.caret, "");
        }
        Key::Delete if selection.is_empty() => {
            return document.replace(document.caret..next(document, document.caret), "");
        }
        Key::Backspace | Key::Delete => return document.replace(selection, ""),
        Key::Enter => return document.replace(selection, document.newline),
        Key::Tab if !command && !modifiers.shift => return document.replace(selection, "\t"),
        _ => return false,
    };
    document.move_to(target, modifiers.shift);
    false
}

fn word_start(document: &LargeDocument, mut index: usize) -> usize {
    let mut chars = document.rope.chars_at(index);
    while let Some(character) = chars.prev() {
        if !character.is_whitespace() {
            index -= 1;
            let is_word = character.is_alphanumeric() || character == '_';
            while is_word
                && chars
                    .prev()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            {
                index -= 1;
            }
            break;
        }
        index -= 1;
    }
    index
}

fn word_end(document: &LargeDocument, mut index: usize) -> usize {
    let mut chars = document.rope.chars_at(index).peekable();
    if let Some(character) = chars.next() {
        index += 1;
        let is_word = character.is_alphanumeric() || character == '_';
        while is_word
            && chars
                .next_if(|c| c.is_alphanumeric() || *c == '_')
                .is_some()
        {
            index += 1;
        }
        while chars.next_if(|c| c.is_whitespace()).is_some() {
            index += 1;
        }
    }
    index
}

fn select_word(document: &mut LargeDocument, caret: usize, row: usize) {
    let line = document.line_range(row);
    if line.is_empty() {
        document.move_to(caret, false);
        return;
    }
    let caret = caret.min(line.end - 1);
    let kind = |c: char| (c.is_alphanumeric() || c == '_', c.is_whitespace());
    let target = kind(document.rope.char(caret));
    let mut left = document.rope.chars_at(caret);
    let mut right = document.rope.chars_at(caret + 1);
    let mut first = caret;
    let mut last = caret + 1;
    if target.0 || target.1 {
        while first > line.start && left.prev().is_some_and(|c| kind(c) == target) {
            first -= 1;
        }
        while last < line.end && right.next().is_some_and(|c| kind(c) == target) {
            last += 1;
        }
    }
    document.anchor = first;
    document.caret = last;
}

fn previous(document: &LargeDocument, index: usize) -> usize {
    if index >= 2 && document.rope.char(index - 1) == '\n' && document.rope.char(index - 2) == '\r'
    {
        index - 2
    } else {
        index.saturating_sub(1)
    }
}

fn next(document: &LargeDocument, index: usize) -> usize {
    let end = document.rope.len_chars();
    if index + 1 < end && document.rope.char(index) == '\r' && document.rope.char(index + 1) == '\n'
    {
        index + 2
    } else {
        (index + 1).min(end)
    }
}
