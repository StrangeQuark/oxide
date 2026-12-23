use super::{accent, button};
use crate::editor::Syntax;
use eframe::egui::{self, Frame, Margin, RichText, ScrollArea, Ui, text::LayoutJob};
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use std::sync::Arc;

#[derive(Default)]
struct Inline {
    text: String,
    bold: bool,
    italic: bool,
    code: bool,
    url: Option<String>,
}

enum Block {
    Flow { words: Vec<Inline>, heading: bool },
    Code { language: String, content: String },
    Rule,
    Gap,
}

#[derive(Default)]
struct Parse;

impl egui::cache::ComputerMut<&str, Arc<Vec<Block>>> for Parse {
    fn compute(&mut self, markdown: &str) -> Arc<Vec<Block>> {
        Arc::new(parse(markdown))
    }
}

type Cache = egui::cache::FrameCache<Arc<Vec<Block>>, Parse>;

#[derive(Default)]
struct Highlight;

impl egui::cache::ComputerMut<(&str, &str, egui::Color32, bool), Arc<LayoutJob>> for Highlight {
    fn compute(
        &mut self,
        (language, content, color, dark): (&str, &str, egui::Color32, bool),
    ) -> Arc<LayoutJob> {
        let mut syntax = Syntax::new(language);
        Arc::new(Syntax::layout_with_colors(
            syntax.as_mut(),
            content,
            f32::INFINITY,
            color,
            dark,
        ))
    }
}

type CodeCache = egui::cache::FrameCache<Arc<LayoutJob>, Highlight>;

pub fn render(ui: &mut Ui, markdown: &str, link: &mut Option<String>) {
    let blocks = ui
        .ctx()
        .memory_mut(|memory| memory.caches.cache::<Cache>().get(markdown).clone());
    for (index, block) in blocks.iter().enumerate() {
        match block {
            Block::Flow { words, heading } => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    for word in words {
                        let mut text = RichText::new(&word.text);
                        if word.bold || *heading {
                            text = text.strong();
                        }
                        if word.italic {
                            text = text.italics();
                        }
                        if word.code {
                            text = text
                                .monospace()
                                .color(accent(ui))
                                .background_color(ui.visuals().faint_bg_color);
                        }
                        if *heading {
                            text = text.size(16.0);
                        }
                        if let Some(url) = &word.url {
                            if ui.link(text).on_hover_text(url).clicked() {
                                *link = Some(url.clone());
                            }
                        } else {
                            ui.label(text);
                        }
                    }
                });
            }
            Block::Code { language, content } => {
                Frame::NONE
                    .fill(ui.visuals().extreme_bg_color)
                    .corner_radius(4)
                    .inner_margin(Margin::symmetric(8, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.weak(if language.is_empty() {
                                "Code"
                            } else {
                                language.as_str()
                            });
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if button(ui, "Copy", "Copy code block").clicked() {
                                        ui.ctx().copy_text(content.clone());
                                    }
                                },
                            );
                        });
                        let colors = ui.visuals();
                        let key = (
                            language.as_str(),
                            content.as_str(),
                            colors.text_color(),
                            colors.dark_mode,
                        );
                        let job = ui.ctx().memory_mut(|memory| {
                            memory.caches.cache::<CodeCache>().get(key).clone()
                        });
                        ScrollArea::horizontal()
                            .id_salt(("markdown-code", index))
                            .show(ui, |ui| {
                                ui.add(egui::Label::new((*job).clone()).extend());
                            });
                    });
            }
            Block::Rule => {
                ui.separator();
            }
            Block::Gap => {
                ui.add_space(3.0);
            }
        }
    }
}

