use eframe::egui::{
    self, Color32, ColorImage, Context, Event, Id, Key, Mesh, Modifiers, Pos2, RawInput, Rect,
    TextureHandle, TextureId, TextureOptions, Ui, Vec2, epaint::Vertex,
};
use std::{
    collections::HashSet,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

const DRAIN: Duration = Duration::from_millis(950);
const HOLD: Duration = Duration::from_secs(3);
const FRAME: Duration = Duration::from_millis(16);

#[derive(Default)]
pub(super) struct EasterEgg {
    shortcut: Shortcut,
    scene: Option<Scene>,
    focus: Option<Id>,
}

enum Scene {
    Capturing(mpsc::Receiver<Arc<ColorImage>>, Instant),
    Playing {
        screen: TextureHandle,
        ox: TextureHandle,
        start: Instant,
    },
}

#[derive(Default)]
struct Shortcut {
    armed: bool,
    letters: u8,
    blocked: HashSet<Key>,
}

impl Shortcut {
    fn modifiers(&mut self, modifiers: Modifiers) {
        self.armed = modifiers.ctrl && modifiers.shift && modifiers.alt;
        if !self.armed {
            self.letters = 0;
        }
    }

    fn filter(&mut self, input: &mut RawInput, playing: bool) -> bool {
        let mut trigger = false;
        let mut blocked_text = false;
        input.events.retain(|event| match *event {
            Event::ModifiersChanged(modifiers) => {
                self.modifiers(modifiers);
                true
            }
            Event::WindowFocused(false) => {
                *self = Self::default();
                true
            }
            Event::Key {
                key,
                pressed,
                modifiers,
                repeat,
                ..
            } => {
                self.modifiers(modifiers);
                if !pressed {
                    self.blocked.remove(&key);
                    return true;
                }
                blocked_text = playing || trigger || self.armed || self.blocked.contains(&key);
                if blocked_text {
                    let first_press = self.blocked.insert(key);
                    if self.armed && !playing && !trigger && first_press && !repeat {
                        self.letters = match key {
                            Key::A => self.letters | 1,
                            Key::M => self.letters | 2,
                            Key::P => self.letters | 4,
                            _ => 0,
                        };
                        if self.letters == 7 {
                            trigger = true;
                            self.letters = 0;
                        }
                    }
                }
                !blocked_text
            }
            Event::Text(_)
            | Event::Ime(_)
            | Event::Copy
            | Event::Cut
            | Event::Paste(_)
            | Event::PasteImage(_) => !self.armed && !blocked_text,
            _ => true,
        });
        if playing || trigger {
            input.events.retain_mut(|event| match event {
                Event::PointerButton {
                    pressed: false,
                    pos,
                    ..
                } => {
                    // Release a held button outside the workbench so it cannot complete a click.
                    *pos = Pos2::new(-1000.0, -1000.0);
                    true
                }
                Event::Key { pressed: false, .. }
                | Event::PointerGone
                | Event::ModifiersChanged(_)
                | Event::WindowFocused(_) => true,
                _ => false,
            });
            input.hovered_files.clear();
            input.dropped_files.clear();
        }
        trigger && input.focused
    }
}

impl EasterEgg {
    pub(super) fn input(&mut self, ctx: &Context, input: &mut RawInput) {
        if self.shortcut.filter(input, self.scene.is_some()) {
            self.focus = ctx.memory(|memory| memory.focused());
            ctx.stop_dragging();
            input.events.push(Event::PointerGone);
            let (tx, rx) = mpsc::channel();
            let wake = ctx.clone();
            ctx.request_screenshot(move |image| {
                if tx.send(image).is_ok() {
                    wake.request_repaint();
                }
            });
            let timeout = Duration::from_secs(1);
            self.scene = Some(Scene::Capturing(rx, Instant::now() + timeout));
            ctx.request_repaint_after(timeout);
        }
    }

    pub(super) fn paint(&mut self, ui: &Ui) -> bool {
        let ctx = ui.ctx();
        if let Some(Scene::Capturing(rx, until)) = &self.scene {
            match rx.try_recv() {
                Ok(image) => {
                    if image.resolution().contains(&0) {
                        return self.finish(ctx);
                    }
                    let image = fit_texture(image, ctx.input(|input| input.max_texture_side));
                    self.scene = Some(Scene::Playing {
                        screen: ctx.load_texture("AMP frozen UI", image, TextureOptions::LINEAR),
                        ox: ctx.load_texture("AMP ox", ox(), TextureOptions::NEAREST),
                        start: Instant::now(),
                    });
                }
                Err(mpsc::TryRecvError::Empty) if Instant::now() < *until => return false,
                Err(_) => return self.finish(ctx),
            }
        }
        let Some(Scene::Playing { screen, ox, start }) = &self.scene else {
            return false;
        };
        let Some((progress, repaint)) = frame_at(start.elapsed()) else {
            return self.finish(ctx);
        };
        let rect = ctx.viewport_rect();
        let painter = ui.painter();
        ctx.set_cursor_icon(egui::CursorIcon::None);
        painter.rect_filled(rect, 0, Color32::BLACK);
        let amount = ease(progress);
        if amount < 1.0 {
            painter.add(spiral(rect, screen.id(), amount));
        }
        if amount > 0.90 {
            let scale = (rect.width().min(rect.height()) / 100.0)
                .floor()
                .clamp(1.0, 11.0);
            painter.image(
                ox.id(),
                Rect::from_center_size(rect.center(), ox.resolution_vec2() * scale),
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE.gamma_multiply(ease((amount - 0.90) * 10.0)),
            );
        }
        ctx.request_repaint_after(repaint);
        true
    }

    fn finish(&mut self, ctx: &Context) -> bool {
        self.scene = None;
        if let Some(id) = self.focus.take() {
            ctx.memory_mut(|memory| memory.request_focus(id));
        }
        false
    }
}

fn fit_texture(image: Arc<ColorImage>, limit: usize) -> Arc<ColorImage> {
    let [width, height] = image.resolution();
    let step = width.max(height).div_ceil(limit.max(1));
    if step <= 1 {
        return image;
    }
    let pixels = (0..height)
        .step_by(step)
        .flat_map(|y| {
            let image = &image;
            (0..width).step_by(step).map(move |x| image[(x, y)])
        })
        .collect();
    Arc::new(ColorImage::new(
        [width.div_ceil(step), height.div_ceil(step)],
        pixels,
    ))
}

fn frame_at(elapsed: Duration) -> Option<(f32, Duration)> {
    let leave = DRAIN + HOLD;
    if elapsed < DRAIN {
        Some((elapsed.div_duration_f32(DRAIN), FRAME.min(DRAIN - elapsed)))
    } else if elapsed < leave {
        Some((1.0, leave - elapsed))
    } else if elapsed < leave + DRAIN {
        Some(((leave + DRAIN - elapsed).div_duration_f32(DRAIN), FRAME))
    } else {
        None
    }
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn spiral(rect: Rect, texture: TextureId, amount: f32) -> Mesh {
    // A single textured grid lets the center twist faster than the edges.
    const CELLS: u32 = 48;
    let center = rect.center();
    let radius = (rect.size().length() * 0.5).max(1.0);
    let scale = (1.0 - amount).powf(1.55);
    let tint = Color32::WHITE.gamma_multiply(1.0 - ease((amount - 0.72) / 0.28));
    let mut mesh = Mesh::with_texture(texture);
    mesh.vertices.reserve(((CELLS + 1) * (CELLS + 1)) as usize);
    mesh.indices.reserve((CELLS * CELLS * 6) as usize);
    for y in 0..=CELLS {
        for x in 0..=CELLS {
            let uv = Pos2::new(x as f32 / CELLS as f32, y as f32 / CELLS as f32);
            let offset = rect.min + uv.to_vec2() * rect.size() - center;
            let inner = 1.0 - (offset.length() / radius).min(1.0);
            let angle = amount * (2.1 + 6.5 * inner * inner);
            let (sin, cos) = angle.sin_cos();
            let point = Vec2::new(
                offset.x * cos - offset.y * sin,
                offset.x * sin + offset.y * cos,
            );
            mesh.vertices.push(Vertex {
                pos: center + point * scale * (1.0 - 0.35 * amount * inner),
                uv,
                color: tint,
            });
            if x < CELLS && y < CELLS {
                let a = y * (CELLS + 1) + x;
                let b = a + CELLS + 1;
                mesh.add_triangle(a, a + 1, b);
                mesh.add_triangle(a + 1, b + 1, b);
            }
        }
    }
    mesh
}

fn ox() -> ColorImage {
    const PIXELS: &[&[u8; 26]] = &[
        b".............oo.........oo",
        b".............ot.........to",
        b".............oto.......oto",
        b".............otttooooottto",
        b".............otttowwwottto",
        b"......oooooooooowwwwwwwo..",
        b"....ooowwwwwwwwowowwwowo..",
        b"...oowwwwwwwwwwowwwwwwwo..",
        b"..ooowwwwwwwwwwottttttto..",
        b"..oowwwwwwwwwwwototttoto..",
        b"oooowwwwwwwwwwwwottttto...",
        b"ottowwwwwwwwwwwwwooooo....",
        b"otoowoowwooowwoowwo.......",
        b".o.owo.owo.owo.owo........",
        b"...ooo.ooo.ooo.ooo........",
    ];
    let pixels = PIXELS
        .iter()
        .flat_map(|row| row.iter())
        .map(|pixel| match pixel {
            b'o' => Color32::from_rgb(7, 74, 72),
            b't' => Color32::from_rgb(0, 222, 187),
            b'w' => Color32::from_rgb(247, 255, 251),
            _ => Color32::TRANSPARENT,
        })
        .collect();
    ColorImage::new([PIXELS[0].len(), PIXELS.len()], pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HELD: Modifiers = Modifiers {
        ctrl: true,
        shift: true,
        alt: true,
        command: true,
        mac_cmd: false,
    };

    fn key(key: Key, pressed: bool, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers,
        }
    }

    fn input(events: Vec<Event>) -> RawInput {
        RawInput {
            events,
            focused: true,
            ..Default::default()
        }
    }

    #[test]
    fn modifier_hold_consumes_shortcuts_and_amp_even_when_tapped() {
        let mut chord = Shortcut::default();
        let mut first = input(vec![
            Event::ModifiersChanged(HELD),
            Event::Paste("clipboard".into()),
            key(Key::A, true, HELD),
            Event::Text("A".into()),
            key(Key::A, false, HELD),
        ]);
        assert!(!chord.filter(&mut first, false));
        assert_eq!(
            first.events,
            [Event::ModifiersChanged(HELD), key(Key::A, false, HELD)]
        );
        let mut second = input(vec![key(Key::M, true, HELD), key(Key::P, true, HELD)]);
        assert!(chord.filter(&mut second, false));
        assert!(second.events.is_empty());
    }

    #[test]
    fn releasing_modifiers_resets_progress_and_held_keys_do_not_repeat_into_the_editor() {
        let mut chord = Shortcut::default();
        assert!(!chord.filter(&mut input(vec![key(Key::A, true, HELD)]), false));
        assert!(!chord.filter(
            &mut input(vec![
                key(Key::A, false, HELD),
                Event::ModifiersChanged(Modifiers::NONE),
                Event::ModifiersChanged(HELD),
                key(Key::M, true, HELD),
                key(Key::P, true, HELD),
            ]),
            false
        ));
        let mut locked = input(vec![
            key(Key::F, true, Modifiers::NONE),
            Event::Text("f".into()),
            Event::Paste("paste".into()),
        ]);
        assert!(!chord.filter(&mut locked, true));
        assert!(locked.events.is_empty());
        let mut repeat = input(vec![
            key(Key::F, true, Modifiers::NONE),
            Event::Text("f".into()),
        ]);
        assert!(!chord.filter(&mut repeat, false));
        assert!(repeat.events.is_empty());
        let mut fresh = input(vec![
            key(Key::F, false, Modifiers::NONE),
            key(Key::F, true, Modifiers::NONE),
            Event::Text("f".into()),
        ]);
        let expected = fresh.events.clone();
        assert!(!chord.filter(&mut fresh, false));
        assert_eq!(fresh.events, expected);
    }

    #[test]
    fn animation_holds_for_three_seconds_and_reverses_the_drain() {
        assert_eq!(frame_at(DRAIN), Some((1.0, Duration::from_secs(3))));
        assert_eq!(
            frame_at(DRAIN / 2).unwrap().0,
            frame_at(DRAIN + HOLD + DRAIN / 2).unwrap().0,
        );
        assert!(frame_at(DRAIN * 2 + HOLD).is_none());
    }
}
