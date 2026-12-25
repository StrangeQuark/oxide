mod large;

use crate::workspace::Workspace;
use anyhow::{Result, bail};
use eframe::egui::{self, Color32, FontId, TextFormat, text::LayoutJob};
pub(crate) use large::{FILE_LIMIT, LargeDocument};
use std::{
    ops::Range,
    path::{Path, PathBuf},
};
use tree_sitter::{
    InputEdit, Language, Parser, Point, Query, QueryCursor, StreamingIterator, Tree,
};

pub struct Syntax {
    parser: Parser,
    query: Query,
    tree: Option<Tree>,
    previous: String,
    spans: Vec<(Range<usize>, Tone)>,
}

#[derive(Clone, Copy)]
pub(crate) enum Tone {
    Comment,
    Keyword,
    String,
    Number,
    Type,
    Function,
}

pub const HIGHLIGHT_LIMIT: usize = 128 * 1024;
pub const MAX_TABS: usize = 32;
const VIRTUAL_EDITOR_THRESHOLD: usize = 96 * 1024;

fn grammar(extension: &str) -> Option<(Language, &'static str)> {
    Some(match extension {
        "rs" | "rust" => (
            tree_sitter_rust::LANGUAGE.into(),
            tree_sitter_rust::HIGHLIGHTS_QUERY,
        ),
        "py" | "python" => (
            tree_sitter_python::LANGUAGE.into(),
            tree_sitter_python::HIGHLIGHTS_QUERY,
        ),
        "java" => (
            tree_sitter_java::LANGUAGE.into(),
            tree_sitter_java::HIGHLIGHTS_QUERY,
        ),
        "js" | "javascript" | "jsx" | "mjs" | "cjs" => (
            tree_sitter_javascript::LANGUAGE.into(),
            tree_sitter_javascript::HIGHLIGHT_QUERY,
        ),
        "ts" | "typescript" => (
            tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
        ),
        "tsx" => (
            tree_sitter_typescript::LANGUAGE_TSX.into(),
            tree_sitter_typescript::HIGHLIGHTS_QUERY,
        ),
        "c" | "h" => (
            tree_sitter_c::LANGUAGE.into(),
            tree_sitter_c::HIGHLIGHT_QUERY,
        ),
        "cpp" | "cxx" | "cc" | "hpp" | "c++" => (
            tree_sitter_cpp::LANGUAGE.into(),
            tree_sitter_cpp::HIGHLIGHT_QUERY,
        ),
        "json" => (
            tree_sitter_json::LANGUAGE.into(),
            tree_sitter_json::HIGHLIGHTS_QUERY,
        ),
        "yaml" | "yml" => (
            tree_sitter_yaml::LANGUAGE.into(),
            tree_sitter_yaml::HIGHLIGHTS_QUERY,
        ),
        "xml" | "svg" => (
            tree_sitter_xml::LANGUAGE_XML.into(),
            tree_sitter_xml::XML_HIGHLIGHT_QUERY,
        ),
        "sql" => (
            tree_sitter_sqlite3::LANGUAGE.into(),
            tree_sitter_sqlite3::HIGHLIGHTS_QUERY,
        ),
        "sh" | "bash" => (
            tree_sitter_bash::LANGUAGE.into(),
            tree_sitter_bash::HIGHLIGHT_QUERY,
        ),
        "md" | "markdown" => (
            tree_sitter_md::LANGUAGE.into(),
            tree_sitter_md::HIGHLIGHT_QUERY_BLOCK,
        ),
        "html" | "htm" => (
            tree_sitter_html::LANGUAGE.into(),
            tree_sitter_html::HIGHLIGHTS_QUERY,
        ),
        "css" => (
            tree_sitter_css::LANGUAGE.into(),
            tree_sitter_css::HIGHLIGHTS_QUERY,
        ),
        "toml" => (
            tree_sitter_toml_ng::LANGUAGE.into(),
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
        ),
        _ => return None,
    })
}

impl Tone {
    fn from_capture(name: &str) -> Option<Self> {
        match name.split('.').next()? {
            "comment" | "spell" => Some(Self::Comment),
            "keyword" | "operator" | "conditional" | "repeat" | "include" | "preproc" => {
                Some(Self::Keyword)
            }
            "string" | "character" | "escape" => Some(Self::String),
            "number" | "float" | "boolean" | "constant" => Some(Self::Number),
            "type" | "tag" | "attribute" | "property" | "constructor" => Some(Self::Type),
            "function" | "method" | "label" | "text" | "markup" => Some(Self::Function),
            _ => None,
        }
    }

