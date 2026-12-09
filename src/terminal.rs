use alacritty_terminal::{
    event::{Event, EventListener, WindowSize},
    event_loop::{EventLoop, EventLoopSender, Msg},
    grid::{Dimensions, Scroll},
    index::{Column, Point, Side},
    selection::{Selection, SelectionType},
    sync::FairMutex,
    term::{self, Term, TermMode, cell::Flags, viewport_to_point},
    tty,
    vte::ansi::{Color, CursorShape, NamedColor},
};
use anyhow::{Context, Result};
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};
use std::{
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub const MAX_TERMINALS: usize = 8;

#[derive(Clone)]
struct Events {
    ctx: egui::Context,
    hidden: Arc<AtomicBool>,
    exit: Arc<Mutex<Option<ExitStatus>>>,
    wire: Arc<OnceLock<EventLoopSender>>,
    size: Arc<Mutex<WindowSize>>,
}

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        let reply = match event {
            Event::ChildExit(status) => {
                *self.exit.lock().unwrap() = Some(status);
                self.ctx.request_repaint();
                return;
            }
            Event::Wakeup => {
                if !self.hidden.load(Ordering::Relaxed) {
                    self.ctx.request_repaint_after(Duration::from_millis(16));
                }
                return;
            }
            Event::PtyWrite(text) => text,
            Event::TextAreaSizeRequest(format) => format(*self.size.lock().unwrap()),
            Event::ColorRequest(index, format) => {
                let color = indexed_color(index, true);
                format(alacritty_terminal::vte::ansi::Rgb {
                    r: color.r(),
                    g: color.g(),
                    b: color.b(),
                })
            }
            _ => return,
        };
        if let Some(wire) = self.wire.get() {
            let _ = wire.send(Msg::Input(reply.into_bytes().into()));
        }
    }
}

struct Size(WindowSize);

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        usize::from(self.0.num_lines)
    }
    fn columns(&self) -> usize {
        usize::from(self.0.num_cols)
    }
}

pub struct Terminal {
    pub id: usize,
    pub label: String,
    pub root: PathBuf,
    pub auth: Option<u64>,
    term: Arc<FairMutex<Term<Events>>>,
    events: Events,
    #[cfg(unix)]
    pid: u32,
}

impl Terminal {
    pub fn shell(id: usize, ctx: &egui::Context, root: &Path, shell: &Path) -> Result<Self> {
        Self::spawn(
            id,
            ctx,
            root,
            tty::Options {
                shell: Some(tty::Shell::new(
                    shell.to_string_lossy().into_owned(),
                    Vec::new(),
                )),
                ..Default::default()
            },
            "Shell".into(),
            None,
        )
    }

