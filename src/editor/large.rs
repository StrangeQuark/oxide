use super::{Syntax, Tone};
use eframe::egui;
use ropey::{Rope, RopeSlice};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
};
use tokio::{runtime::Handle, sync::watch};
use tree_sitter::{InputEdit, Point, QueryCursor, StreamingIterator, Tree};

pub(crate) use crate::workspace::EDIT_LIMIT as FILE_LIMIT;
const FULL_SYNTAX_LIMIT: usize = 768 * 1024;
const UNDO_LIMIT: usize = 64;
const CONTEXT_BYTES: usize = 8 * 1024;

struct Snapshot {
    rope: Rope,
    state: u64,
    anchor: usize,
    caret: usize,
    columns: usize,
    cost: usize,
}

pub(crate) struct LargeDocument {
    pub rope: Rope,
    saved: Rope,
    pub anchor: usize,
    pub input_rejected: bool,
    pub caret: usize,
    pub columns: usize,
    pub reveal: bool,
    pub focus: bool,
    pub preferred_column: Option<usize>,
    pub newline: &'static str,
    serial: u64,
    state: u64,
    saved_state: u64,
    lf_rows: bool,
    revision: u64,
    edits: VecDeque<(u64, Option<InputEdit>)>,
    undo: VecDeque<Snapshot>,
    redo: VecDeque<Snapshot>,
    pub syntax: Option<VisibleSyntax>,
    pub syntax_checked: bool,
}

impl LargeDocument {
    pub fn new(text: &str) -> Self {
        let rope = Rope::from_str(text);
        let columns = rope.lines().map(|line| line.len_chars()).max().unwrap_or(0);
        Self {
            saved: rope.clone(),
            rope,
            anchor: 0,
            input_rejected: false,
            caret: 0,
            columns,
            reveal: false,
            focus: false,
            preferred_column: None,
            newline: if text
                .find('\n')
                .is_some_and(|i| i > 0 && text.as_bytes()[i - 1] == b'\r')
            {
                "\r\n"
            } else {
                "\n"
            },
            serial: 0,
            state: 0,
            saved_state: 0,
            lf_rows: lf_rows(text),
            revision: 0,
            edits: VecDeque::new(),
            undo: VecDeque::new(),
            redo: VecDeque::new(),
            syntax: None,
            syntax_checked: false,
        }
    }

    pub fn dirty(&self) -> bool {
        self.state != self.saved_state
    }

    pub fn saved_is(&self, text: &str) -> bool {
        self.saved == text
    }

    pub fn state_id(&self) -> u64 {
        self.state
    }
    pub fn mark_saved(&mut self, text: Rope, state: Option<u64>) {
        self.saved = text;
        // The editor may have switched to Ropey after the save started.
        self.saved_state = state.unwrap_or_else(|| {
            if self.saved == self.rope {
                self.state
            } else {
                self.undo
                    .iter()
                    .rev()
                    .find(|snap| snap.rope == self.saved)
                    .map_or(u64::MAX, |snap| snap.state)
            }
        });
    }

    pub(super) fn saved_buffer(&self) -> Rope {
        self.saved.clone()
    }

    pub(super) fn set_recovered_base(&mut self, base: &str) {
        self.saved = Rope::from_str(base);
        self.saved_state = u64::MAX;
    }

    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn position(&self, index: usize) -> (usize, usize) {
        let row = self.rope.char_to_line(index);
        (row, index - self.rope.line_to_char(row))
    }