    fn color(self, dark: bool) -> Color32 {
        let rgb = match (self, dark) {
            (Self::Comment, true) => (128, 144, 153),
            (Self::Keyword, true) => (199, 161, 244),
            (Self::String, true) => (156, 208, 167),
            (Self::Number, true) => (239, 188, 126),
            (Self::Type, true) => (119, 201, 219),
            (Self::Function, true) => (145, 180, 247),
            (Self::Comment, false) => (100, 112, 120),
            (Self::Keyword, false) => (125, 62, 173),
            (Self::String, false) => (44, 119, 67),
            (Self::Number, false) => (151, 78, 23),
            (Self::Type, false) => (15, 111, 128),
            (Self::Function, false) => (45, 79, 167),
        };
        Color32::from_rgb(rgb.0, rgb.1, rgb.2)
    }
}

impl Syntax {
    pub fn new(extension: &str) -> Option<Self> {
        let (language, source) = grammar(extension)?;
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let source = if matches!(extension, "ts" | "typescript" | "tsx") {
            let common = r#"
                ["const" "let" "var" "function" "return" "async" "await" "if" "else" "for" "while" "import" "from" "new"] @keyword
                [(string) (template_string)] @string
                [(true) (false) (null)] @constant
                (number) @number
                (comment) @comment
                (function_declaration name: (identifier) @function)
            "#;
            let jsx = if extension == "tsx" {
                "(jsx_opening_element name: (identifier) @tag) (jsx_closing_element name: (identifier) @tag)"
            } else {
                ""
            };
            std::borrow::Cow::Owned(format!("{source}\n{common}\n{jsx}"))
        } else {
            std::borrow::Cow::Borrowed(source)
        };
        let query = Query::new(&language, &source).ok()?;
        Some(Self {
            parser,
            query,
            tree: None,
            previous: String::new(),
            spans: Vec::new(),
        })
    }

    fn update(&mut self, text: &str) {
        if self.tree.is_some() && text == self.previous {
            return;
        }
        if let Some(tree) = &mut self.tree {
            tree.edit(&edit_between(&self.previous, text));
        }
        self.tree = self.parser.parse(text, self.tree.as_ref());
        self.previous.clear();
        self.previous.push_str(text);
        self.spans.clear();
        if let Some(tree) = &self.tree {
            let mut cursor = QueryCursor::new();
            cursor.set_match_limit(128);
            let mut captures = cursor.captures(&self.query, tree.root_node(), text.as_bytes());
            while let Some((matched, capture)) = captures.next() {
                let capture = matched.captures()[*capture];
                if let Some(tone) =
                    Tone::from_capture(self.query.capture_names()[capture.index as usize])
                {
                    self.spans.push((capture.node.byte_range(), tone));
                    if self.spans.len() >= 16_000 {
                        break;
                    }
                }
            }
            self.spans
                .sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
        }
    }

    pub fn layout(syntax: Option<&mut Self>, ui: &egui::Ui, text: &str, wrap: f32) -> LayoutJob {
        Self::layout_with_colors(
            syntax,
            text,
            wrap,
            ui.visuals().text_color(),
            ui.visuals().dark_mode,
        )
    }

    pub fn layout_with_colors(
        syntax: Option<&mut Self>,
        text: &str,
        wrap: f32,
        color: Color32,
        dark: bool,
    ) -> LayoutJob {
        if let Some(syntax) = syntax.filter(|_| text.len() <= HIGHLIGHT_LIMIT) {
            syntax.update(text);
            Self::layout_spans(text, 0, &syntax.spans, wrap, color, dark)
        } else {
            Self::layout_spans(text, 0, &[], wrap, color, dark)
        }
    }

    pub(crate) fn layout_spans(
        text: &str,
        start: usize,
        spans: &[(Range<usize>, Tone)],
        wrap: f32,
        color: Color32,
        dark: bool,
    ) -> LayoutJob {
        let font = FontId::monospace(13.0);
        let format = TextFormat {
            font_id: font.clone(),
            color,
            line_height: Some(19.0),
            ..Default::default()
        };
        let mut job = LayoutJob::default();
        job.wrap.max_width = wrap;
        let mut end = 0;
        for (range, tone) in spans
            .iter()
            .take_while(|(range, _)| range.start < start + text.len())
        {
            let first = range.start.saturating_sub(start);
            let last = range.end.saturating_sub(start).min(text.len());
            if first < end || first >= last {
                continue;
            }
            job.append(&text[end..first], 0.0, format.clone());
            job.append(
                &text[first..last],
                0.0,
                TextFormat {
                    color: tone.color(dark),
                    ..format.clone()
                },
            );
            end = last;
        }
        job.append(&text[end..], 0.0, format);
        job
    }
}