    pub fn spawn(
        id: usize,
        ctx: &egui::Context,
        root: &Path,
        mut options: tty::Options,
        label: String,
        auth: Option<u64>,
    ) -> Result<Self> {
        options.working_directory = Some(root.to_owned());
        options.drain_on_exit = true;
        options.env.extend([
            ("TERM".to_owned(), "xterm-256color".to_owned()),
            ("COLORTERM".to_owned(), "truecolor".to_owned()),
        ]);
        let initial = WindowSize {
            num_cols: 80,
            num_lines: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let pty = tty::new(&options, initial, id as u64).context("Could not start the PTY")?;
        #[cfg(unix)]
        let pid = pty.child().id();
        let events = Events {
            ctx: ctx.clone(),
            hidden: Arc::new(AtomicBool::new(false)),
            exit: Arc::default(),
            wire: Arc::default(),
            size: Arc::new(Mutex::new(initial)),
        };
        let term = Arc::new(FairMutex::new(Term::new(
            term::Config {
                scrolling_history: 1500,
                ..Default::default()
            },
            &Size(initial),
            events.clone(),
        )));
        let event_loop = EventLoop::new(term.clone(), events.clone(), pty, true, false)?;
        let _ = events.wire.set(event_loop.channel());
        event_loop.spawn();
        Ok(Self {
            id,
            label,
            root: root.into(),
            auth,
            term,
            events,
            #[cfg(unix)]
            pid,
        })
    }

    pub fn exit(&self) -> Option<ExitStatus> {
        *self.events.exit.lock().unwrap()
    }

    pub fn set_visible(&self, visible: bool) {
        self.events.hidden.store(!visible, Ordering::Relaxed);
    }

    pub fn pid(&self) -> Option<u32> {
        #[cfg(unix)]
        if self.exit().is_none() {
            return Some(self.pid);
        }
        None
    }

    pub fn clear(&self) {
        self.term.lock().reset_damage();
        {
            use alacritty_terminal::vte::ansi::{ClearMode, Handler};
            let mut term = self.term.lock();
            term.clear_screen(ClearMode::All);
            term.clear_screen(ClearMode::Saved);
        }
        self.events.ctx.request_repaint();
    }

    fn send(&self, input: impl Into<Vec<u8>>) {
        let input = input.into();
        if !input.is_empty()
            && let Some(wire) = self.events.wire.get()
        {
            let _ = wire.send(Msg::Input(input.into()));
        }
    }

    pub fn show(&self, ui: &mut egui::Ui, focus: bool, accept_input: bool) {
        let font = FontId::monospace(13.0);
        let width = ui
            .fonts_mut(|fonts| fonts.glyph_width(&font, 'M'))
            .ceil()
            .max(6.0);
        let height = 18.0;
        let (rect, _) =
            ui.allocate_exact_size(ui.available_size().max(vec2(32.0, 36.0)), Sense::hover());
        let response = ui
            .interact(
                rect,
                ui.scope_id().with(("pty", self.id)),
                Sense::click_and_drag(),
            )
            .on_hover_and_drag_cursor(egui::CursorIcon::Text);
        ui.ctx()
            .data_mut(|data| data.insert_temp(egui::Id::unique("focused-pty"), response.id));
        if accept_input && (focus || response.clicked() || response.drag_started()) {
            response.request_focus();
        }
        let focused = accept_input && response.has_focus();
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    response.id,
                    egui::EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: true,
                    },
                )
            });
            if response.gained_focus() {
                ui.ctx().request_repaint();
            }
        }
        let content = rect.shrink(5.0);
        let fit = WindowSize {
            num_cols: ((content.width() / width) as u16).clamp(2, 320),
            num_lines: ((content.height() / height) as u16).clamp(2, 100),
            cell_width: width as u16,
            cell_height: height as u16,
        };
        let mut term = self.term.lock();
        {
            let mut size = self.events.size.lock().unwrap();
            if (fit.num_cols, fit.num_lines, fit.cell_width)
                != (size.num_cols, size.num_lines, size.cell_width)
            {
                term.resize(Size(fit));
                *size = fit;
                if let Some(wire) = self.events.wire.get() {
                    let _ = wire.send(Msg::Resize(fit));
                }
            }
        }
        let mode = *term.mode();
        let cell = |pos: Pos2, display_offset| {
            let relative = pos - content.min;
            let col = ((relative.x / width) as usize).min(usize::from(fit.num_cols - 1));
            let row = ((relative.y / height) as usize).min(usize::from(fit.num_lines - 1));
            let side = if relative.x.rem_euclid(width) > width / 2.0 {
                Side::Right
            } else {
                Side::Left
            };
            (
                viewport_to_point(display_offset, Point::new(row, Column(col))),
                side,
            )
        };
        let mut input = Vec::new();
        if response.hovered() {
            let delta = ui.input(|i| i.smooth_scroll_delta.y);
            let delta = (delta / height).round() as i32;
            if delta != 0 {
                if mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL) {
                    let key = if delta > 0 { b'A' } else { b'B' };
                    for _ in 0..delta.unsigned_abs().min(64) {
                        input.extend([27, b'O', key]);
                    }
                } else {
                    term.scroll_display(Scroll::Delta(delta));
                }
            }
        }
        if let Some(pos) = response.interact_pointer_pos() {
            let (point, side) = cell(pos, term.grid().display_offset());
            if response.double_clicked() {
                term.selection = Some(Selection::new(SelectionType::Semantic, point, side));
            } else if response.clicked() || response.drag_started() {
                term.selection = if response.drag_started() {
                    let start = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
                    let (start, side) = cell(start, term.grid().display_offset());
                    Some(Selection::new(SelectionType::Simple, start, side))
                } else {
                    None
                };
            }
            if response.dragged()
                && let Some(selection) = &mut term.selection
            {
                selection.update(point, side);
            }
        }
        if focused {
            for event in ui.input(|i| i.events.clone()) {
                match event {
                    egui::Event::Text(text) => input.extend(text.bytes()),
                    egui::Event::Ime(egui::ImeEvent::Commit(text)) => input.extend(text.bytes()),
                    egui::Event::Paste(text) => {
                        let bracketed = mode.contains(TermMode::BRACKETED_PASTE);
                        let text = text.replace(['\u{1b}', '\r'], "");
                        let text = if bracketed {
                            text
                        } else {
                            text.replace('\n', "\r")
                        };
                        if bracketed {
                            input.extend(b"\x1b[200~");
                        }
                        let end = text.floor_char_boundary(text.len().min(128 * 1024));
                        input.extend_from_slice(&text.as_bytes()[..end]);
                        if bracketed {
                            input.extend(b"\x1b[201~");
                        }
                    }
                    egui::Event::Cut => input.push(24),
                    egui::Event::Copy => {
                        if let Some(selection) = term.selection_to_string() {
                            ui.ctx().copy_text(selection);
                        } else {
                            input.push(3);
                        }
                    }
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => {
                        if key == Key::C && modifiers.ctrl && modifiers.shift {
                            if let Some(selection) = term.selection_to_string() {
                                ui.ctx().copy_text(selection);
                            }
                        } else if key == Key::V && modifiers.ctrl && modifiers.shift {
                            ui.ctx()
                                .send_viewport_cmd(egui::ViewportCommand::RequestPaste);
                        } else if key == Key::PageUp && modifiers.shift {
                            term.scroll_display(Scroll::PageUp);
                        } else if key == Key::PageDown && modifiers.shift {
                            term.scroll_display(Scroll::PageDown);
                        } else if let Some(keys) = encode(key, modifiers, mode) {
                            input.extend(keys);
                        }
                    }
                    _ => {}
                }
            }
        }
        if !input.is_empty() {
            term.scroll_display(Scroll::Bottom);
            term.selection = None;
            self.send(input);
        }
        let dark = ui.visuals().dark_mode;
        let background = indexed_color(NamedColor::Background as usize, dark);
        let painter = ui.painter().with_clip_rect(rect);
        painter.rect_filled(rect, 3.0, background);
        let cells = term.renderable_content();
        let cursor_color = indexed_color(NamedColor::Cursor as usize, dark);
        let filled_cursor =
            focused && cells.display_offset == 0 && cells.cursor.shape == CursorShape::Block;
        let location = |point: Point| {
            let row = point.line.0 + cells.display_offset as i32;
            pos2(
                content.min.x + point.column.0 as f32 * width,
                content.min.y + row as f32 * height,
            )
        };
        for cell in cells.display_iter {
            let pos = location(cell.point);
            let cell_width = if cell.flags.contains(Flags::WIDE_CHAR) {
                width * 2.0
            } else {
                width
            };
            if cell
                .flags
                .intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER)
            {
                continue;
            }
            let resolve = |color| match color {
                Color::Spec(rgb) => Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                Color::Named(name) => cells.colors[name as usize].map_or_else(
                    || indexed_color(name as usize, dark),
                    |rgb| Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                ),
                Color::Indexed(i) => cells.colors[i as usize].map_or_else(
                    || indexed_color(i as usize, dark),
                    |rgb| Color32::from_rgb(rgb.r, rgb.g, rgb.b),
                ),
            };
            let (mut fg, mut bg) = (resolve(cell.fg), resolve(cell.bg));
            if cell.flags.contains(Flags::INVERSE) {
                std::mem::swap(&mut fg, &mut bg);
            }
            if cells
                .selection
                .is_some_and(|range| range.contains(cell.point))
            {
                bg = ui.visuals().selection.bg_fill;
                fg = ui.visuals().text_color();
            }
            if filled_cursor && cell.point == cells.cursor.point {
                bg = cursor_color;
                fg = background;
            }
            let area = Rect::from_min_size(pos, vec2(cell_width, height));
            if bg != background {
                painter.rect_filled(area, 0.0, bg);
            }
            if cell.c != ' ' && !cell.flags.contains(Flags::HIDDEN) {
                let mut glyph = cell.c.to_string();
                if let Some(extra) = cell.zerowidth() {
                    glyph.extend(extra);
                }
                painter.text(
                    pos + vec2(0.0, height / 2.0),
                    Align2::LEFT_CENTER,
                    glyph,
                    font.clone(),
                    fg,
                );
            }
            if cell.flags.contains(Flags::UNDERLINE) {
                painter.line_segment(
                    [area.left_bottom(), area.right_bottom()],
                    Stroke::new(1.0, fg),
                );
            }
        }
        if cells.cursor.shape != CursorShape::Hidden && cells.display_offset == 0 && !filled_cursor
        {
            let pos = location(cells.cursor.point);
            let cursor = Rect::from_min_size(pos, Vec2::new(width, height));
            match cells.cursor.shape {
                CursorShape::Beam => painter.line_segment(
                    [cursor.left_top(), cursor.left_bottom()],
                    Stroke::new(1.5, cursor_color),
                ),
                CursorShape::Underline => painter.line_segment(
                    [cursor.left_bottom(), cursor.right_bottom()],
                    Stroke::new(1.5, cursor_color),
                ),
                _ => painter.rect_stroke(
                    cursor,
                    0.0,
                    Stroke::new(1.0, cursor_color),
                    StrokeKind::Inside,
                ),
            };
        }
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.exit().is_none() {
            // Alacritty starts the shell in a fresh session. Signal the shell group
            // before closing the PTY, which also hangs up the foreground job.
            unsafe {
                libc::kill(-(self.pid as i32), libc::SIGHUP);
            }
        }
        if let Some(wire) = self.events.wire.get() {
            let _ = wire.send(Msg::Shutdown);
        }
    }
}