fn parse(markdown: &str) -> Vec<Block> {
    let parser = Parser::new_ext(
        markdown,
        Options::ENABLE_TASKLISTS | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TABLES,
    );
    let mut blocks = Vec::new();
    let mut words = Vec::new();
    let mut code: Option<(String, String)> = None;
    let (mut bold, mut italic, mut heading) = (false, false, false);
    let mut url = None;
    let mut lists = Vec::new();
    let flush = |blocks: &mut Vec<Block>, words: &mut Vec<Inline>, heading| {
        if !words.is_empty() {
            blocks.push(Block::Flow {
                words: std::mem::take(words),
                heading,
            });
        }
    };
    for event in parser {
        match event {
            Event::Start(Tag::Heading { .. }) => {
                flush(&mut blocks, &mut words, heading);
                heading = true;
            }
            Event::End(TagEnd::Heading(_)) => {
                flush(&mut blocks, &mut words, heading);
                heading = false;
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                flush(&mut blocks, &mut words, heading);
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or_default()
                        .to_owned(),
                    _ => String::new(),
                };
                code = Some((language, String::new()));
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some((language, content)) = code.take() {
                    blocks.push(Block::Code { language, content });
                }
            }
            Event::Start(Tag::Strong) => bold = true,
            Event::End(TagEnd::Strong) => bold = false,
            Event::Start(Tag::Emphasis | Tag::Strikethrough) => italic = true,
            Event::End(TagEnd::Emphasis | TagEnd::Strikethrough) => italic = false,
            Event::Start(Tag::Link { dest_url, .. }) => url = Some(dest_url.into_string()),
            Event::End(TagEnd::Link) => url = None,
            Event::Start(Tag::Image { .. }) => {
                words.push(Inline {
                    text: "[Image] ".into(),
                    italic: true,
                    ..Default::default()
                });
            }
            Event::Start(Tag::List(start)) => lists.push(start),
            Event::End(TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                let indent = "  ".repeat(lists.len().saturating_sub(1));
                let text = if let Some(Some(number)) = lists.last_mut() {
                    let text = format!("{indent}{number}. ");
                    *number = number.saturating_add(1);
                    text
                } else {
                    format!("{indent}• ")
                };
                words.push(Inline {
                    text,
                    ..Default::default()
                });
            }
            Event::Start(Tag::BlockQuote(_)) => {
                words.push(Inline {
                    text: "❯ ".into(),
                    ..Default::default()
                });
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::TableHead | TagEnd::TableRow)
            | Event::HardBreak => {
                flush(&mut blocks, &mut words, heading);
                if lists.is_empty() {
                    blocks.push(Block::Gap);
                }
            }
            Event::End(TagEnd::TableCell) => words.push(Inline {
                text: "  ·  ".into(),
                ..Default::default()
            }),
            Event::Text(text) | Event::Html(text) | Event::InlineHtml(text) => {
                if let Some((_, code)) = &mut code {
                    code.push_str(&text);
                } else if !text.is_empty() {
                    words.push(Inline {
                        text: text.into_string(),
                        bold,
                        italic,
                        code: false,
                        url: url.clone(),
                    });
                }
            }
            Event::TaskListMarker(checked) => {
                words.push(Inline {
                    text: if checked {
                        "[x] ".into()
                    } else {
                        "[ ] ".into()
                    },
                    ..Default::default()
                });
            }
            Event::SoftBreak => words.push(Inline {
                text: " ".into(),
                ..Default::default()
            }),
            Event::Code(text) => words.push(Inline {
                text: text.into_string(),
                bold,
                italic,
                code: true,
                url: url.clone(),
            }),
            Event::Rule => {
                flush(&mut blocks, &mut words, heading);
                blocks.push(Block::Rule);
            }
            _ => {}
        }
    }
    if let Some((language, content)) = code {
        blocks.push(Block::Code { language, content });
    }
    flush(&mut blocks, &mut words, heading);
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, RawInput, Rect, Vec2};

    #[test]
    fn long_markdown_preserves_both_ends_and_fenced_diagrams() {
        let diagram = "IDE\n └─ Agent Manager\n     ├─ Codex\n     └─ ACP\n";
        let paragraph = "Additional architecture notes for the repository.\n\n";
        let markdown = format!(
            "Review start\n\n```text\n{diagram}```\n\n{}Review end",
            paragraph.repeat(160)
        );
        let blocks = parse(&markdown);
        assert!(matches!(&blocks[0], Block::Flow { words, .. } if words[0].text == "Review start"));
        assert_eq!(
            blocks
                .iter()
                .filter(|block| matches!(block, Block::Code { content, .. } if content == diagram))
                .count(),
            1
        );
        assert!(
            matches!(&blocks[blocks.len() - 2], Block::Flow { words, .. } if words[0].text == "Review end")
        );
    }

    #[test]
    fn the_transcript_scrolls_past_the_full_code_block() {
        let ctx = egui::Context::default();
        let wide_line = "Branch ────────────── ".repeat(8);
        let diagram = format!(
            "```text\n{wide_line}\n{}```\n\nAfter the diagram",
            "└─ Provider\n".repeat(24)
        );
        let viewport = Vec2::new(440.0, 220.0);
        let mut content_size = Vec2::ZERO;
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, viewport)),
                ..Default::default()
            },
            |ui| {
                content_size = ScrollArea::vertical()
                    .show(ui, |ui| render(ui, &diagram, &mut None))
                    .content_size;
            },
        );
        output.textures_delta.clear();
        assert!(content_size.y >= 25.0 * 19.0, "{content_size:?}");
        assert!(content_size.x <= viewport.x, "{content_size:?}");
    }
}