fn point(text: &str, offset: usize) -> Point {
    let prefix = &text.as_bytes()[..offset];
    Point::new(
        prefix.iter().filter(|&&c| c == b'\n').count(),
        prefix.iter().rev().take_while(|&&c| c != b'\n').count(),
    )
}

fn edit_between(old: &str, new: &str) -> InputEdit {
    let mut start = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let mut common_end = old[start..]
        .bytes()
        .rev()
        .zip(new[start..].bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while !old.is_char_boundary(old.len() - common_end)
        || !new.is_char_boundary(new.len() - common_end)
    {
        common_end -= 1;
    }
    let old_end = old.len() - common_end;
    let new_end = new.len() - common_end;
    InputEdit {
        start_byte: start,
        old_end_byte: old_end,
        new_end_byte: new_end,
        start_position: point(old, start),
        old_end_position: point(old, old_end),
        new_end_position: point(new, new_end),
    }
}

pub struct Save {
    pub path: PathBuf,
    base: ropey::Rope,
    text: ropey::Rope,
    state: Option<u64>,
    pub expected: Option<Conflict>,
}

impl Save {
    pub fn write(&mut self, workspace: &Workspace) -> Result<()> {
        let disk = workspace.read_optional(&self.path, FILE_LIMIT);
        let matches = match &self.expected {
            Some(Conflict::Changed(text)) => matches!(&disk, Ok(Some(current)) if current == text),
            Some(Conflict::Missing) => matches!(&disk, Ok(None)),
            _ => matches!(&disk, Ok(Some(current)) if self.base == current.as_str()),
        };
        if !matches {
            self.expected = Some(Document::conflict_for(disk));
            bail!("The disk version changed. Resolve the conflict before saving.");
        }
        workspace.atomic_write(&self.path, &self.text.to_string(), matches!(disk, Ok(None)))
    }
}

#[derive(Clone)]
pub enum Conflict {
    Changed(String),
    Missing,
    Unreadable(String),
}

pub struct Document {
    pub path: PathBuf,
    pub text: String,
    pub(crate) large: Option<LargeDocument>,
    pub base: String,
    pub syntax: Option<Syntax>,
    syntax_checked: bool,
    pub selection: Option<Range<usize>>,
    pub jump: Option<Range<usize>>,
    pub conflict: Option<Conflict>,
    pub epoch: u64,
    pub revision: u64,
}

impl Document {
    pub fn load(workspace: &Workspace, path: PathBuf) -> Result<Self> {
        let text = workspace.read(&path, FILE_LIMIT)?;
        Ok(Self::new(path, text))
    }

    fn new(path: PathBuf, mut text: String) -> Self {
        let large = (text.len() > VIRTUAL_EDITOR_THRESHOLD
            || text.lines().any(|line| line.len() > 16 * 1024))
        .then(|| {
            let document = LargeDocument::new(&text);
            text = String::new();
            document
        });
        Self {
            path,
            base: text.clone(),
            text,
            large,
            syntax: None,
            syntax_checked: false,
            selection: None,
            jump: None,
            conflict: None,
            epoch: 0,
            revision: 0,
        }
    }

    pub(crate) fn prepare_input(&mut self, incoming: usize) {
        if self.large.is_some()
            || (self.text.len().saturating_add(incoming) <= VIRTUAL_EDITOR_THRESHOLD
                && !self.text.lines().any(|line| line.len() > 16 * 1024))
        {
            return;
        }
        let mut large = LargeDocument::new(&self.text);
        if self.base != self.text {
            large.set_recovered_base(&self.base);
        }
        if let Some(range) = self.jump.take().or(self.selection.take()) {
            large.anchor = range.start.min(large.rope.len_chars());
            large.caret = range.end.min(large.rope.len_chars());
        }
        self.base = String::new();
        self.text = String::new();
        self.syntax = None;
        self.large = Some(large);
    }

    pub fn widget_id(&self) -> egui::Id {
        egui::Id::unique(("buffer", &self.path, self.epoch))
    }

    pub fn forget_widget(&self, ctx: &egui::Context) {
        ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.widget_id()));
    }

    pub fn highlighter(&mut self) {
        if !self.syntax_checked {
            self.syntax_checked = true;
            self.syntax = self
                .path
                .extension()
                .and_then(|s| s.to_str())
                .and_then(Syntax::new);
        }
    }

    pub fn dirty(&self) -> bool {
        self.large
            .as_ref()
            .map_or_else(|| self.text != self.base, LargeDocument::dirty)
    }

    pub(crate) fn content(&self) -> std::borrow::Cow<'_, str> {
        self.large.as_ref().map_or_else(
            || self.text.as_str().into(),
            |doc| doc.rope.to_string().into(),
        )
    }

    fn base_is(&self, text: &str) -> bool {
        self.large
            .as_ref()
            .map_or_else(|| self.base == text, |doc| doc.saved_is(text))
    }

    pub(crate) fn recovery_buffers(&self) -> (ropey::Rope, ropey::Rope) {
        self.large.as_ref().map_or_else(
            || {
                (
                    ropey::Rope::from_str(&self.base),
                    ropey::Rope::from_str(&self.text),
                )
            },
            |large| (large.saved_buffer(), large.rope.clone()),
        )
    }

    pub(crate) fn recovered(
        path: PathBuf,
        base: String,
        text: String,
        disk: Result<Option<String>>,
    ) -> Self {
        if let Ok(Some(current)) = &disk
            && current == &text
        {
            return Self::new(path, text);
        }
        let mut doc = Self::new(path, text);
        if let Some(large) = &mut doc.large {
            large.set_recovered_base(&base);
        } else {
            doc.base = base;
        }
        doc.refresh(disk);
        doc
    }

    pub fn snapshot_for_save(&self, overwrite: bool) -> Save {
        let (base, text) = self.recovery_buffers();
        Save {
            path: self.path.clone(),
            base,
            text,
            state: self.large.as_ref().map(|l| l.state_id()),
            expected: if overwrite {
                self.conflict.clone()
            } else {
                None
            },
        }
    }

    pub fn finish_save(&mut self, save: Save) {
        if let Some(large) = &mut self.large {
            large.mark_saved(save.text, save.state);
        } else {
            self.base = save.text.to_string();
        }
        self.revision = self.revision.wrapping_add(1);
        self.conflict = None;
    }

    #[cfg(test)]
    pub fn save(&mut self, workspace: &Workspace, overwrite: bool) -> Result<()> {
        let mut save = self.snapshot_for_save(overwrite);
        if let Err(error) = save.write(workspace) {
            if save.expected.is_some() {
                self.conflict = save.expected;
            }
            return Err(error);
        }
        self.finish_save(save);
        self.set_dirty(workspace);
        Ok(())
    }

    pub fn refresh(&mut self, disk: Result<Option<String>>) {
        if let Ok(Some(text)) = &disk
            && self.base_is(text)
        {
            self.conflict = None;
            return;
        }
        if self.dirty() {
            self.conflict = Some(Self::conflict_for(disk));
        } else if let Ok(Some(text)) = disk {
            self.replace_from_disk(text);
        } else {
            self.conflict = Some(Self::conflict_for(disk));
        }
    }

    fn conflict_for(disk: Result<Option<String>>) -> Conflict {
        match disk {
            Ok(Some(text)) => Conflict::Changed(text),
            Ok(None) => Conflict::Missing,
            Err(error) => Conflict::Unreadable(error.to_string()),
        }
    }

    pub fn replace_from_disk(&mut self, text: String) {
        let epoch = self.epoch.wrapping_add(1);
        let revision = self.revision.wrapping_add(1);
        *self = Self::new(self.path.clone(), text);
        self.epoch = epoch;
        self.revision = revision;
    }

    pub fn goto_line(&mut self, line: usize) {
        if let Some(large) = &mut self.large {
            let row = line
                .saturating_sub(1)
                .min(large.rope.len_lines().saturating_sub(1));
            large.move_to(large.rope.line_to_char(row), false);
            large.focus = true;
            return;
        }
        let char_index = self
            .text
            .split_inclusive('\n')
            .take(line.saturating_sub(1))
            .map(|line| line.chars().count())
            .sum();
        self.jump = Some(char_index..char_index);
    }

    pub fn selected(&self) -> Option<String> {
        if let Some(large) = &self.large {
            let range = large.selection();
            return (!range.is_empty()).then(|| large.rope.slice(range).to_string());
        }
        let range = self.selection.as_ref()?;
        (!range.is_empty()).then(|| {
            self.text
                .chars()
                .skip(range.start)
                .take(range.len())
                .collect()
        })
    }

    pub fn find_next(&mut self, query: &str) -> bool {
        if query.is_empty() {
            return false;
        }
        if let Some(large) = &mut self.large {
            return large.find_next(query);
        }
        let end = self.selection.as_ref().map_or(0, |range| range.end);
        let start = self
            .text
            .char_indices()
            .nth(end)
            .map_or(self.text.len(), |(i, _)| i);
        let position = self.text[start..]
            .find(query)
            .map(|at| at + start)
            .or_else(|| self.text.find(query));
        if let Some(position) = position {
            let char_index = self.text[..position].chars().count();
            self.jump = Some(char_index..char_index + query.chars().count());
            true
        } else {
            false
        }
    }

    pub(crate) fn replace_selected(&mut self, query: &str, replacement: &str) -> bool {
        if let Some(large) = &mut self.large {
            let range = large.selection();
            return large.rope.slice(range.clone()) == query && large.replace(range, replacement);
        }
        let Some(range) = self
            .selection
            .clone()
            .filter(|_| self.selected().as_deref() == Some(query))
        else {
            return false;
        };
        let byte = |n| {
            self.text
                .char_indices()
                .nth(n)
                .map_or(self.text.len(), |(offset, _)| offset)
        };
        let bytes = byte(range.start)..byte(range.end);
        if self.text.len() - bytes.len() + replacement.len() > FILE_LIMIT
            || replacement.contains('\0')
        {
            return false;
        }
        self.text.replace_range(bytes, replacement);
        let end = range.start + replacement.chars().count();
        self.selection = Some(end..end);
        true
    }

    pub fn set_dirty(&self, workspace: &Workspace) {
        let mut dirty = workspace.dirty.lock().unwrap();
        if self.dirty() {
            dirty.insert(self.path.clone());
        } else {
            dirty.remove(&self.path);
        }
    }
}