    pub fn line_range(&self, row: usize) -> Range<usize> {
        let start = self.rope.line_to_char(row);
        let mut end = self.rope.line_to_char(row + 1);
        while end > start
            && matches!(
                self.rope.char(end - 1),
                '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            )
        {
            end -= 1;
        }
        start..end
    }

    pub fn move_to(&mut self, index: usize, extend: bool) {
        self.caret = index;
        if !extend {
            self.anchor = index;
        }
        self.reveal = true;
        self.preferred_column = None;
    }

    fn snapshot(&self, cost: usize) -> Snapshot {
        Snapshot {
            rope: self.rope.clone(),
            state: self.state,
            anchor: self.anchor,
            caret: self.caret,
            columns: self.columns,
            cost,
        }
    }

    fn record(&mut self, edit: Option<InputEdit>) {
        self.revision = self.revision.wrapping_add(1);
        self.edits.push_back((self.revision, edit));
        if self.edits.len() > UNDO_LIMIT {
            self.edits.pop_front();
        }
        self.reveal = true;
        self.preferred_column = None;
    }

    fn begin_edit(&mut self, cost: usize) {
        self.undo.push_back(self.snapshot(cost));
        let mut history_bytes: usize = self.undo.iter().map(|snapshot| snapshot.cost).sum();
        while self.undo.len() > 1 && (self.undo.len() > UNDO_LIMIT || history_bytes > FILE_LIMIT) {
            history_bytes -= self.undo.pop_front().unwrap().cost;
        }
        self.redo.clear();
    }

    pub fn apply_replacement(&mut self, replacement: Self) {
        self.begin_edit(self.rope.len_bytes() + replacement.rope.len_bytes());
        self.rope = replacement.rope;
        self.columns = replacement.columns;
        self.lf_rows &= replacement.lf_rows;
        self.serial = self.serial.wrapping_add(1);
        self.state = self.serial;
        self.anchor = self.rope.len_chars();
        self.caret = self.anchor;
        self.record(None);
    }

    pub fn replace(&mut self, range: Range<usize>, text: &str) -> bool {
        let start_byte = self.rope.char_to_byte(range.start);
        let old_end_byte = self.rope.char_to_byte(range.end);
        let removed = old_end_byte - start_byte;
        if text.contains('\0') || self.rope.len_bytes() - removed + text.len() > FILE_LIMIT {
            self.input_rejected = true;
            return false;
        }
        if self.rope.slice(range.clone()) == text {
            return false;
        }

        let (row, old_end_row) = (
            self.rope.char_to_line(range.start),
            self.rope.char_to_line(range.end),
        );
        let start_position = Point::new(row, start_byte - self.rope.line_to_byte(row));
        let old_end_position = Point::new(
            old_end_row,
            old_end_byte - self.rope.line_to_byte(old_end_row),
        );
        let new_end_position = match text.rsplit_once('\n') {
            Some((before, last)) => Point::new(
                row + 1 + before.bytes().filter(|b| *b == b'\n').count(),
                last.len(),
            ),
            None => Point::new(row, start_position.column + text.len()),
        };

        self.begin_edit(removed + text.len());
        let start = range.start;
        self.rope.remove(range);
        self.rope.insert(start, text);
        let end = start + text.chars().count();
        // Ropey also indexes Unicode and standalone CR line breaks. Tree-sitter
        // positions count only LF, so those buffers need a fresh tree after edits.
        self.lf_rows &= lf_rows(text)
            && [start, end].into_iter().all(|index| {
                index == 0
                    || self.rope.char(index - 1) != '\r'
                    || (index < self.rope.len_chars() && self.rope.char(index) == '\n')
            });
        self.anchor = end;
        self.caret = end;
        self.serial = self.serial.wrapping_add(1);
        self.state = self.serial;
        for line in row..=self.rope.char_to_line(end) {
            self.columns = self.columns.max(self.rope.line(line).len_chars());
        }
        self.columns = self.columns.min(self.rope.len_chars());
        self.record(self.lf_rows.then_some(InputEdit {
            start_byte,
            old_end_byte,
            new_end_byte: start_byte + text.len(),
            start_position,
            old_end_position,
            new_end_position,
        }));
        true
    }

    pub fn undo(&mut self, redo: bool) -> bool {
        let snapshot = if redo {
            self.redo.pop_back()
        } else {
            self.undo.pop_back()
        };
        let Some(snapshot) = snapshot else {
            return false;
        };
        let current = self.snapshot(snapshot.cost);
        if redo {
            self.undo.push_back(current);
        } else {
            self.redo.push_back(current);
        }
        self.rope = snapshot.rope;
        self.columns = snapshot.columns;
        self.state = snapshot.state;
        self.anchor = snapshot.anchor;
        self.caret = snapshot.caret;
        self.record(None);
        true
    }

    pub fn find_next(&mut self, query: &str) -> bool {
        // Searching the file is explicit. Navigation and painting only read nearby rope chunks.
        let text = self.rope.to_string();
        let start = self.rope.char_to_byte(self.selection().end);
        let Some(byte) = text[start..]
            .find(query)
            .map(|offset| start + offset)
            .or_else(|| text.find(query))
        else {
            return false;
        };
        self.anchor = self.rope.byte_to_char(byte);
        self.caret = self.rope.byte_to_char(byte + query.len());
        self.reveal = true;
        true
    }

    pub fn visible_syntax(
        &mut self,
        runtime: &Handle,
        ctx: &egui::Context,
        extension: Option<&str>,
        range: Range<usize>,
    ) -> Option<Arc<[Span]>> {
        if !self.syntax_checked {
            self.syntax_checked = true;
            self.syntax = extension.and_then(|ext| VisibleSyntax::start(runtime, ctx, ext));
        }
        self.syntax
            .as_mut()
            .and_then(|syntax| syntax.request(&self.rope, self.revision, &self.edits, range))
    }
}

fn lf_rows(text: &str) -> bool {
    !text.contains(['\u{b}', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'])
        && text
            .match_indices('\r')
            .all(|(byte, _)| text.as_bytes().get(byte + 1) == Some(&b'\n'))
}

type Span = (Range<usize>, Tone);

#[derive(Clone)]
struct Request {
    rope: Rope,
    revision: u64,
    edits: VecDeque<(u64, Option<InputEdit>)>,
    range: Range<usize>,
}

struct Highlight {
    revision: u64,
    range: Range<usize>,
    spans: Arc<[Span]>,
}

pub(crate) struct VisibleSyntax {
    requests: watch::Sender<Option<Request>>,
    results: Receiver<Highlight>,
    displayed: Option<Highlight>,
}

impl VisibleSyntax {
    fn start(runtime: &Handle, ctx: &egui::Context, ext: &str) -> Option<Self> {
        super::grammar(ext)?;
        let ext = ext.to_owned();
        let (requests, mut inputs) = watch::channel::<Option<Request>>(None);
        let (outputs, results) = mpsc::channel();
        let ctx = ctx.clone();
        runtime.spawn(async move {
            let mut worker = None;
            while inputs.changed().await.is_ok() {
                let Some(input) = inputs.borrow_and_update().clone() else {
                    continue;
                };
                let extension = ext.clone();
                let task = tokio::task::spawn_blocking(move || {
                    let mut worker = worker.or_else(|| {
                        Syntax::new(&extension).map(|syntax| (syntax, None::<(u64, Tree)>))
                    })?;
                    let result = highlight(&mut worker.0, &mut worker.1, input);
                    Some((worker, result))
                });
                let Ok(Some((updated, result))) = task.await else {
                    break;
                };
                worker = Some(updated);
                if outputs.send(result).is_err() {
                    break;
                }
                ctx.request_repaint();
            }
        });
        Some(Self {
            requests,
            results,
            displayed: None,
        })
    }

    fn request(
        &mut self,
        rope: &Rope,
        revision: u64,
        edits: &VecDeque<(u64, Option<InputEdit>)>,
        range: Range<usize>,
    ) -> Option<Arc<[Span]>> {
        if let Some(result) = self.results.try_iter().last() {
            self.displayed = Some(result);
        }
        if !self
            .requests
            .borrow()
            .as_ref()
            .is_some_and(|request| request.revision == revision && covers(&request.range, &range))
        {
            let start = rope.char_to_byte(rope.byte_to_char(range.start.saturating_sub(2048)));
            let end =
                rope.char_to_byte(rope.byte_to_char((range.end + 2048).min(rope.len_bytes())));
            self.requests.send_replace(Some(Request {
                rope: rope.clone(),
                revision,
                edits: edits.clone(),
                range: start..end,
            }));
        }
        self.displayed
            .as_ref()
            .filter(|result| {
                result.revision == revision
                    && result.range.start <= range.end
                    && range.start <= result.range.end
            })
            .map(|result| result.spans.clone())
    }
}

fn covers(available: &Range<usize>, requested: &Range<usize>) -> bool {
    available.start <= requested.start && available.end >= requested.end
}

fn highlight(syntax: &mut Syntax, retained: &mut Option<(u64, Tree)>, input: Request) -> Highlight {
    let Request {
        rope,
        revision,
        edits,
        range,
    } = input;
    let mut spans = Vec::new();
    if rope.len_bytes() <= FULL_SYNTAX_LIMIT {
        if !retained
            .as_ref()
            .is_some_and(|(version, _)| *version == revision)
        {
            let old = retained.take().and_then(|(version, mut tree)| {
                let mut current = version;
                for (number, edit) in edits.iter().filter(|(number, _)| *number > version) {
                    if *number != current + 1 {
                        return None;
                    }
                    tree.edit(edit.as_ref()?);
                    current = *number;
                }
                (current == revision).then_some(tree)
            });
            *retained =
                parse_slice(syntax, rope.slice(..), old.as_ref()).map(|tree| (revision, tree));
        }
        if let Some((_, tree)) = retained {
            capture(syntax, tree, rope.slice(..), range.clone(), 0, &mut spans);
        }
    } else {
        // Bound parser memory for very large or generated documents.
        *retained = None;
        let start = rope.char_to_byte(rope.byte_to_char(range.start.saturating_sub(CONTEXT_BYTES)));
        let end = rope.char_to_byte(
            rope.byte_to_char(
                (range.end + CONTEXT_BYTES)
                    .min(start + 128 * 1024)
                    .min(rope.len_bytes()),
            ),
        );
        let slice = rope.byte_slice(start..end);
        if let Some(tree) = parse_slice(syntax, slice, None) {
            capture(
                syntax,
                &tree,
                slice,
                (range.start - start).min(slice.len_bytes())
                    ..(range.end - start).min(slice.len_bytes()),
                start,
                &mut spans,
            );
        }
    }
    spans.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
    Highlight {
        revision,
        range,
        spans: spans.into(),
    }
}

fn parse_slice(syntax: &mut Syntax, text: RopeSlice<'_>, old: Option<&Tree>) -> Option<Tree> {
    syntax.parser.parse_with_options(
        &mut |byte, _| {
            if byte >= text.len_bytes() {
                return &[][..];
            }
            let (chunk, start, _, _) = text.chunk_at_byte(byte);
            &chunk.as_bytes()[byte - start..]
        },
        old,
        None,
    )
}

fn capture(
    syntax: &Syntax,
    tree: &Tree,
    text: RopeSlice<'_>,
    range: Range<usize>,
    offset: usize,
    spans: &mut Vec<Span>,
) {
    let mut cursor = QueryCursor::new();
    cursor.set_match_limit(128);
    cursor.set_byte_range(range);
    let mut captures = cursor.captures(
        &syntax.query,
        tree.root_node(),
        |node: tree_sitter::Node| {
            text.get_byte_slice(node.byte_range())
                .unwrap_or_else(|| RopeSlice::from(""))
                .chunks()
                .map(str::as_bytes)
        },
    );
    while let Some((matched, index)) = captures.next() {
        let capture = matched.captures()[*index];
        if let Some(tone) = Tone::from_capture(syntax.query.capture_names()[capture.index as usize])
        {
            let range = capture.node.byte_range();
            spans.push((range.start + offset..range.end + offset, tone));
            if spans.len() == 4096 {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_wraps_to_a_match_that_contains_the_caret() {
        let mut buffer = LargeDocument::new("prefix héllo suffix");
        buffer.anchor = 9;
        buffer.caret = 9;
        assert!(buffer.find_next("héllo"));
        assert_eq!(buffer.selection(), 7..12);
        assert!(buffer.find_next("héllo"));
        assert_eq!(buffer.selection(), 7..12);
    }

    #[test]
    fn highlights_multiline_context_and_shifts_spans_after_unicode_edit() {
        let source = "/* opening\r\n café inside\r\n*/\r\nfn opened() {}";
        let mut document = LargeDocument::new(source);
        let mut syntax = Syntax::new("rs").unwrap();
        let mut tree = None;
        let request = |document: &LargeDocument, line: usize| Request {
            rope: document.rope.clone(),
            revision: document.revision,
            edits: document.edits.clone(),
            range: document.rope.line_to_byte(line)..document.rope.line_to_byte(line + 1),
        };
        let comment = highlight(&mut syntax, &mut tree, request(&document, 1));
        assert!(comment.spans.iter().any(|(span, tone)| {
            matches!(tone, Tone::Comment) && span.start == 0 && span.end > comment.range.start
        }));
        assert!(document.replace(0..0, "// Ω\r\n"));
        let keyword = highlight(&mut syntax, &mut tree, request(&document, 4));
        let start = document.rope.line_to_byte(4);
        assert!(
            keyword.spans.iter().any(|(span, tone)| {
                matches!(tone, Tone::Keyword) && span == &(start..start + 2)
            })
        );
    }

    #[test]
    fn oversized_documents_color_a_bounded_window_at_file_offsets() {
        let rope = Rope::from_str(&"fn sample() {}\n".repeat(75_000));
        let start = rope.line_to_byte(66_000);
        let input = Request {
            range: start..start + 14,
            rope,
            revision: 0,
            edits: VecDeque::new(),
        };
        let mut syntax = Syntax::new("rs").unwrap();
        let mut tree = None;
        let result = highlight(&mut syntax, &mut tree, input);
        assert!(tree.is_none());
        assert!(
            result.spans.iter().any(|(span, tone)| {
                matches!(tone, Tone::Keyword) && span == &(start..start + 2)
            })
        );
    }
}