fn encode(key: Key, mods: egui::Modifiers, mode: TermMode) -> Option<Vec<u8>> {
    let keypad = mode.contains(TermMode::APP_CURSOR);
    let simple = match key {
        Key::Enter => "\r",
        Key::Tab if mods.shift => "\x1b[Z",
        Key::Tab => "\t",
        Key::Backspace => "\x7f",
        Key::Escape => "\x1b",
        Key::Delete => "\x1b[3~",
        Key::Insert => "\x1b[2~",
        Key::Home => "\x1b[H",
        Key::End => "\x1b[F",
        Key::PageUp => "\x1b[5~",
        Key::PageDown => "\x1b[6~",
        Key::ArrowUp if keypad => "\x1bOA",
        Key::ArrowDown if keypad => "\x1bOB",
        Key::ArrowRight if keypad => "\x1bOC",
        Key::ArrowLeft if keypad => "\x1bOD",
        Key::ArrowUp => "\x1b[A",
        Key::ArrowDown => "\x1b[B",
        Key::ArrowRight => "\x1b[C",
        Key::ArrowLeft => "\x1b[D",
        Key::F1 => "\x1bOP",
        Key::F2 => "\x1bOQ",
        Key::F3 => "\x1bOR",
        Key::F4 => "\x1bOS",
        Key::F5 => "\x1b[15~",
        Key::F6 => "\x1b[17~",
        Key::F7 => "\x1b[18~",
        Key::F8 => "\x1b[19~",
        Key::F9 => "\x1b[20~",
        Key::F10 => "\x1b[21~",
        Key::F11 => "\x1b[23~",
        Key::F12 => "\x1b[24~",
        _ if mods.ctrl && !mods.shift && !mods.alt => {
            if key == Key::Space {
                return Some(vec![0]);
            }
            let name = key.name().as_bytes();
            if name.len() == 1 && name[0].is_ascii_uppercase() {
                return Some(vec![name[0] & 31]);
            }
            return None;
        }
        _ if mods.alt && !mods.ctrl => {
            let name = key.name().as_bytes();
            if name.len() == 1 {
                return Some(vec![
                    27,
                    if mods.shift {
                        name[0]
                    } else {
                        name[0].to_ascii_lowercase()
                    },
                ]);
            }
            return None;
        }
        _ => return None,
    };
    Some(simple.as_bytes().to_vec())
}

fn indexed_color(index: usize, dark: bool) -> Color32 {
    const ANSI: [[u8; 3]; 16] = [
        [30, 36, 46],
        [231, 107, 117],
        [149, 199, 143],
        [234, 195, 126],
        [128, 161, 234],
        [198, 148, 234],
        [111, 198, 214],
        [208, 216, 227],
        [111, 124, 147],
        [249, 141, 149],
        [180, 226, 170],
        [253, 216, 154],
        [164, 185, 248],
        [220, 178, 248],
        [145, 221, 233],
        [241, 244, 249],
    ];
    let rgb = match index {
        0..=15 => ANSI[index],
        16..=231 => {
            let n = index - 16;
            let value = |i| if i == 0 { 0 } else { (55 + 40 * i) as u8 };
            [value(n / 36), value(n / 6 % 6), value(n % 6)]
        }
        232..=255 => [((index - 232) * 10 + 8) as u8; 3],
        257 => {
            if dark {
                [15, 19, 26]
            } else {
                [245, 247, 251]
            }
        }
        258 => [102, 199, 186],
        _ => {
            if dark {
                [214, 221, 232]
            } else {
                [34, 43, 57]
            }
        }
    };
    Color32::from_rgb(rgb[0], rgb[1], rgb[2])
}