pub fn replace_all(text: &str, query: &str, replacement: &str) -> Result<Option<String>> {
    if query.is_empty() || query == replacement {
        return Ok(None);
    }
    let count = text.matches(query).count();
    if count == 0 {
        return Ok(None);
    }
    let size =
        (text.len() - count * query.len()).saturating_add(count.saturating_mul(replacement.len()));
    if size > FILE_LIMIT || replacement.contains('\0') {
        bail!("Edit rejected. Text must fit within 16 MiB and contain no NUL characters.");
    }
    Ok(Some(text.replace(query, replacement)))
}

pub fn label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn large_file_edits_undo_and_save_with_disk_conflict_checks() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace = Workspace::open(temp.path())?;
        let path = workspace.root.join("large.rs");
        let initial = "let text = \"café\";\r\n".repeat(55_000);
        workspace.atomic_write(&path, &initial, true)?;
        let mut document = Document::load(&workspace, path.clone())?;
        let large = document.large.as_mut().unwrap();
        assert_eq!(large.newline, "\r\n");
        assert!(large.replace(0..3, "const"));
        assert!(large.dirty());
        assert!(large.undo(false));
        assert!(!large.dirty());
        assert!(large.undo(true));
        document.save(&workspace, false)?;
        assert!(!document.dirty());
        assert_eq!(
            workspace.read(&path, FILE_LIMIT)?,
            initial.replacen("let", "const", 1)
        );

        assert!(document.large.as_mut().unwrap().replace(0..5, "static"));
        workspace.atomic_write(&path, "external version", false)?;
        assert!(document.save(&workspace, false).is_err());
        assert_eq!(workspace.read(&path, FILE_LIMIT)?, "external version");
        assert!(matches!(document.conflict, Some(Conflict::Changed(_))));
        document.save(&workspace, true)?;
        assert!(
            workspace
                .read(&path, FILE_LIMIT)?
                .starts_with("static text")
        );
        Ok(())
    }

    #[test]
    fn supported_queries_load_and_incremental_unicode_edits_reparse() {
        for (ext, text) in [
            ("java", "class Example { int x = 2; }"),
            ("js", "const value = 'test';"),
            ("ts", "type Value = string;"),
            ("tsx", "const a = <div>hello</div>;"),
            ("py", "def main():\n    return 1"),
            ("rs", "fn main() { let x = 2; }"),
            ("c", "int main(void) { return 2; }"),
            ("cpp", "class Example { int x = 2; };"),
            ("json", r#"{"name":"sample", "count":2}"#),
            ("yaml", "sample: true\n"),
            ("xml", "<sample key=\"value\"/>"),
            ("sql", "SELECT 'sample' FROM items WHERE id = 2;"),
            ("sh", "# test\necho 'sample'"),
            ("md", "# Sample\n\n- paragraph"),
            ("html", "<div class=\"a\">Sample</div>"),
            ("css", ".sample { color: red; }"),
            ("toml", "[sample]\nvalue = 2\n"),
        ] {
            let mut syntax =
                Syntax::new(ext).unwrap_or_else(|| panic!("query did not compile for {ext}"));
            syntax.update(text);
            assert!(!syntax.spans.is_empty(), "no highlights for {ext}");
        }
        let mut syntax = Syntax::new("rs").unwrap();
        syntax.update("fn main() { let x = \"λ\"; }");
        let updated = "fn main() { let x = \"é\"; }";
        syntax.update(updated);
        assert_eq!(syntax.tree.unwrap().root_node().end_byte(), updated.len());
    }

    #[test]
    fn save_keeps_external_and_unsaved_versions_until_resolved() {
        let root = tempfile::tempdir().unwrap();
        let workspace = Workspace::open(root.path()).unwrap();
        let path = workspace.root.join("sample.txt");
        workspace.atomic_write(&path, "original", true).unwrap();
        let mut document = Document::load(&workspace, path.clone()).unwrap();
        document.text = "editor version".into();
        document.set_dirty(&workspace);
        workspace
            .atomic_write(&path, "external version", false)
            .unwrap();
        assert!(document.save(&workspace, false).is_err());
        assert!(
            matches!(&document.conflict, Some(Conflict::Changed(text)) if text == "external version")
        );
        assert_eq!(document.text, "editor version");
        assert_eq!(workspace.read(&path, 512).unwrap(), "external version");
        document.save(&workspace, true).unwrap();
        assert_eq!(workspace.read(&path, 512).unwrap(), "editor version");
        assert!(!document.dirty());
    }

    #[test]
    fn edits_during_background_save_remain_dirty() -> Result<()> {
        let root = tempfile::tempdir()?;
        let workspace = Workspace::open(root.path())?;
        for original in ["abc".into(), "abc".repeat(50000)] {
            let path = workspace.root.join(original.len().to_string());
            workspace.atomic_write(&path, &original, true)?;
            let mut doc = Document::load(&workspace, path.clone())?;
            let edit = |doc: &mut Document, value: &str| {
                if let Some(large) = &mut doc.large {
                    assert!(large.replace(0..1, value));
                } else {
                    doc.text.replace_range(0..1, value);
                }
            };
            edit(&mut doc, "1");
            let mut save = doc.snapshot_for_save(false);
            edit(&mut doc, "2");
            save.write(&workspace)?;
            doc.finish_save(save);
            assert!(doc.dirty());
            assert!(doc.content().starts_with('2'));
            assert!(workspace.read(&path, FILE_LIMIT)?.starts_with('1'));
            doc.save(&workspace, false)?;
            assert!(!doc.dirty());
        }
        Ok(())
    }

    #[test]
    fn replace_all_is_bounded_and_undoable() {
        assert!(replace_all("aa", "a", &"a".repeat(FILE_LIMIT / 2 + 1)).is_err());
        let mut doc = LargeDocument::new("a a");
        let original = doc.rope.clone();
        let replaced = replace_all("a a", "a", "bb").unwrap().unwrap();
        doc.apply_replacement(LargeDocument::new(&replaced));
        assert_eq!(doc.rope, "bb bb");
        assert!(!doc.rope.is_instance(&original));
        assert!(doc.undo(false));
        assert_eq!(doc.rope, "a a");
        assert!(!doc.dirty());
    }

    #[test]
    fn large_paste_promotes_without_truncating() {
        let mut d = Document::new("a".into(), "abc".into());
        d.selection = Some(1..2);
        let text = "x".repeat(200000);
        d.prepare_input(text.len());
        let large = d.large.as_mut().unwrap();
        assert!(large.replace(large.selection(), &text));
        assert_eq!(large.rope, format!("a{text}c").as_str());
        assert!(large.undo(false));
        assert!(!large.dirty());
    }
    #[test]
    fn replace_advances_from_new_end() {
        let mut d = Document::new("a".into(), "foofoofoo".into());
        d.selection = Some(0..3);
        assert!(d.replace_selected("foo", ""));
        assert!(d.find_next("foo"));
        assert_eq!(d.jump, Some(0..3));
    }
}
