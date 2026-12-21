//! The code editor widget.
//!
//! Only the lines inside the viewport are laid out, highlighted and painted, so the cost of a
//! frame does not depend on the size of the file. Text lives in a rope; syntax trees are
//! updated incrementally from the edits.

use super::theme::Theme;
use super::widgets::{self, RADIUS_S};
use super::icons;
use crate::core::buffer::{Buffer, Selection};
use crate::core::build::Severity;
use crate::core::i18n::{tr, trf};
use crate::core::lsp::{CompletionItem, LspDiagnostic, LspPosition, LspRange, SignatureHelp, completion_kind_label};
use crate::core::syntax::{Language, Symbol, Syntax, Token};
use egui::text::{CCursor, LayoutJob, TextFormat};
use egui::{Align2, Color32, CornerRadius, Event, FontId, Id, Key, Pos2, Rect, Sense, Stroke, Ui, Vec2, pos2, vec2};
use super::keymap::Command;
use std::collections::{BTreeSet, HashMap};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const COMPLETION_ROWS: usize = 10;

#[derive(Debug, Clone, PartialEq)]
pub struct DocDiagnostic {
    pub range: Range<usize>,
    pub severity: Severity,
    pub code: String,
    pub message: String,
    pub line: usize,
    pub column: usize,
}

pub struct Completion {
    /// Char index where the identifier being completed starts.
    pub start: usize,
    pub items: Vec<CompletionItem>,
    pub filtered: Vec<usize>,
    pub selected: usize,
    pub scroll: usize,
    /// Smart ranking: extra score per label (usage, proximity, context, AI), and the
    /// position of each item in the order the provider gave.
    pub smart: bool,
    pub boosts: HashMap<String, i32>,
    server_rank: Vec<u16>,
    /// The item the AI model predicts (shown with a sparkle).
    pub ai_pick: Option<String>,
    /// This list, among those shown one after the other (answers of the server name it).
    pub id: u64,
    /// What the server said of each item once asked (signature, documentation), by item.
    pub resolved: HashMap<usize, crate::core::lsp::ResolvedCompletion>,
    requested: std::collections::HashSet<usize>,
    /// Shown under the list when it does not come from the language server: why.
    pub note: Option<String>,
    /// The overloads of methods, asked when the user goes through them (by item), and the
    /// overload shown for an item (item, index).
    pub overloads: HashMap<usize, Vec<crate::core::lsp::Signature>>,
    overloads_requested: std::collections::HashSet<usize>,
    pub overload: (usize, usize),
}

static COMPLETION_LISTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// A call being filled after a method was completed: where its `(` is (Tab goes from one
/// argument to the next).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArgumentSession {
    pub open: usize,
}

/// An inline suggestion ("ghost text") shown after the caret; Tab inserts it.
#[derive(Debug, Clone, PartialEq)]
pub struct Ghost {
    pub at: usize,
    pub version: u64,
    pub text: String,
}

pub struct Hover {
    pub word: Range<usize>,
    pub card: crate::core::docs::DocCard,
    /// Where the card sits on screen, fixed when it first appears.
    pub anchor: Option<egui::Pos2>,
    /// An AI provider is configured: the card offers "Explain with AI".
    pub explainable: bool,
    /// Asked from the keyboard (quick documentation): anchored to the caret, it stays until
    /// the caret moves, the text changes or Escape, whatever the pointer does.
    pub pinned: bool,
    /// Screen rectangle of the word, so the card sits under it without covering it.
    pub word_rect: Option<Rect>,
    /// The language server was asked: (its name, since when). The card says it is fetching.
    pub loading: Option<(String, f64)>,
    /// Shown only while waiting for the server (nothing was found in the code).
    pub placeholder: bool,
}

impl Hover {
    pub fn new(word: Range<usize>, card: crate::core::docs::DocCard, explainable: bool) -> Self {
        Self { word, card, anchor: None, explainable, pinned: false, word_rect: None, loading: None, placeholder: false }
    }
}

#[derive(Default)]
pub struct Find {
    pub query: String,
    pub matches: Vec<Range<usize>>,
    pub focus: bool,
    /// Buffer version, query, options and scope the matches were computed for.
    pub(crate) computed_for: (u64, String, u8, Option<Range<usize>>),
    /// The replace row is shown (with its text); see `editor_replace`.
    pub replace: Option<String>,
    pub focus_replace: bool,
    pub options: crate::core::index::TextSearchOptions,
    /// "In selection": the matches are looked for in this range only.
    pub scope: Option<Range<usize>>,
    /// Where the caret was when the bar opened (typing selects the first match from there).
    pub origin: usize,
    /// An invalid regular expression, and what the last "Replace all" did.
    pub error: Option<String>,
    pub notice: Option<String>,
}

/// What the editor asks the application to do (things that need the language server or disk).
#[derive(Debug, Clone, PartialEq)]
pub enum EditorAction {
    Save,
    Complete { trigger: Option<char> },
    Hover { at: usize, pinned: bool },
    SignatureHelp,
    GotoDefinition { at: usize },
    /// A type hint was clicked: the type of what is at `at` (named `name` in the hint).
    GotoTypeDefinition { at: usize, name: String },
    FindReferences { at: usize },
    Rename { at: usize },
    Format,
    /// 1-based line whose breakpoint is toggled.
    ToggleBreakpoint { line: usize },
    /// Breakpoint popup, run to cursor, watches, evaluate, debug a test.
    Debug(super::debug_editor::DebugRequest),
    /// From the hover card: open a declaration (1-based line).
    OpenLocation { path: PathBuf, line: usize },
    /// From the hover card: ask the AI provider to explain the hovered word.
    ExplainHover,
    /// The run icon of a test or a test class in the gutter.
    RunTests { ids: Vec<String> },
    /// "AI" entries of the context menu: a chat slash command on the selection or the file,
    /// or (empty) add the selection to the next chat request.
    AskAi { command: &'static str },
    /// A Code Vision hint was clicked: its usages, implementations… (title, places).
    ShowLocations { title: String, targets: Arc<Vec<crate::core::codevision::Location>> },
    /// SQL file: run the selection (or the file) in the Database console.
    RunSql { sql: String },
    /// .http file: send the request of a line (0-based), from its run icon or Ctrl+Enter.
    SendRequest { line: usize },
    /// .proto file: a gRPC request for the rpc of a line (0-based), in an .http file.
    NewGrpcRequest { line: usize },
    /// Right click: ask the server for the fixes of the place (shown atop the menu).
    CodeActions { at: usize },
    /// Git entries of the context menu: the file's history, its blame.
    GitHistory,
    GitBlame,
    /// A changed-lines mark of the gutter was clicked (0-based line).
    GitMark { line: usize },
    /// One of those fixes was chosen.
    ApplyCodeAction { action: crate::core::lsp::CodeAction },
    /// One of those fixes is hovered: what it would change.
    PreviewCodeAction { action: crate::core::lsp::CodeAction },
    /// Items of the completion list shown: their type and documentation (`completionItem/resolve`).
    ResolveCompletion { id: u64, items: Vec<(usize, serde_json::Value)> },
    /// An item accepted before it was resolved: the edits it brings elsewhere (a `using`).
    ResolveAccepted { item: serde_json::Value },
    /// A web page: its live preview in the browser.
    OpenPreview,
    /// Ctrl + mouse wheel over the code: its font size a point larger (1) or smaller (-1).
    Zoom { step: i32 },
    /// The overloads of a method of the completion list: the parameter info of a call to it,
    /// asked on the text with the call written (`text`, `position` after its `(`).
    CompletionOverloads { id: u64, item: usize, text: String, position: LspPosition },
    /// "Refactor" entries of the context menu: Refactor This, Generate, hierarchies, cleanup.
    Analysis { command: Command },
    /// A typo of the context menu: replaced (`Some`), or its word added to a dictionary.
    Spelling { range: Range<usize>, replacement: Option<String>, solution: bool },
}

/// What a fix would change, shown beside the menu while it is hovered.
#[derive(Debug, Clone)]
pub enum CodePreview {
    Loading,
    /// The changed lines of this file, the other files touched (name, edits), and the action
    /// with its edit once resolved (applied as is when chosen).
    Ready { lines: Vec<crate::core::lsp::PreviewLine>, others: Vec<(String, usize)>, resolved: serde_json::Value },
    /// The fix runs a command of the server: nothing to show beforehand.
    Unavailable,
}

/// Fixes and refactorings offered at a place, for the context menu: `None` while the server
/// is asked.
#[derive(Debug, Clone)]
pub struct CodeActions {
    pub at: usize,
    pub version: u64,
    pub items: Option<Vec<crate::core::lsp::CodeAction>>,
    /// Previews by action title.
    pub previews: HashMap<String, CodePreview>,
}

/// The pointer resting on a word, waiting for the documentation delay.
#[derive(Clone)]
struct HoverProbe {
    word: Range<usize>,
    /// When the pointer last moved (the delay counts from there).
    since: f64,
    /// Something holds the card back (typing, a key, a menu, another window in front).
    held: bool,
    pos: Pos2,
    requested: bool,
    word_rect: Rect,
}

/// Documentation on hover (Settings > Editor): delay in milliseconds, 0 = off.
pub static HOVER_DELAY_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(600);

/// Code Vision above declarations (Settings > Editor).
pub static CODE_VISION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// A run icon of an .http request or a .proto rpc.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunMark {
    /// 0-based.
    pub line: usize,
    pub title: String,
    /// A .proto rpc (a new gRPC request), otherwise an .http request (send it).
    pub rpc: bool,
}

/// The minimap at the right of the code (Settings > Editor).
pub static MINIMAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// How opaque the minimap is, in percent: it lies over the code, which shows through it.
pub static MINIMAP_OPACITY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(DEFAULT_MINIMAP_OPACITY);
pub const DEFAULT_MINIMAP_OPACITY: u8 = 80;

/// Source name of the parser's syntax errors in data files.
pub(super) const LOCAL_SYNTAX: &str = "nextide-syntax";

/// Inlay hints (Settings > Features), as `inlay::InlayOptions` bits.
pub static INLAY_HINTS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(63);

/// A hint the server shows inside the code, drawn as a discreet chip: where (char index), its
/// label, the gaps around it, and whether the caret at that place stands after it (parameter
/// names) or before (types). A type hint can be clicked: `target` is where to ask for the type.
#[derive(Debug, Clone, PartialEq)]
pub struct Inlay {
    pub at: usize,
    pub text: String,
    pub caret_after: bool,
    pub pad_left: bool,
    pub pad_right: bool,
    pub target: Option<usize>,
}

/// An inlay hint of a line being drawn: its column in the line.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct LineHint {
    pub(super) column: usize,
    text: String,
    caret_after: bool,
    pad_left: bool,
    pad_right: bool,
    target: Option<usize>,
}

impl LineHint {
    /// Characters it takes in the line as drawn: the gaps around the chip, the chip's own
    /// margins, and the label.
    pub(super) fn len(&self) -> usize {
        self.text.chars().count() + 2 + usize::from(self.pad_left) + usize::from(self.pad_right)
    }
}

/// What follows an accepted completion (Settings > Features), as `completion::Options` bits.
pub static COMPLETION_SUFFIX: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(15);

impl Doc {
    /// The pointer still rests on the word starting at `start`, so a late answer of the
    /// language server may still be shown.
    pub fn hover_wanted(&self, start: usize) -> bool {
        self.hover_probe.as_ref().map(|p| p.requested && p.word.start == start).unwrap_or(false)
    }

    /// Where the caret was painted on screen in the last frame.
    pub fn caret_rect(&self) -> Option<Rect> {
        self.caret_screen
    }

    /// Closes the hover card, the completion list and the signature help.
    pub fn close_popups(&mut self) {
        self.hover = None;
        self.hover_probe = None;
        self.hover_rect = None;
        self.completion = None;
        self.signature = None;
    }

    /// Screen rectangle of the word the pointer rests on, when it starts at `start`.
    pub fn probe_rect(&self, start: usize) -> Option<Rect> {
        self.hover_probe.as_ref().filter(|p| p.word.start == start).map(|p| p.word_rect)
    }
}

/// Keyboard-focus id of the editor that shows `path`.
pub fn editor_id(path: &Path) -> Id {
    Id::unique(("nextide-editor", path))
}

/// An open document and its editor state.
pub struct Doc {
    pub path: PathBuf,
    pub name: String,
    /// `.editorconfig` settings of the file, and the indentation step they give.
    pub config: crate::core::editorconfig::EditorConfig,
    pub indent: String,
    /// The file starts with a byte order mark (kept on save).
    pub bom: bool,
    /// UTF-8 or UTF-16: the file is saved in the encoding it was read in.
    pub encoding: crate::core::textenc::Encoding,
    /// An image, sound or video shown in a preview instead of the text editor.
    pub media: Option<crate::core::media::MediaKind>,
    pub buffer: Buffer,
    pub sel: Selection,
    /// The other carets (multiple carets), sorted and apart from `sel`, with the column each
    /// keeps through vertical moves; see `editor_carets`.
    pub extra: Vec<Selection>,
    pub(super) extra_columns: Vec<Option<usize>>,
    /// The primary caret and buffer version the other carets were made for: a caret moved or
    /// a text changed elsewhere (a click, a jump, a single-caret command) leaves one caret.
    pub(super) carets_key: (Selection, u64),
    /// Running a command for one caret after the other: `edit` adds to the open undo step.
    pub(super) multi_edit: bool,
    /// Add next occurrence: whole words (started from a caret), for the carets of `carets_key`.
    pub(super) occurrence_word: Option<(bool, (Selection, u64))>,
    /// The carets before each one added (Ctrl+U / Alt+Shift+J removes the last added).
    pub(super) caret_history: Vec<((Selection, Vec<Selection>), (Selection, u64))>,
    /// Column selection: its corners (line, screen column) while the carets are that box.
    pub(super) box_corners: Option<((usize, usize), (usize, usize), (Selection, u64))>,
    /// Column selection mode (Edit menu, Alt+Shift+Insert): a plain drag makes a box.
    pub column_mode: bool,
    /// Folded regions, word wrap and the visual-row layout; see `editor_folding`.
    pub view: super::editor_folding::View,
    /// The pointer is dragging a column selection.
    pub(super) box_drag: bool,
    pub language: Language,
    pub read_only: bool,
    syntax: Option<Syntax>,
    syntax_version: u64,
    highlight_cache: Option<(u64, usize, usize, Arc<Vec<(Range<usize>, Token)>>)>,
    /// The same for the lines the minimap shows.
    minimap_cache: Option<(u64, usize, usize, Arc<Vec<(Range<usize>, Token)>>)>,
    /// Where the minimap asked the view to scroll to (pixels from the top), next frame.
    pub(super) scroll_to_y: Option<f32>,
    widest: (u64, usize),
    symbols: (u64, Arc<Vec<Symbol>>),
    /// Parameters and types of the symbols, for the structure view.
    symbol_details: (u64, Arc<Vec<String>>),
    pub(super) desired_column: Option<usize>,
    /// Scroll the caret into view on the next frame.
    pub reveal: bool,
    /// The first line on screen in the last frame (a Markdown preview scrolls with it).
    pub top_line: usize,
    pub request_focus: bool,
    /// The file on disk when the tab last matched it (time and size): another program's change
    /// is seen when they differ.
    pub disk_stamp: Option<(std::time::SystemTime, u64)>,
    /// The file is gone from the disk (said once).
    pub disk_missing: bool,

    /// Diagnostics per source as the server reported them, and resolved against the buffer.
    pub diagnostic_sources: HashMap<String, Vec<LspDiagnostic>>,
    pub diagnostics: Vec<DocDiagnostic>,
    /// Changes each time `diagnostics` do (the Problems window recomputes its list then).
    pub diagnostics_version: u64,
    /// Buffer version last pushed to the language server.
    pub synced_version: Option<u64>,
    pub last_edit_time: f64,
    pub diagnostics_pulled_version: Option<u64>,
    /// Buffer version the parser last checked for syntax errors (data files).
    pub syntax_checked: Option<u64>,
    /// Fixes offered where the context menu was opened.
    pub code_actions: Option<CodeActions>,
    /// Alt+Enter: the fixes and refactorings of the caret in a list, and the one selected.
    pub actions_popup: Option<usize>,
    /// A call being filled (Tab to the next argument), and one just opened by a completion.
    pub arguments: Option<ArgumentSession>,
    call_opened: Option<usize>,
    /// An item accepted before the server described it: asked for its other edits.
    resolve_after_accept: Option<serde_json::Value>,
    /// The overload chosen in the completion list for the call just opened: the parameter info
    /// starts on it.
    pub preferred_overload: Option<usize>,
    /// Inlay hints, sorted by place, for buffer version `inlay_version`; `inlay_requested` is
    /// the version asked for.
    pub inlay_hints: Vec<Inlay>,
    pub inlay_version: Option<u64>,
    pub inlay_requested: Option<u64>,

    pub completion: Option<Completion>,
    /// Start of the word for which completion was last requested while typing, so each
    /// word asks once instead of on every keystroke.
    pub completion_word: Option<usize>,
    /// The label of the completion item accepted last (read by the app for usage ranking).
    pub accepted: Option<String>,
    pub ghost: Option<Ghost>,
    /// Buffer version for which an inline suggestion was last requested.
    pub ghost_requested: Option<u64>,
    pub hover: Option<Hover>,
    pub signature: Option<SignatureHelp>,
    pub find: Option<Find>,
    /// Blocks of lines that differ from Git's HEAD (marks in the gutter).
    pub git_marks: Arc<Vec<crate::core::gitbridge::LineChange>>,
    /// 1-based lines with a breakpoint, and the line the debugger is stopped on.
    pub breakpoints: BTreeSet<usize>,
    /// 0-based lines with a bookmark (they follow the edits).
    pub bookmarks: BTreeSet<usize>,
    pub execution_line: Option<usize>,
    /// How each breakpoint is drawn, and the debugger's values shown after lines.
    pub breakpoint_marks: std::collections::BTreeMap<usize, super::debug_editor::Mark>,
    pub inline_values: Vec<super::debug_editor::InlineValue>,
    /// Tests and test classes of the file, with their last result (run icons in the gutter).
    pub test_marks: Vec<super::unittests::TestMark>,
    /// The requests of an .http file or the rpcs of a .proto file (run icons in the gutter),
    /// and the buffer version they were found in.
    run_marks: (u64, Arc<Vec<RunMark>>),
    /// Code Vision hints (usages, implementations…) and the buffer version they were
    /// computed for; `lenses_requested` is the version being computed.
    pub lenses: Arc<Vec<crate::core::codevision::Lens>>,
    pub lenses_version: Option<u64>,
    pub lenses_requested: Option<u64>,
    /// TODO comments and spelling mistakes (refactoring and analysis), drawn over the text.
    pub marks: Arc<Vec<super::analysis::TextMark>>,
    hover_probe: Option<HoverProbe>,
    /// The word last clicked: no documentation pops up on it until the pointer leaves it
    /// (the user is editing there, not reading).
    hover_suppressed: Option<Range<usize>>,
    /// Last key typed or caret moved from the keyboard: no popup while typing.
    last_key_time: f64,
    /// Screen rectangle of the hover card, and when the pointer left the hovered word.
    hover_rect: Option<Rect>,
    hover_left: Option<f64>,
    caret_moved_at: f64,
    caret_screen: Option<Rect>,
    /// Extend selection: each step (before, after, buffer version), so shrinking walks back.
    pub selection_steps: Vec<(Selection, Selection, u64)>,
    /// The usages of the symbol at the caret, and the place last asked for (version, word).
    pub usage_marks: Option<super::usage_highlight::UsageMarks>,
    pub usage_requested: Option<(u64, usize)>,
    /// A live template whose placeholders are being filled, and the test attribute of the
    /// file's project (`$TEST$`).
    pub template: Option<crate::core::livetemplates::Session>,
    pub test_attribute: Option<String>,
    /// The language server's semantic tokens (byte ranges, moved with the edits), the version
    /// they were computed for, the version asked (and when), and the spans of the lines on
    /// screen with them laid over the syntax colours.
    pub semantic_tokens: Arc<Vec<crate::core::semantic::Styled>>,
    pub semantic_version: Option<u64>,
    pub semantic_requested: Option<(u64, f64)>,
    pub semantic_generation: u64,
    styled_cache: Option<(u64, usize, usize, u64, Arc<Vec<crate::core::semantic::Styled>>)>,
}

impl Doc {
    pub fn open(path: &Path) -> Result<Self, String> {
        // Images, sounds and videos open in a preview, not as text.
        if let Some(kind) = crate::core::media::MediaKind::of(path) {
            let mut doc = Self::from_text(path, "");
            doc.media = Some(kind);
            doc.read_only = true;
            return Ok(doc);
        }
        // Binary files, and files too large to edit, open in the byte view.
        let binary = |path: &Path| {
            let mut doc = Self::from_text(path, "");
            doc.media = Some(crate::core::media::MediaKind::Binary);
            doc.read_only = true;
            doc
        };
        let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        if size > 64 * 1024 * 1024 {
            return Ok(binary(path));
        }
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // UTF-8, or UTF-16 (a log written by PowerShell, Notepad's "Unicode"): text.
        let Some(decoded) = crate::core::textenc::decode(&bytes) else { return Ok(binary(path)) };
        let mut doc = Self::from_text(path, &decoded.text);
        doc.bom = decoded.bom;
        doc.encoding = decoded.encoding;
        doc.disk_stamp = disk_stamp(path);
        Ok(doc)
    }

    pub fn from_text(path: &Path, text: &str) -> Self {
        let language = Language::from_path(path);
        let config = crate::core::editorconfig::for_file(path);
        let mut buffer = Buffer::from_text(text);
        // A file without line breaks yet takes the configured ending; others keep theirs
        // unless .editorconfig asks for one.
        if let Some(ending) = config.end_of_line {
            buffer.line_ending = ending;
        }
        Self {
            indent: config.indent_unit(),
            media: None,
            bom: matches!(config.charset.as_deref(), Some("utf-8-bom" | "utf-16le" | "utf-16be")),
            encoding: match config.charset.as_deref() {
                Some("utf-16le") => crate::core::textenc::Encoding::Utf16Le,
                Some("utf-16be") => crate::core::textenc::Encoding::Utf16Be,
                _ => crate::core::textenc::Encoding::Utf8,
            },
            config,
            path: path.to_path_buf(),
            name: path.file_name().and_then(|n| n.to_str()).unwrap_or("untitled").to_string(),
            buffer,
            sel: Selection::default(),
            extra: Vec::new(),
            extra_columns: Vec::new(),
            carets_key: (Selection::default(), 0),
            multi_edit: false,
            occurrence_word: None,
            caret_history: Vec::new(),
            box_corners: None,
            column_mode: false,
            view: Default::default(),
            box_drag: false,
            language,
            read_only: false,
            syntax: Syntax::new(language),
            syntax_version: u64::MAX,
            highlight_cache: None,
            minimap_cache: None,
            scroll_to_y: None,
            widest: (u64::MAX, 0),
            symbols: (u64::MAX, Arc::new(vec![])),
            symbol_details: (u64::MAX, Arc::new(vec![])),
            desired_column: None,
            reveal: false,
            top_line: 0,
            request_focus: true,
            disk_stamp: None,
            disk_missing: false,
            diagnostic_sources: HashMap::new(),
            diagnostics: vec![],
            diagnostics_version: 0,
            synced_version: None,
            last_edit_time: 0.0,
            diagnostics_pulled_version: None,
            syntax_checked: None,
            code_actions: None,
            actions_popup: None,
            arguments: None,
            call_opened: None,
            resolve_after_accept: None,
            preferred_overload: None,
            inlay_hints: Vec::new(),
            inlay_version: None,
            inlay_requested: None,
            completion: None,
            completion_word: None,
            accepted: None,
            ghost: None,
            ghost_requested: None,
            hover: None,
            signature: None,
            find: None,
            git_marks: Arc::new(Vec::new()),
            breakpoints: BTreeSet::new(),
            bookmarks: BTreeSet::new(),
            execution_line: None,
            breakpoint_marks: Default::default(),
            inline_values: Vec::new(),
            test_marks: Vec::new(),
            run_marks: (u64::MAX, Arc::new(Vec::new())),
            lenses: Arc::new(Vec::new()),
            lenses_version: None,
            lenses_requested: None,
            marks: Arc::new(Vec::new()),
            hover_probe: None,
            hover_suppressed: None,
            last_key_time: 0.0,
            hover_rect: None,
            hover_left: None,
            caret_moved_at: 0.0,
            caret_screen: None,
            selection_steps: Vec::new(),
            usage_marks: None,
            usage_requested: None,
            template: None,
            test_attribute: None,
            semantic_tokens: Arc::new(Vec::new()),
            semantic_version: None,
            semantic_requested: None,
            semantic_generation: 0,
            styled_cache: None,
        }
    }

    pub fn is_csharp(&self) -> bool {
        self.language == Language::CSharp
    }

    /// Whether `typed` (just inserted before the caret) opens a member list: `.` in code,
    /// `::` in Rust and C++, `->` in C and C++.
    pub fn member_trigger(&self, typed: char) -> Option<char> {
        let before = |offset: usize| self.sel.head.checked_sub(offset).and_then(|at| self.buffer.char(at));
        let code = !matches!(self.language, Language::Plain | Language::Xml | Language::Markdown) && !self.language.is_data();
        match typed {
            '.' if code => Some('.'),
            ':' if matches!(self.language, Language::Rust | Language::Cpp) && before(2) == Some(':') => Some(':'),
            '>' if matches!(self.language, Language::C | Language::Cpp) && before(2) == Some('-') => Some('>'),
            _ => None,
        }
    }

    /// Whether completion pops up while typing in this document.
    pub fn completes_while_typing(&self) -> bool {
        !matches!(self.language, Language::Plain | Language::Markdown)
            || matches!(self.path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("razor" | "cshtml"))
    }

    /// The word (identifier) being typed before the caret, and whether it follows a `.`.
    pub fn completion_prefix(&self) -> (String, bool) {
        let word = self.buffer.word_range(self.sel.head);
        let after_dot = word.start > 0 && self.buffer.char(word.start - 1) == Some('.');
        (self.buffer.slice(word.start..self.sel.head), after_dot)
    }

    pub fn save(&mut self) -> Result<(), String> {
        if self.media.is_some() {
            return Ok(()); // a preview: the file is never written
        }
        self.apply_save_rules();
        let text = self.buffer.text_for_save();
        let bytes = crate::core::textenc::encode(&text, self.encoding, self.bom);
        std::fs::write(&self.path, bytes).map_err(|e| trf("Could not save {0}: {1}", &[&self.name, &e.to_string()]))?;
        self.buffer.mark_saved();
        self.disk_stamp = disk_stamp(&self.path);
        self.disk_missing = false;
        Ok(())
    }

    /// `.editorconfig` on save: trailing blanks removed, a final newline added (one undo step).
    fn apply_save_rules(&mut self) {
        let trim = self.config.trim_trailing_whitespace == Some(true);
        let final_newline = self.config.insert_final_newline == Some(true);
        if (!trim && !final_newline) || self.read_only {
            return;
        }
        let text = self.buffer.text();
        let ranges = if trim { crate::core::editorconfig::trailing_whitespace(&text) } else { vec![] };
        let add_newline = final_newline && !text.is_empty() && !text.ends_with('\n');
        if ranges.is_empty() && !add_newline {
            return;
        }
        let caret = self.sel;
        self.buffer.begin(caret);
        if add_newline {
            let end = self.buffer.len_chars();
            self.buffer.replace(end..end, "\n");
        }
        let mut head = caret.head;
        let mut anchor = caret.anchor;
        for range in ranges {
            // Not the blanks the caret stands right after: typing continues there.
            if range.contains(&caret.head) || range.end == caret.head {
                continue;
            }
            let removed = range.len();
            self.buffer.replace(range.clone(), "");
            for position in [&mut head, &mut anchor] {
                if *position >= range.end {
                    *position -= removed;
                }
            }
        }
        let after = Selection { anchor, head };
        self.buffer.commit(after, false);
        self.sel = after;
    }

    pub fn caret_line_col(&self) -> (usize, usize) {
        self.buffer.line_col(self.sel.head)
    }

    /// Moves the caret to a 1-based line / 0-based column and scrolls there.
    pub fn goto(&mut self, line: usize, column: usize, length: usize) {
        let at = self.buffer.char_at(line.saturating_sub(1), column);
        self.sel = Selection { anchor: at, head: (at + length).min(self.buffer.len_chars()) };
        self.after_caret_move();
        self.request_focus = true;
    }

    pub fn goto_char_range(&mut self, range: Range<usize>) {
        self.sel = Selection { anchor: range.start, head: range.end.min(self.buffer.len_chars()) };
        self.after_caret_move();
        self.request_focus = true;
    }

    pub(super) fn after_caret_move(&mut self) {
        self.reveal = true;
        self.desired_column = None;
        self.hover = None;
    }

    /// The syntax tree of the text brought up to date, with the buffer (for the commands
    /// that walk the tree).
    pub fn syntax_tree(&mut self) -> (Option<&tree_sitter::Tree>, &Buffer) {
        self.ensure_syntax();
        (self.syntax.as_ref().and_then(|s| s.tree()), &self.buffer)
    }

    pub(super) fn ensure_syntax(&mut self) {
        if self.syntax_version == self.buffer.version {
            return;
        }
        let edits = self.buffer.take_syntax_edits();
        if !self.bookmarks.is_empty() {
            for edit in &edits {
                crate::core::bookmarks::follow_edit(&mut self.bookmarks, edit);
            }
        }
        for edit in &edits {
            self.follow_view_edit(edit);
        }
        if !self.semantic_tokens.is_empty() && !edits.is_empty() {
            let tokens = Arc::make_mut(&mut self.semantic_tokens);
            for edit in &edits {
                crate::core::semantic::follow_edit(tokens, edit);
            }
        }
        if let Some(syntax) = &mut self.syntax {
            for edit in &edits {
                syntax.edit(edit);
            }
            syntax.reparse(&self.buffer.rope);
        }
        self.syntax_version = self.buffer.version;
    }

    /// Re-indents a JSON document (two spaces, keys in their original order).
    pub fn format_json(&mut self) -> Result<(), String> {
        let text = self.buffer.text();
        let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| trf("The JSON could not be formatted: {0}", &[&e.to_string()]))?;
        let mut formatted = serde_json::to_string_pretty(&value).map_err(|e| e.to_string())?;
        if text.ends_with('\n') {
            formatted.push('\n');
        }
        if formatted != text {
            let (line, column) = self.buffer.line_col(self.sel.head);
            self.buffer.set_text(&formatted, self.sel);
            let caret = self.buffer.char_at(line, column);
            self.sel = Selection::caret(caret);
            self.reveal = true;
        }
        Ok(())
    }

    /// Reports the parser's syntax errors for data files (JSON, YAML, TOML), which have no
    /// language server: they show up as diagnostics like any other.
    pub fn check_syntax(&mut self) {
        // Markdown: links to files and headings that do not exist.
        if self.language == Language::Markdown {
            self.md_check_links();
            return;
        }
        if !self.language.is_data() {
            return;
        }
        self.ensure_syntax();
        let Some(syntax) = &self.syntax else { return };
        let rope = &self.buffer.rope;
        let to_char = |row: usize, column: usize| {
            let row = row.min(rope.len_lines().saturating_sub(1));
            rope.byte_to_char((rope.line_to_byte(row) + column).min(rope.len_bytes()))
        };
        let position = |row: usize, column: usize| {
            let (line, character) = self.buffer.to_lsp(to_char(row, column));
            LspPosition { line, character }
        };
        let items: Vec<LspDiagnostic> = syntax
            .syntax_errors(50)
            .into_iter()
            .map(|(row, column, end_row, end_column, message)| LspDiagnostic {
                range: LspRange { start: position(row, column), end: position(end_row, end_column) },
                severity: Severity::Error,
                code: self.language.label().to_string(),
                message,
            })
            .collect();
        self.diagnostic_sources.insert(LOCAL_SYNTAX.into(), items);
        self.resolve_diagnostics();
    }

    /// Declarations of the document, for the structure view and breadcrumbs.
    pub fn symbols(&mut self) -> Arc<Vec<Symbol>> {
        self.ensure_syntax();
        if self.symbols.0 != self.buffer.version {
            let list = self.syntax.as_ref().map(|s| s.symbols(&self.buffer.rope)).unwrap_or_default();
            self.symbols = (self.buffer.version, Arc::new(list));
        }
        self.symbols.1.clone()
    }

    /// What the structure view shows after each symbol's name (parameters, type), in the
    /// order of `symbols()`.
    pub fn symbol_details(&mut self) -> Arc<Vec<String>> {
        let symbols = self.symbols();
        if self.symbol_details.0 != self.buffer.version {
            let list = self.syntax.as_ref().map(|s| s.symbol_details(&self.buffer.rope, &symbols)).unwrap_or_default();
            self.symbol_details = (self.buffer.version, Arc::new(list));
        }
        self.symbol_details.1.clone()
    }

    /// Highlight spans of the lines the minimap shows (cached apart from the view's).
    fn minimap_highlights(&mut self, first: usize, last: usize) -> Arc<Vec<(Range<usize>, Token)>> {
        if let Some((version, f, l, spans)) = &self.minimap_cache {
            if *version == self.buffer.version && *f == first && *l == last {
                return spans.clone();
            }
        }
        self.ensure_syntax();
        let rope = &self.buffer.rope;
        let start = rope.line_to_byte(first.min(rope.len_lines()));
        let end = if last + 1 >= rope.len_lines() { rope.len_bytes() } else { rope.line_to_byte(last + 1) };
        let spans = Arc::new(self.syntax.as_ref().map(|s| s.highlights(rope, start..end)).unwrap_or_default());
        self.minimap_cache = Some((self.buffer.version, first, last, spans.clone()));
        spans
    }

    fn highlights(&mut self, first: usize, last: usize) -> Arc<Vec<(Range<usize>, Token)>> {
        self.ensure_syntax();
        if let Some((version, f, l, spans)) = &self.highlight_cache {
            if *version == self.buffer.version && *f == first && *l == last {
                return spans.clone();
            }
        }
        let rope = &self.buffer.rope;
        let start = rope.line_to_byte(first.min(rope.len_lines()));
        let end = if last + 1 >= rope.len_lines() { rope.len_bytes() } else { rope.line_to_byte(last + 1) };
        let spans = Arc::new(self.syntax.as_ref().map(|s| s.highlights(rope, start..end)).unwrap_or_default());
        self.highlight_cache = Some((self.buffer.version, first, last, spans.clone()));
        spans
    }

    /// The highlight spans of lines `first..=last` with the semantic tokens laid over them
    /// (static members in italics).
    fn styled_highlights(&mut self, first: usize, last: usize) -> Arc<Vec<crate::core::semantic::Styled>> {
        let spans = self.highlights(first, last);
        let semantic = super::semantic_tokens::SEMANTIC_COLORING.load(std::sync::atomic::Ordering::Relaxed) && !self.semantic_tokens.is_empty();
        let key = (self.buffer.version, first, last, if semantic { self.semantic_generation } else { u64::MAX });
        if let Some((version, f, l, generation, styled)) = &self.styled_cache {
            if (*version, *f, *l, *generation) == key {
                return styled.clone();
            }
        }
        let styled: Vec<crate::core::semantic::Styled> = if semantic {
            let rope = &self.buffer.rope;
            let start = rope.line_to_byte(first.min(rope.len_lines()));
            let end = if last + 1 >= rope.len_lines() { rope.len_bytes() } else { rope.line_to_byte(last + 1) };
            let from = self.semantic_tokens.partition_point(|(r, _, _)| r.end <= start);
            let to = self.semantic_tokens.partition_point(|(r, _, _)| r.start < end);
            crate::core::semantic::overlay(&spans, &self.semantic_tokens[from..to.max(from)])
        } else {
            spans.iter().map(|(r, t)| (r.clone(), *t, false)).collect()
        };
        let styled = Arc::new(styled);
        self.styled_cache = Some((key.0, key.1, key.2, key.3, styled.clone()));
        styled
    }

    /// Header rows of the blocks enclosing the top of the viewport, to pin above the code.
    /// `top` is the first visible line; at most `max` rows are returned.
    pub fn sticky_lines(&mut self, top: usize, max: usize) -> Vec<usize> {
        self.ensure_syntax();
        let Some(syntax) = &self.syntax else { return vec![] };
        let mut rows: Vec<usize> = Vec::new();
        // Each pinned row hides one more line of code: look again from the first line still
        // visible under the pinned rows, until the set is stable.
        for _ in 0..4 {
            let probe = top + rows.len();
            let found: Vec<usize> = syntax
                .scopes_at(&self.buffer.rope, probe)
                .into_iter()
                .enumerate()
                .filter(|(index, (header, end))| *header < top + index && *end > top + index)
                .map(|(_, (header, _))| header)
                .take(max)
                .collect();
            if found == rows {
                break;
            }
            rows = found;
        }
        rows
    }

    /// The highlight class of the character at `at` (the innermost span), if any.
    pub fn token_at(&mut self, at: usize) -> Option<Token> {
        let rope = &self.buffer.rope;
        if at >= rope.len_chars() {
            return None;
        }
        let (line, byte) = (rope.char_to_line(at), rope.char_to_byte(at));
        self.line_highlights(line).into_iter().filter(|(range, _)| range.start <= byte && byte < range.end).min_by_key(|(range, _)| range.len()).map(|(_, token)| token)
    }

    /// Highlight spans of one line (byte ranges into the rope).
    fn line_highlights(&mut self, line: usize) -> Vec<(Range<usize>, Token)> {
        self.ensure_syntax();
        let rope = &self.buffer.rope;
        if line >= rope.len_lines() {
            return vec![];
        }
        let start = rope.line_to_byte(line);
        let end = if line + 1 >= rope.len_lines() { rope.len_bytes() } else { rope.line_to_byte(line + 1) };
        self.syntax.as_ref().map(|s| s.highlights(rope, start..end)).unwrap_or_default()
    }

    /// The run icons of an .http file's requests or a .proto file's rpcs.
    pub fn run_marks(&mut self) -> Arc<Vec<RunMark>> {
        if !matches!(self.language, Language::Http | Language::Proto | Language::CSharp) {
            return Arc::new(Vec::new());
        }
        if self.run_marks.0 != self.buffer.version {
            let text = self.buffer.text();
            let marks: Vec<RunMark> = if self.language == Language::Http {
                crate::core::httpfile::parse(&text).requests.iter().map(|r| RunMark { line: r.line, title: r.title(), rpc: false }).collect()
            } else if self.language == Language::CSharp {
                super::endpoints::run_marks(&text, &self.path)
            } else {
                crate::core::proto::outline(&text).methods.iter().map(|(service, method, _, line)| RunMark { line: *line, title: format!("{service}.{method}"), rpc: true }).collect()
            };
            self.run_marks = (self.buffer.version, Arc::new(marks));
        }
        self.run_marks.1.clone()
    }

    fn widest_line(&mut self) -> usize {
        if self.widest.0 != self.buffer.version {
            let widest = self.buffer.rope.lines().map(|l| l.len_chars()).max().unwrap_or(0);
            self.widest = (self.buffer.version, widest);
        }
        self.widest.1
    }

    /// Converts server diagnostics to char ranges of the current text.
    pub fn resolve_diagnostics(&mut self) {
        let mut all: Vec<DocDiagnostic> = Vec::new();
        // Once a language server reports on the file (the JSON server), the parser's own
        // syntax errors would only repeat its messages.
        let served = self.diagnostic_sources.keys().any(|k| k != LOCAL_SYNTAX);
        for item in self.diagnostic_sources.iter().filter(|(k, _)| !(served && k.as_str() == LOCAL_SYNTAX)).flat_map(|(_, v)| v) {
            if item.severity == Severity::Hint {
                continue;
            }
            let start = self.buffer.from_lsp(item.range.start.line, item.range.start.character);
            let mut end = self.buffer.from_lsp(item.range.end.line, item.range.end.character).max(start);
            if end == start {
                end = self.buffer.word_range(start).end.max(start + 1).min(self.buffer.len_chars().max(start));
            }
            let (line, column) = self.buffer.line_col(start);
            let diagnostic = DocDiagnostic { range: start..end, severity: item.severity, code: item.code.clone(), message: item.message.clone(), line: line + 1, column: column + 1 };
            if !all.contains(&diagnostic) {
                all.push(diagnostic);
            }
        }
        all.sort_by(|a, b| a.severity.cmp(&b.severity).then(a.range.start.cmp(&b.range.start)));
        self.diagnostics = all;
        self.diagnostics_version += 1;
    }

    // ------------------------------------------------------------- edit commands

    pub(super) fn edit(&mut self, typing: bool, change: impl FnOnce(&mut Buffer, Selection) -> Selection) {
        if self.read_only {
            return;
        }
        // One caret of several: the edit joins the step `each_caret` opened.
        if self.multi_edit {
            let after = change(&mut self.buffer, self.sel);
            self.sel = after;
            self.after_caret_move();
            return;
        }
        let before = self.sel;
        self.buffer.begin(before);
        let after = change(&mut self.buffer, before);
        self.buffer.commit(after, typing);
        self.sel = after;
        self.after_caret_move();
    }

    pub fn insert(&mut self, text: &str, typing: bool) {
        let text = text.to_string();
        self.edit(typing, |buffer, sel| {
            let range = sel.range();
            buffer.replace(range.clone(), &text);
            Selection::caret(range.start + text.replace("\r\n", "\n").chars().count())
        });
    }

    pub(super) fn type_char(&mut self, text: &str) {
        self.type_char_raw(text);
        if !self.read_only && self.sel.is_empty() {
            if let Some(c) = text.chars().next().filter(|_| text.chars().count() == 1) {
                self.doc_comment_after(c);
            }
        }
    }

    /// The lines of the buffer from `from` (at most `count`).
    fn lines_from(&self, from: usize, count: usize) -> Vec<String> {
        (from..(from + count).min(self.buffer.line_count())).map(|l| self.buffer.line(l)).collect()
    }

    /// Documentation comments prepared as in Rider, after typing their last character:
    /// `///` (C#), `""""` (Python), `//` above a Go declaration.
    fn doc_comment_after(&mut self, c: char) {
        use crate::core::doccomment;
        let caret = self.sel.head;
        let (line, column) = self.buffer.line_col(caret);
        let text = self.buffer.line(line);
        let before: String = text.chars().take(column).collect();
        let after: String = text.chars().skip(column).collect();
        let indent: String = before.chars().take_while(|c| c.is_whitespace()).collect();
        let typed = before.trim_start();
        let below = self.lines_from(line + 1, 8);
        let above = line.checked_sub(1).map(|l| self.buffer.line(l));
        let template: Option<(String, usize, usize)> = match (self.language, c) {
            (Language::CSharp, '/') if typed == "///" && after.trim().is_empty() => doccomment::csharp(&indent, &below, above.as_deref()).map(|t| (t.text, t.caret, after.chars().count())),
            (Language::Go, '/') if typed == "//" && after.trim().is_empty() && !above.as_deref().is_some_and(|a| a.trim_start().starts_with("//")) => doccomment::go(&below).map(|t| {
                let caret = t.chars().count();
                (t, caret, after.chars().count())
            }),
            (Language::Python, '"') if typed == "\"\"\"" && (after.is_empty() || after == "\"") => {
                let above_lines = self.lines_from(line.saturating_sub(6), line.min(6));
                doccomment::python(&indent, &above_lines).map(|t| (t.text, t.caret, after.chars().count()))
            }
            _ => None,
        };
        let Some((insert, caret_in, remove_after)) = template else { return };
        self.edit(false, |buffer, _| {
            buffer.replace(caret..caret + remove_after, &insert);
            Selection::caret(caret + caret_in)
        });
    }

    fn type_char_raw(&mut self, text: &str) {
        let mut chars = text.chars();
        let (Some(c), None) = (chars.next(), chars.next()) else {
            self.insert(text, true);
            return;
        };
        let next = self.buffer.char(self.sel.head);
        let closing = match c {
            '(' => Some(')'),
            '[' => Some(']'),
            '{' => Some('}'),
            '"' => Some('"'),
            _ => None,
        };
        // Typing a closing character that is already there just steps over it.
        if self.sel.is_empty() && matches!(c, ')' | ']' | '}' | '"') && next == Some(c) {
            self.sel = Selection::caret(self.sel.head + 1);
            self.after_caret_move();
            return;
        }
        let pair_here = next.map(|n| n.is_whitespace() || matches!(n, ')' | ']' | '}' | ';' | ',')).unwrap_or(true);
        match closing {
            Some(close) if self.sel.is_empty() && pair_here && !matches!(self.language, Language::Plain | Language::Markdown) => {
                self.edit(true, |buffer, sel| {
                    buffer.replace(sel.head..sel.head, &format!("{c}{close}"));
                    Selection::caret(sel.head + 1)
                });
            }
            _ => self.insert(text, true),
        }
    }

    pub(super) fn newline(&mut self) {
        // Markdown: lists and quotes continue, an empty item ends them.
        if self.language == Language::Markdown && self.md_enter() {
            return;
        }
        let (line, column) = self.buffer.line_col(self.sel.range().start);
        let indent = self.buffer.indent_of(line);
        let unit = self.indent.clone();
        // Documentation comments: Enter after `/**` prepares the block; inside `///` or a
        // `/** … */` block the next line continues it, as in Rider.
        if self.sel.is_empty() {
            let text = self.buffer.line(line);
            let before: String = text.chars().take(column).collect();
            let after: String = text.chars().skip(column).collect();
            let trimmed = before.trim_start();
            let caret = self.sel.head;
            let block_language = matches!(self.language, Language::JavaScript | Language::TypeScript | Language::Tsx | Language::C | Language::Cpp | Language::CSharp | Language::Go | Language::Rust);
            if trimmed == "/**" && (after.trim().is_empty() || after.trim() == "*/") && block_language {
                let below = self.lines_from(line + 1, 8);
                let template = crate::core::doccomment::block(self.language, &indent, &below);
                let remove = after.chars().count();
                self.edit(false, |buffer, _| {
                    buffer.replace(caret..caret + remove, &template.text);
                    Selection::caret(caret + template.caret)
                });
                return;
            }
            let continuation = if (trimmed.starts_with("///") || trimmed.starts_with("//!")) && matches!(self.language, Language::CSharp | Language::Rust) {
                Some(format!("\n{indent}{} ", &trimmed[..3]))
            } else if block_language && (trimmed.starts_with("/**") || (trimmed.starts_with('*') && !trimmed.starts_with("*/"))) && !before.contains("*/") {
                let star_indent = if trimmed.starts_with("/**") { format!("{indent} ") } else { indent.clone() };
                Some(format!("\n{star_indent}* "))
            } else {
                None
            };
            if let Some(text) = continuation {
                self.edit(false, |buffer, _| {
                    buffer.replace(caret..caret, &text);
                    Selection::caret(caret + text.chars().count())
                });
                return;
            }
        }
        let before = self.sel.range().start.checked_sub(1).and_then(|i| self.buffer.char(i));
        let after = self.buffer.char(self.sel.range().end);
        self.edit(false, |buffer, sel| {
            let range = sel.range();
            if before == Some('{') && after == Some('}') {
                let text = format!("\n{indent}{unit}\n{indent}");
                buffer.replace(range.clone(), &text);
                Selection::caret(range.start + 1 + indent.chars().count() + unit.chars().count())
            } else {
                let extra = if before == Some('{') { unit.as_str() } else { "" };
                let text = format!("\n{indent}{extra}");
                buffer.replace(range.clone(), &text);
                Selection::caret(range.start + text.chars().count())
            }
        });
    }

    pub(super) fn backspace(&mut self, word: bool) {
        let width = if self.indent == "\t" { 1 } else { self.indent.len().max(1) };
        self.edit(!word, |buffer, sel| {
            let range = if !sel.is_empty() {
                sel.range()
            } else if word {
                buffer.word_left(sel.head)..sel.head
            } else if sel.head == 0 {
                return sel;
            } else {
                // Remove a whole indent step inside leading whitespace, and both halves of an empty pair.
                let (line, column) = buffer.line_col(sel.head);
                let start = buffer.line_start(line);
                let leading = buffer.slice(start..sel.head);
                let pair = matches!((buffer.char(sel.head - 1), buffer.char(sel.head)), (Some('('), Some(')')) | (Some('['), Some(']')) | (Some('{'), Some('}')) | (Some('"'), Some('"')));
                if column > 0 && leading.chars().all(|c| c == ' ') {
                    let remove = if column % width == 0 { width } else { column % width };
                    sel.head - remove..sel.head
                } else if pair {
                    sel.head - 1..sel.head + 1
                } else {
                    sel.head - 1..sel.head
                }
            };
            buffer.replace(range.clone(), "");
            Selection::caret(range.start)
        });
    }

    pub(super) fn delete_forward(&mut self, word: bool) {
        self.edit(false, |buffer, sel| {
            let range = if !sel.is_empty() {
                sel.range()
            } else if word {
                sel.head..buffer.word_right(sel.head)
            } else {
                sel.head..(sel.head + 1).min(buffer.len_chars())
            };
            buffer.replace(range.clone(), "");
            Selection::caret(range.start)
        });
    }

    pub(super) fn selected_lines(&self) -> (usize, usize) {
        let range = self.sel.range();
        let first = self.buffer.line_col(range.start).0;
        let (mut last, last_col) = self.buffer.line_col(range.end);
        if last > first && last_col == 0 {
            last -= 1; // a selection ending at the start of a line does not include that line
        }
        (first, last)
    }

    pub(super) fn indent_lines(&mut self, outdent: bool) {
        let (first, last) = self.selected_lines();
        let unit = self.indent.clone();
        let width = unit.chars().count();
        self.edit(false, |buffer, sel| {
            let mut anchor = sel.anchor as isize;
            let mut head = sel.head as isize;
            for line in (first..=last).rev() {
                let start = buffer.line_start(line);
                let delta: isize = if outdent {
                    let remove = if buffer.line(line).starts_with('\t') { 1 } else { buffer.line(line).chars().take(width).take_while(|c| *c == ' ').count() };
                    buffer.replace(start..start + remove, "");
                    -(remove as isize)
                } else if buffer.line_len(line) == 0 {
                    0
                } else {
                    buffer.replace(start..start, &unit);
                    width as isize
                };
                for position in [&mut anchor, &mut head] {
                    if *position as usize > start || (!outdent && *position as usize == start && !sel.is_empty() && line != first) {
                        *position = (*position + delta).max(start as isize);
                    }
                }
            }
            Selection { anchor: anchor.max(0) as usize, head: head.max(0) as usize }
        });
    }

    pub(super) fn toggle_comment(&mut self) {
        let Some(marker) = self.language.line_comment() else { return };
        let (first, last) = self.selected_lines();
        let lines: Vec<String> = (first..=last).map(|l| self.buffer.line(l)).collect();
        let all_commented = lines.iter().filter(|l| !l.trim().is_empty()).all(|l| l.trim_start().starts_with(marker));
        let column = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.chars().take_while(|c| c.is_whitespace()).count()).min().unwrap_or(0);
        self.edit(false, |buffer, sel| {
            let mut anchor = sel.anchor as isize;
            let mut head = sel.head as isize;
            for line in (first..=last).rev() {
                let text = buffer.line(line);
                if text.trim().is_empty() {
                    continue;
                }
                let start = buffer.line_start(line);
                let (at, delta): (usize, isize) = if all_commented {
                    let offset = text.chars().take_while(|c| c.is_whitespace()).count();
                    let with_space = text.trim_start().starts_with(&format!("{marker} "));
                    let remove = marker.len() + usize::from(with_space);
                    buffer.replace(start + offset..start + offset + remove, "");
                    (start + offset, -(remove as isize))
                } else {
                    buffer.replace(start + column..start + column, &format!("{marker} "));
                    (start + column, marker.len() as isize + 1)
                };
                for position in [&mut anchor, &mut head] {
                    if *position as usize > at {
                        *position = (*position + delta).max(at as isize);
                    }
                }
            }
            Selection { anchor: anchor.max(0) as usize, head: head.max(0) as usize }
        });
    }

    pub(super) fn duplicate_line(&mut self) {
        let (first, last) = self.selected_lines();
        self.edit(false, |buffer, sel| {
            let start = buffer.line_start(first);
            let end = buffer.line_start(last) + buffer.line_len(last);
            let text = buffer.slice(start..end);
            buffer.replace(end..end, &format!("\n{text}"));
            let shift = text.chars().count() + 1;
            Selection { anchor: sel.anchor + shift, head: sel.head + shift }
        });
    }

    pub(super) fn delete_line(&mut self) {
        let (first, last) = self.selected_lines();
        self.edit(false, |buffer, _| {
            let start = buffer.line_start(first);
            let end = if last + 1 < buffer.line_count() { buffer.line_start(last + 1) } else { buffer.len_chars() };
            let start = if last + 1 >= buffer.line_count() && start > 0 { start - 1 } else { start };
            buffer.replace(start..end, "");
            Selection::caret(buffer.line_start(first.min(buffer.line_count().saturating_sub(1))))
        });
    }

    pub(super) fn move_lines(&mut self, down: bool) {
        let (first, last) = self.selected_lines();
        if (!down && first == 0) || (down && last + 1 >= self.buffer.line_count()) {
            return;
        }
        self.edit(false, |buffer, sel| {
            if down {
                let next = buffer.line(last + 1);
                let next_start = buffer.line_start(last + 1);
                buffer.replace(next_start - 1..next_start + next.chars().count(), "");
                let start = buffer.line_start(first);
                buffer.replace(start..start, &format!("{next}\n"));
                let shift = next.chars().count() + 1;
                Selection { anchor: sel.anchor + shift, head: sel.head + shift }
            } else {
                let previous = buffer.line(first - 1);
                let previous_start = buffer.line_start(first - 1);
                let shift = previous.chars().count() + 1;
                buffer.replace(previous_start..previous_start + shift, "");
                let end = buffer.line_start(last - 1) + buffer.line_len(last - 1);
                buffer.replace(end..end, &format!("\n{previous}"));
                Selection { anchor: sel.anchor - shift, head: sel.head - shift }
            }
        });
    }

    pub fn undo(&mut self) {
        if let Some((selection, extra)) = self.buffer.undo_multi() {
            self.restore_carets(selection, extra);
            self.after_caret_move();
        }
    }

    pub fn redo(&mut self) {
        if let Some((selection, extra)) = self.buffer.redo_multi() {
            self.restore_carets(selection, extra);
            self.after_caret_move();
        }
    }

    /// Runs an editor command coming from the keymap or a menu. Commands that need the
    /// language server or the debugger are returned as actions for the application.
    pub fn command(&mut self, command: Command) -> Option<EditorAction> {
        use super::editor_carets::BlockFollow;
        self.sync_carets();
        let head = self.sel.head;
        match command {
            Command::Undo => self.undo(),
            Command::Redo => self.redo(),
            Command::SelectAll => {
                self.collapse_carets();
                self.sel = Selection { anchor: 0, head: self.buffer.len_chars() };
            }
            Command::ExtendSelection => self.extend_selection(),
            Command::ShrinkSelection => self.shrink_selection(),
            Command::AddCaretAbove => self.add_caret_vertical(false),
            Command::AddCaretBelow => self.add_caret_vertical(true),
            Command::AddNextOccurrence => self.add_next_occurrence(),
            Command::SkipOccurrence => self.skip_occurrence(),
            Command::RemoveLastCaret => self.remove_last_caret(),
            Command::SelectAllOccurrences => self.select_all_occurrences(),
            Command::ColumnSelectUp => self.column_select(-1, 0),
            Command::ColumnSelectDown => self.column_select(1, 0),
            Command::ColumnSelectLeft => self.column_select(0, -1),
            Command::ColumnSelectRight => self.column_select(0, 1),
            Command::ColumnSelectionMode => self.column_mode = !self.column_mode,
            Command::FoldAtCaret => self.fold_at_caret(),
            Command::UnfoldAtCaret => self.unfold_at_caret(),
            Command::ToggleFold => self.toggle_fold_at_caret(),
            Command::FoldAll => self.fold_all(),
            Command::UnfoldAll => self.unfold_all(),
            Command::ToggleWordWrap => self.toggle_wrap(),
            Command::DuplicateLine => self.each_line_block(BlockFollow::Selection, |doc| doc.duplicate_line()),
            Command::DeleteLine => self.each_line_block(BlockFollow::Collapse, |doc| doc.delete_line()),
            Command::ToggleComment => self.each_line_block(BlockFollow::Edits, |doc| doc.toggle_comment()),
            // Alt+Up / Alt+Down go through the overloads while the completion list is open.
            Command::MoveLineUp if self.completion.is_some() => return self.step_completion_overload(false),
            Command::MoveLineDown if self.completion.is_some() => return self.step_completion_overload(true),
            Command::MoveLineUp => self.each_line_block(BlockFollow::Selection, |doc| doc.move_lines(false)),
            Command::MoveLineDown => self.each_line_block(BlockFollow::Selection, |doc| doc.move_lines(true)),
            Command::Find => super::editor_replace::open(self, false),
            Command::Replace => super::editor_replace::open(self, true),
            Command::FindNext => find_step(self, true),
            Command::FindPrevious => find_step(self, false),
            Command::Complete => return Some(EditorAction::Complete { trigger: None }),
            Command::ParameterInfo => return Some(EditorAction::SignatureHelp),
            Command::ShowActions => {
                self.completion = None;
                self.code_actions = Some(CodeActions { at: head, version: self.buffer.version, items: None, previews: HashMap::new() });
                self.actions_popup = Some(0);
                return Some(EditorAction::CodeActions { at: head });
            }
            Command::QuickDocumentation => return Some(EditorAction::Hover { at: head, pinned: true }),
            Command::Format => return Some(EditorAction::Format),
            Command::GoToDefinition => return Some(EditorAction::GotoDefinition { at: head }),
            Command::FindUsages => return Some(EditorAction::FindReferences { at: head }),
            Command::Rename => return Some(EditorAction::Rename { at: head }),
            Command::ToggleBreakpoint => return Some(EditorAction::ToggleBreakpoint { line: self.buffer.line_col(head).0 + 1 }),
            Command::ToggleBookmark if self.media.is_none() => {
                let line = self.buffer.line_col(head).0;
                if !self.bookmarks.remove(&line) {
                    self.bookmarks.insert(line);
                }
            }
            _ => {}
        }
        None
    }

    pub(super) fn move_to(&mut self, at: usize, select: bool, keep_column: bool) {
        let at = at.min(self.buffer.len_chars());
        let column = self.desired_column;
        self.sel = if select { Selection { anchor: self.sel.anchor, head: at } } else { Selection::caret(at) };
        self.after_caret_move();
        if keep_column {
            self.desired_column = column;
        }
    }

    /// Up / Down by visual rows: folded lines are skipped, a wrapped line is gone through
    /// row by row. The screen column is kept (`desired_column`, from the row's start).
    pub(super) fn move_vertical(&mut self, delta: isize, select: bool) {
        use crate::core::carets::{column_at_visual, visual_column};
        let rows = self.current_rows();
        let (line, column) = self.buffer.line_col(self.sel.head);
        let text = self.buffer.line(line);
        let wrapped = self.wrapped(line);
        let row = wrapped.row_of(column);
        let row_start = wrapped.row_range(row, text.chars().count()).start;
        let screen = visual_column(&text, column) - visual_column(&text, row_start) + if row > 0 { wrapped.indent } else { 0 };
        let desired = *self.desired_column.get_or_insert(screen);
        let target = (rows.rows_before(line) as isize + row as isize + delta).clamp(0, rows.total_rows().max(1) as isize - 1) as usize;
        let (target_line, target_row) = rows.line_of_row(target);
        let target_text = self.buffer.line(target_line);
        let target_wrapped = self.wrapped(target_line);
        let length = target_text.chars().count();
        let range = target_wrapped.row_range(target_row, length);
        let in_row = desired.saturating_sub(if target_row > 0 { target_wrapped.indent } else { 0 });
        let part: String = target_text.chars().skip(range.start).take(range.len()).collect();
        let mut column = range.start + column_at_visual(&part, in_row);
        // The end of a row that is not the line's last stays on that row.
        if range.end < length && column >= range.end && range.end > range.start {
            column = range.end - 1;
        }
        let at = self.buffer.char_at(target_line, column);
        self.move_to(at, select, true);
    }

    pub(super) fn selected_text(&self) -> String {
        self.buffer.slice(self.sel.range())
    }

    // ----------------------------------------------------------------- completion

    /// Installs the items the server returned for a completion request made at `requested_at`.
    pub fn set_completion(&mut self, items: Vec<CompletionItem>) {
        self.set_completion_ranked(items, HashMap::new(), false, None);
    }

    /// Installs a completion list. With `smart`, items are ordered by match quality plus
    /// `boosts` (usage, proximity, context) and the provider's own order; `ai_pick` is moved
    /// to the top when it matches what is typed.
    pub fn set_completion_ranked(&mut self, items: Vec<CompletionItem>, boosts: HashMap<String, i32>, smart: bool, ai_pick: Option<String>) {
        // Live templates join the list, except after a member access.
        let mut items = items;
        let word_start = self.buffer.word_range(self.sel.head).start;
        if !(word_start > 0 && matches!(self.buffer.char(word_start - 1), Some('.' | ':' | '>'))) {
            items.extend(super::editor_templates::completion_items(self.language));
        }
        if items.is_empty() {
            self.completion = None;
            return;
        }
        let start = self.buffer.word_range(self.sel.head).start;
        let mut order: Vec<usize> = (0..items.len()).collect();
        order.sort_by(|a, b| items[*a].sort_text.cmp(&items[*b].sort_text));
        let mut server_rank = vec![0u16; items.len()];
        for (rank, index) in order.into_iter().enumerate() {
            server_rank[index] = rank.min(u16::MAX as usize) as u16;
        }
        let id = COMPLETION_LISTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut completion = Completion { start, items, filtered: vec![], selected: 0, scroll: 0, smart, boosts, server_rank, ai_pick, id, resolved: HashMap::new(), requested: Default::default(), note: None, overloads: HashMap::new(), overloads_requested: Default::default(), overload: (usize::MAX, 0) };
        self.refilter(&mut completion);
        self.completion = (!completion.filtered.is_empty()).then_some(completion);
    }

    /// Re-ranks the open list after the AI predicted what comes next.
    pub fn set_ai_pick(&mut self, label: Option<String>) {
        let Some(mut completion) = self.completion.take() else { return };
        if completion.ai_pick != label {
            completion.ai_pick = label;
            self.refilter(&mut completion);
        }
        self.completion = Some(completion);
    }

    fn refilter(&self, completion: &mut Completion) {
        if completion.smart {
            self.refilter_smart(completion);
            return;
        }
        let prefix = self.buffer.slice(completion.start..self.sel.head).to_lowercase();
        let mut scored: Vec<(u8, &str, usize)> = completion
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let candidate = item.filter_text.to_lowercase();
                let rank = if prefix.is_empty() {
                    2
                } else if item.filter_text.starts_with(&self.buffer.slice(completion.start..self.sel.head)) {
                    0
                } else if candidate.starts_with(&prefix) {
                    1
                } else if candidate.contains(&prefix) {
                    3
                } else if is_subsequence(&prefix, &candidate) {
                    4
                } else {
                    return None;
                };
                Some((rank, item.sort_text.as_str(), index))
            })
            .collect();
        scored.sort();
        completion.filtered = scored.into_iter().map(|s| s.2).collect();
        let preselected = completion.filtered.iter().position(|i| completion.items[*i].preselect);
        completion.selected = if prefix.is_empty() { preselected.unwrap_or(0) } else { 0 };
        completion.scroll = completion.selected.saturating_sub(COMPLETION_ROWS - 1);
    }

    fn refilter_smart(&self, completion: &mut Completion) {
        let typed = self.buffer.slice(completion.start..self.sel.head);
        let mut scored: Vec<(i32, usize)> = completion
            .items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let quality = if typed.is_empty() { 0 } else { crate::core::index::match_score(&typed, &item.filter_text)? };
                // One or two letters scattered inside a name are noise: require a word start.
                if typed.chars().count() <= 2 && quality > 0 && quality < 5_400 {
                    return None;
                }
                let server = 300 - (completion.server_rank[index] as i32).min(300);
                let boost = completion.boosts.get(&item.label).copied().unwrap_or(0);
                let ai = if completion.ai_pick.as_deref() == Some(item.label.as_str()) { 2_500 } else { 0 };
                let preselect = if item.preselect && typed.is_empty() { 400 } else { 0 };
                let template = super::editor_templates::ranking_bonus(item, &typed);
                Some((quality + server + boost + ai + preselect + template, index))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| completion.server_rank[a.1].cmp(&completion.server_rank[b.1])));
        completion.filtered = scored.into_iter().map(|s| s.1).collect();
        completion.selected = 0;
        completion.scroll = 0;
    }

    /// Whether the ghost suggestion applies to the current caret and text.
    pub fn ghost_visible(&self) -> bool {
        self.ghost.as_ref().map(|g| g.at == self.sel.head && g.version == self.buffer.version && self.sel.is_empty() && !g.text.is_empty()).unwrap_or(false)
    }

    /// Inserts the ghost suggestion (Tab).
    pub fn accept_ghost(&mut self) -> bool {
        if !self.ghost_visible() {
            return false;
        }
        let text = self.ghost.take().map(|g| g.text).unwrap_or_default();
        self.insert(&text, false);
        true
    }

    fn update_completion_filter(&mut self) {
        let Some(mut completion) = self.completion.take() else { return };
        let caret = self.sel.head;
        let still_in_word = caret >= completion.start && self.buffer.slice(completion.start..caret).chars().all(Buffer::is_word_char);
        if still_in_word {
            self.refilter(&mut completion);
            if !completion.filtered.is_empty() {
                self.completion = Some(completion);
            }
        }
    }

    pub(super) fn accept_completion(&mut self) {
        let Some(completion) = self.completion.take() else { return };
        let Some(&chosen) = completion.filtered.get(completion.selected) else { return };
        let item = completion.items[chosen].clone();
        let resolved = completion.resolved.get(&chosen).cloned();
        // The overloads came from the parameter info itself: the same order.
        self.preferred_overload = (completion.overload.0 == chosen && completion.overloads.get(&chosen).is_some_and(|o| !o.is_empty())).then_some(completion.overload.1);
        let caret = self.sel.head;
        let start = match item.range {
            Some(range) => self.buffer.from_lsp(range.start.line, range.start.character).min(completion.start),
            None => completion.start,
        };
        let end = self.buffer.word_range(caret).end.max(caret);
        // A live template: expanded, its placeholders to fill.
        if let Some(abbreviation) = super::editor_templates::template_of(&item) {
            if let Some(template) = super::editor_templates::templates_for(self.language).into_iter().find(|t| t.abbreviation == abbreviation) {
                self.collapse_carets();
                self.expand_template(start..end, &template);
                self.accepted = Some(item.label.clone());
                return;
            }
        }
        // A space, parentheses or a new line after it, as in Rider (Settings > Features).
        let line = self.buffer.line_col(start).0;
        let before = self.buffer.slice(self.buffer.line_start(line)..start);
        let line_end = self.buffer.line_start(line) + self.buffer.line_len(line);
        let after = self.buffer.slice(end.min(line_end)..line_end);
        let indent = self.buffer.indent_of(line);
        let options = crate::core::completion::Options::from_bits(COMPLETION_SUFFIX.load(std::sync::atomic::Ordering::Relaxed));
        // The signature the server described it with tells whether a method takes arguments
        // (one overload without, among several: arguments may still come).
        let signature = resolved.as_ref().map(|r| r.signature.clone()).filter(|s| !s.is_empty() && !s.contains("(+ ")).unwrap_or_else(|| item.detail.clone());
        let context = crate::core::completion::Context { language: self.language, kind: item.kind, inserted: &item.insert_text, detail: &signature, before: &before, after: &after, indent: &indent, unit: &self.indent };
        let suffix = crate::core::completion::suffix(&context, options);
        let opens_call = suffix.as_ref().is_some_and(|s| s.text == "()" && s.caret == 1).then(|| start + item.insert_text.chars().count()).filter(|_| self.extra.is_empty());
        if self.extra.is_empty() {
            self.edit(false, |buffer, _| {
                let inserted = item.insert_text.chars().count();
                match &suffix {
                    Some(suffix) => {
                        buffer.replace(start..end, &format!("{}{}", item.insert_text, suffix.text));
                        Selection::caret(start + inserted + suffix.caret)
                    }
                    None => {
                        buffer.replace(start..end, &item.insert_text);
                        Selection::caret(start + inserted)
                    }
                }
            });
        } else {
            // Several carets: the item at each, over the same typed prefix where it is there.
            let typed = self.buffer.slice(start.min(caret)..caret);
            let prefix = typed.chars().count();
            let text = format!("{}{}", item.insert_text, suffix.as_ref().map(|s| s.text.as_str()).unwrap_or(""));
            let caret_in = item.insert_text.chars().count() + suffix.as_ref().map(|s| s.caret).unwrap_or(0);
            self.each_caret(false, |doc| {
                let at = doc.sel.head;
                let from = if at >= prefix && doc.buffer.slice(at - prefix..at) == typed { at - prefix } else { at };
                let to = doc.buffer.word_range(at).end.max(at);
                doc.edit(false, |buffer, _| {
                    buffer.replace(from..to, &text);
                    Selection::caret(from + caret_in)
                });
            });
        }
        // A `using` (or another edit elsewhere) that comes with the item.
        match resolved {
            Some(resolved) if !resolved.additional_edits.is_empty() => self.apply_other_edits(&resolved.additional_edits),
            Some(_) => {}
            None if item.raw.get("data").is_some() => self.resolve_after_accept = Some(item.raw.clone()),
            None => {}
        }
        self.call_opened = opens_call;
        self.accepted = Some(item.label.clone());
    }

    /// Edits of the server made away from the caret (a `using` at the top), keeping the caret
    /// on the same text.
    pub fn apply_other_edits(&mut self, edits: &[crate::core::lsp::TextEdit]) {
        if edits.is_empty() {
            return;
        }
        let caret = self.sel.head;
        let before = self.buffer.len_chars();
        let shift_before_caret: isize = edits
            .iter()
            .filter(|e| self.buffer.from_lsp(e.range.end.line, e.range.end.character) <= caret)
            .map(|e| e.new_text.chars().count() as isize - (self.buffer.from_lsp(e.range.end.line, e.range.end.character) - self.buffer.from_lsp(e.range.start.line, e.range.start.character)) as isize)
            .sum();
        let edits = edits.to_vec();
        self.edit(false, move |buffer, _| {
            crate::core::lsp::apply_text_edits(buffer, &edits);
            Selection::caret((caret as isize + shift_before_caret).max(0) as usize)
        });
        let _ = before;
    }

    /// The next (or previous) overload of the method selected in the completion list. The
    /// overloads are asked the first time (the server describes a call to the method).
    pub fn step_completion_overload(&mut self, next: bool) -> Option<EditorAction> {
        let caret = self.sel.head;
        let completion = self.completion.as_mut()?;
        let &index = completion.filtered.get(completion.selected)?;
        let known = completion.overloads.get(&index).map(Vec::len).unwrap_or(0);
        let total = completion.resolved.get(&index).map(|r| r.overloads).unwrap_or(1).max(known);
        if total <= 1 {
            return None;
        }
        let current = if completion.overload.0 == index { completion.overload.1 } else { 0 };
        completion.overload = (index, if next { (current + 1) % total } else { (current + total - 1) % total });
        if known > 0 || !completion.overloads_requested.insert(index) {
            return None;
        }
        // The text with a call to the method written in place of the word being completed.
        let item = &completion.items[index];
        let name: String = item.insert_text.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        let name = if name.is_empty() { item.label.trim_end_matches("<>").to_string() } else { name };
        let start = completion.start.min(caret);
        let id = completion.id;
        let before = self.buffer.slice(0..start);
        let after = self.buffer.slice(caret..self.buffer.len_chars());
        let opened = format!("{before}{name}(");
        let line = opened.matches('\n').count();
        let character = opened.rsplit('\n').next().unwrap_or("").encode_utf16().count();
        Some(EditorAction::CompletionOverloads { id, item: index, text: format!("{opened}{after}"), position: LspPosition { line, character } })
    }

    /// The call just opened is still empty and has overloads to choose from.
    fn choosing_overload(&self) -> bool {
        let Some(session) = self.arguments else { return false };
        let overloads = self.signature.as_ref().is_some_and(|h| h.signatures.len() > 1);
        overloads && self.sel.is_empty() && self.sel.head == session.open + 1 && self.buffer.char(session.open + 1) == Some(')')
    }

    /// Tab in a call opened by a completion: the parameters of the chosen signature are
    /// written in an empty call, then each Tab selects the next argument (Shift+Tab the one
    /// before) until the caret leaves after the `)`. False when Tab has nothing to do here.
    fn tab_argument(&mut self, back: bool) -> bool {
        let Some(session) = self.arguments else { return false };
        if self.buffer.char(session.open) != Some('(') {
            self.arguments = None;
            return false;
        }
        let tail_end = (session.open + 4000).min(self.buffer.len_chars());
        let Some((ranges, close)) = crate::core::completion::argument_ranges(&self.buffer.slice(session.open..tail_end)) else {
            self.arguments = None;
            return false;
        };
        let (ranges, close): (Vec<Range<usize>>, usize) = (ranges.into_iter().map(|r| session.open + r.start..session.open + r.end).collect(), session.open + close);
        let selection = self.sel.range();
        if selection.start <= session.open || selection.end > close {
            self.arguments = None;
            return false;
        }
        let empty_call = ranges.len() == 1 && ranges[0].is_empty();
        if empty_call && !back {
            let names = self.signature.as_ref().and_then(|help| help.signatures.get(help.active_signature)).map(|signature| {
                let chars: Vec<char> = signature.label.chars().collect();
                let parameters: Vec<String> = signature.parameters.iter().filter(|(a, b)| a <= b && *b <= chars.len()).map(|(a, b)| chars[*a..*b].iter().collect()).collect();
                crate::core::completion::required_parameter_names(&parameters.iter().map(String::as_str).collect::<Vec<_>>())
            });
            let names = names.unwrap_or_default();
            if names.is_empty() {
                self.sel = Selection::caret(close + 1);
                self.arguments = None;
                self.signature = None;
                return true;
            }
            let text = names.join(", ");
            let first = names[0].chars().count();
            let open = session.open;
            self.edit(false, move |buffer, _| {
                buffer.replace(open + 1..close, &text);
                Selection { anchor: open + 1, head: open + 1 + first }
            });
            return true;
        }
        let current = ranges.iter().position(|r| selection.start >= r.start && selection.start <= r.end).unwrap_or(0);
        let target = if back { current.checked_sub(1) } else { Some(current + 1) };
        match target {
            Some(index) if index < ranges.len() => {
                let range = ranges[index].clone();
                self.sel = Selection { anchor: range.start, head: range.end };
            }
            Some(_) => {
                self.sel = Selection::caret(close + 1);
                self.arguments = None;
                self.signature = None;
            }
            None => {}
        }
        self.reveal = true;
        true
    }
}

fn log_clipboard_error(error: &str) {
    eprintln!("clipboard: {error}");
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut chars = haystack.chars();
    needle.chars().all(|n| chars.any(|h| h == n))
}

fn completion_icon(kind: u8) -> &'static str {
    match kind {
        2 | 3 | 4 => icons::FUNCTION,
        5 | 6 | 10 => icons::LABEL,
        7 | 22 => icons::DATA_OBJECT,
        8 => icons::HUB,
        9 => icons::FOLDER,
        13 | 20 | 21 => icons::LIST,
        14 => icons::KEY,
        15 => icons::TEXT_SNIPPET,
        23 => icons::BOLT,
        _ => icons::CODE,
    }
}

struct Metrics {
    font: FontId,
    row_height: f32,
    gutter: f32,
    origin: Pos2,
    /// 0-based lines with Code Vision hints, sorted: each gets a band of `lens_height` above.
    lens_lines: Vec<usize>,
    lens_height: f32,
    /// Lines ↔ visual rows (folds, word wrap, the bands).
    rows: Arc<crate::core::visual_rows::VisualRows>,
}

impl Metrics {
    /// Top of the text of `line` (its first row), below its Code Vision band.
    fn line_top(&self, line: usize) -> f32 {
        self.origin.y + self.line_offset(line)
    }
    fn line_offset(&self, line: usize) -> f32 {
        self.rows.y_of(line, self.row_height, self.lens_height)
    }
    /// The visible line at `y` pixels below the top of the content (a band belongs to the line
    /// under it).
    fn line_at(&self, y: f32, _line_count: usize) -> usize {
        self.rows.line_at_y(y, self.row_height, self.lens_height).0
    }
    /// The visible line and its visual row at `y` pixels below the top of the content.
    fn row_at(&self, y: f32) -> (usize, usize) {
        self.rows.line_at_y(y, self.row_height, self.lens_height)
    }
    /// Height of all the rows of `line`.
    fn line_height(&self, line: usize) -> f32 {
        self.rows.rows(line).max(1) as f32 * self.row_height
    }
    fn lens_height_of(&self, line: usize) -> f32 {
        if self.rows.has_band(line) { self.lens_height } else { 0.0 }
    }
    fn text_left(&self) -> f32 {
        self.origin.x + self.gutter
    }
}

fn column_x(galley: &egui::Galley, column: usize) -> f32 {
    galley.pos_from_cursor(CCursor::new(column)).min.x
}

/// The inlay hints of a line, while they match the text.
pub(super) fn line_hints(doc: &Doc, line_start: usize, line_len: usize) -> Vec<LineHint> {
    if doc.inlay_version != Some(doc.buffer.version) || doc.inlay_hints.is_empty() || INLAY_HINTS.load(std::sync::atomic::Ordering::Relaxed) & 1 == 0 {
        return Vec::new();
    }
    let first = doc.inlay_hints.partition_point(|h| h.at < line_start);
    doc.inlay_hints[first..]
        .iter()
        .take_while(|h| h.at <= line_start + line_len)
        .map(|h| LineHint { column: h.at - line_start, text: h.text.clone(), caret_after: h.caret_after, pad_left: h.pad_left, pad_right: h.pad_right, target: h.target })
        .collect()
}

/// Column of the text → index in the line as drawn (with the hints before it).
fn to_display(column: usize, hints: &[LineHint]) -> usize {
    column + hints.iter().filter(|h| h.column < column || (h.column == column && h.caret_after)).map(LineHint::len).sum::<usize>()
}

/// Index in the line as drawn → column of the text (a place inside a hint goes to the hint's).
fn from_display(index: usize, hints: &[LineHint]) -> usize {
    let mut offset = 0;
    for hint in hints {
        let start = hint.column + offset;
        let length = hint.len();
        if index < start {
            break;
        }
        if index < start + length {
            return hint.column;
        }
        offset += length;
    }
    index.saturating_sub(offset)
}

/// Where each chip is in the line as drawn: (hint index, display range of the chip itself,
/// without the gaps around it).
fn chip_ranges(hints: &[LineHint]) -> Vec<(usize, Range<usize>)> {
    let mut offset = 0;
    hints
        .iter()
        .enumerate()
        .map(|(index, hint)| {
            let start = hint.column + offset + usize::from(hint.pad_left);
            offset += hint.len();
            (index, start..start + hint.text.chars().count() + 2)
        })
        .collect()
}

/// How hint labels look: smaller and dimmed (the chip behind them is painted apart).
fn hint_format(font: &FontId, th: &Theme) -> TextFormat {
    TextFormat {
        font_id: FontId::new(font.size * 0.86, font.family.clone()),
        color: Theme::alpha(th.c.on_surface_variant, 0.9),
        valign: egui::Align::Center,
        ..Default::default()
    }
}

/// A line as drawn: its text coloured by `spans` (byte ranges, colour, italics), with the
/// hints inserted.
fn line_job(text: &str, hints: &[LineHint], spans: &[(Range<usize>, Color32, bool)], base: &TextFormat, hint: &TextFormat) -> LayoutJob {
    let mut job = LayoutJob::default();
    // Narrow spaces: the gaps around a chip and its margins.
    let gap = TextFormat { font_id: FontId::new(hint.font_id.size * 0.45, hint.font_id.family.clone()), valign: egui::Align::Center, ..Default::default() };
    let push_hint = |job: &mut LayoutJob, h: &LineHint| {
        if h.pad_left {
            job.append(" ", 0.0, gap.clone());
        }
        job.append(" ", 0.0, gap.clone());
        job.append(&h.text, 0.0, hint.clone());
        job.append(" ", 0.0, gap.clone());
        if h.pad_right {
            job.append(" ", 0.0, gap.clone());
        }
    };
    // Hints by byte offset in the line.
    let hint_bytes: Vec<usize> = hints.iter().map(|h| text.char_indices().nth(h.column).map(|(b, _)| b).unwrap_or(text.len())).collect();
    let mut next = 0;
    let mut append = |job: &mut LayoutJob, from: usize, to: usize, format: &TextFormat| {
        let mut start = from;
        while next < hint_bytes.len() && hint_bytes[next] < to {
            let at = hint_bytes[next].max(start);
            if at > start {
                job.append(&text[start..at], 0.0, format.clone());
                start = at;
            }
            push_hint(job, &hints[next]);
            next += 1;
        }
        if to > start {
            job.append(&text[start..to], 0.0, format.clone());
        }
    };
    let mut cursor = 0;
    for (range, color, italic) in spans {
        let (start, end) = (range.start.min(text.len()), range.end.min(text.len()));
        if start > cursor && text.is_char_boundary(cursor) && text.is_char_boundary(start) {
            append(&mut job, cursor, start, base);
            cursor = start;
        }
        if end > cursor && text.is_char_boundary(cursor) && text.is_char_boundary(end) {
            append(&mut job, cursor, end, &TextFormat { color: *color, italics: *italic, ..base.clone() });
            cursor = end;
        }
    }
    if cursor < text.len() && text.is_char_boundary(cursor) {
        append(&mut job, cursor, text.len(), base);
    }
    // Hints at the end of the line.
    while next < hints.len() {
        push_hint(&mut job, &hints[next]);
        next += 1;
    }
    if job.sections.is_empty() {
        job.append("", 0.0, base.clone());
    }
    job
}

/// Paints the chips of a line's hints behind its text; the one under the pointer, when it
/// can be clicked, stands out.
fn paint_chips(painter: &egui::Painter, galley: &egui::Galley, hints: &[LineHint], origin: Pos2, height: f32, hovered: Option<usize>, th: &Theme) {
    for (index, range) in chip_ranges(hints) {
        let left = origin.x + column_x(galley, range.start);
        let right = origin.x + column_x(galley, range.end);
        let rect = Rect::from_min_max(pos2(left, origin.y + height * 0.12), pos2(right, origin.y + height * 0.88));
        let strong = hovered == Some(index) && hints[index].target.is_some();
        painter.rect_filled(rect, CornerRadius::same(4), Theme::alpha(th.c.on_surface, if strong { 0.16 } else { 0.075 }));
    }
}

/// The clickable chip (type hint) under `x` in a line as drawn: (hint index, its target).
fn chip_at(galley: &egui::Galley, hints: &[LineHint], x: f32) -> Option<(usize, usize)> {
    chip_ranges(hints).into_iter().find_map(|(index, range)| {
        let inside = x >= column_x(galley, range.start) && x <= column_x(galley, range.end);
        hints[index].target.filter(|_| inside).map(|target| (index, target))
    })
}

/// The inlay hints of a visual row (`columns` of its line; `last`: the line's last row, which
/// also takes a hint at its end).
fn row_hints(doc: &Doc, line_start: usize, columns: &Range<usize>, last: bool) -> Vec<LineHint> {
    let mut hints = line_hints(doc, line_start + columns.start, columns.len());
    if !last {
        hints.retain(|h| h.column < columns.len());
    }
    hints
}

/// The galley of a visual row of a line as drawn (for hit tests), and its hints.
fn display_galley(ui: &Ui, doc: &Doc, line: usize, columns: Range<usize>, last: bool, font: &FontId, th: &Theme) -> (Arc<egui::Galley>, Vec<LineHint>) {
    let full = doc.buffer.line(line);
    let text: String = full.chars().skip(columns.start).take(columns.len()).collect();
    let line_start = doc.buffer.rope.line_to_char(line);
    let hints = row_hints(doc, line_start, &columns, last);
    let base = TextFormat { font_id: font.clone(), color: Color32::WHITE, ..Default::default() };
    let galley = ui.painter().layout_job(line_job(&text, &hints, &[], &base, &hint_format(font, th)));
    (galley, hints)
}

/// Shows the editor for `doc` in the remaining space of `ui`.
pub fn show(ui: &mut Ui, th: &Theme, doc: &mut Doc, lsp_ready: bool) -> Vec<EditorAction> {
    let mut actions = Vec::new();
    let c = th.c;
    let now = ui.input(|i| i.time);

    if doc.find.is_some() {
        find_bar(ui, th, doc);
    }
    // Other carets of another place or text are gone; sessions follow one caret only.
    doc.sync_carets();
    if !doc.extra.is_empty() {
        doc.template = None;
        doc.arguments = None;
    }
    // A jump (go to line, a search hit, a debugger stop…) into a folded region unfolds it.
    doc.reveal_folded();

    let font = widgets::mono(th.editor_font_size);
    let (row_height, char_width) = ui.ctx().fonts_mut(|f| (f.row_height(&font).ceil() + widgets::code_line_gap(), f.glyph_width(&font, 'm')));
    let bench = super::editor_folding::bench_begin(ui, doc, row_height);
    let line_count = doc.buffer.line_count();
    let digits = line_count.max(1).ilog10() as usize + 1;
    // Room for the run icons when the file has tests.
    let run_marks = doc.run_marks();
    let test_column = if doc.test_marks.is_empty() && run_marks.is_empty() { 0.0 } else { 20.0 };
    // Room for the bookmarks, between the run icons and the line numbers.
    let bookmark_column = if doc.bookmarks.is_empty() { 0.0 } else { 16.0 };
    let gutter = (digits.max(3) as f32) * char_width + 36.0 + test_column + bookmark_column + FOLD_COLUMN;
    let editor_id = editor_id(&doc.path);
    let widest = doc.widest_line();

    // The editor sits on its card, which is already painted; the minimap lies over its right
    // edge (the lines end with room enough to scroll them out from under it).
    let available = ui.available_rect_before_wrap();
    let minimap = MINIMAP.load(std::sync::atomic::Ordering::Relaxed) && available.width() > 420.0;
    let editor_rect = available;

    // Ctrl + mouse wheel over the code: larger or smaller text, as in Rider.
    let step = widgets::ctrl_wheel_step(ui);
    if step != 0 && ui.rect_contains_pointer(available) {
        actions.push(EditorAction::Zoom { step });
    }

    let lens_height = (row_height * 0.85).round();
    let lens_lines: Vec<usize> = if CODE_VISION.load(std::sync::atomic::Ordering::Relaxed) {
        doc.lenses.iter().map(|l| l.line.saturating_sub(1)).filter(|&l| l < line_count).collect()
    } else {
        Vec::new()
    };
    let mut area = egui::ScrollArea::both().id_salt(editor_id).auto_shrink([false, false]);
    if let Some(y) = doc.scroll_to_y.take() {
        area = area.vertical_scroll_offset(y);
    }
    let wrap = doc.wrap_enabled();
    let scroll = ui.scope_builder(egui::UiBuilder::new().max_rect(editor_rect), |ui| area.show_viewport(ui, |ui, viewport| {
        // Word wrap: lines break at the width of the code, left of the minimap and the scroll
        // bar; nothing scrolls horizontally then.
        let bar = ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_inner_margin + ui.spacing().scroll.bar_outer_margin;
        let room = viewport.width() - gutter - bar - char_width - if minimap { MINIMAP_WIDTH } else { 0.0 };
        let wrap_columns = if wrap { (room / char_width).floor().max(16.0) as usize } else { 0 };
        let rows = doc.visual_rows(wrap_columns, &lens_lines);
        let content = vec2(
            if wrap { viewport.width() } else { (gutter + widest as f32 * char_width + 120.0).max(viewport.width()) },
            (rows.total_height(row_height, lens_height) + viewport.height() * 0.5).max(viewport.height()),
        );
        let (rect, _) = ui.allocate_exact_size(content, Sense::hover());
        let mut response = ui.interact(rect, editor_id, Sense::click_and_drag());
        let m = Metrics { font: font.clone(), row_height, gutter, origin: rect.min, lens_lines, lens_height, rows };
        let clip = ui.clip_rect();
        let painter = ui.painter().clone();

        let first = m.line_at(viewport.min.y, line_count).min(line_count.saturating_sub(1));
        let last = (m.line_at(viewport.max.y, line_count) + 1).min(line_count.saturating_sub(1));
        doc.top_line = first;

        if doc.request_focus {
            ui.memory_mut(|mem| mem.request_focus(editor_id));
            doc.request_focus = false;
        }
        let focused = ui.memory(|mem| mem.has_focus(editor_id));
        // .http file: Ctrl+Enter sends the request under the caret, as in Rider.
        if focused && doc.language == Language::Http && ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter)) {
            actions.push(EditorAction::SendRequest { line: doc.buffer.line_col(doc.sel.head).0 });
        }
        if focused {
            ui.memory_mut(|mem| {
                mem.set_focus_lock_filter(editor_id, egui::EventFilter { tab: true, horizontal_arrows: true, vertical_arrows: true, escape: true })
            });
        }

        // ---------------------------------------------------------- pointer
        // The visual row under the pointer: its line, columns, left edge and whether it is the
        // line's last row.
        let row_at = |doc: &Doc, pos: Pos2| -> (usize, Range<usize>, f32, bool) {
            let (line, row) = m.row_at(pos.y - m.origin.y);
            let wrapped = doc.wrapped(line);
            let columns = wrapped.row_range(row, doc.buffer.line_len(line));
            let x0 = m.text_left() + if row > 0 { wrapped.indent as f32 * char_width } else { 0.0 };
            (line, columns, x0, row + 1 >= wrapped.rows())
        };
        let hit = |doc: &Doc, pos: Pos2| -> usize {
            let (line, columns, x0, last) = row_at(doc, pos);
            let (galley, hints) = display_galley(ui, doc, line, columns.clone(), last, &m.font, th);
            let mut column = columns.start + from_display(galley.cursor_from_pos(vec2(pos.x - x0, 0.0)).index.0, &hints);
            // Past the end of a row that is not the line's last: its last char.
            if !last && column >= columns.end && columns.end > columns.start {
                column = columns.end - 1;
            }
            doc.buffer.char_at(line, column)
        };
        // A corner of a column selection: (line, screen column) under the pointer.
        let box_place = |doc: &Doc, pos: Pos2| -> (usize, usize) {
            let line = m.line_at(pos.y - m.origin.y, doc.buffer.line_count()).min(doc.buffer.line_count().saturating_sub(1));
            (line, ((pos.x - m.text_left()) / char_width).round().max(0.0) as usize)
        };
        // A Code Vision band is above the text of its line: no word under the pointer there.
        let in_lens = |doc: &Doc, pos: Pos2| -> bool {
            let line = m.line_at(pos.y - m.origin.y, doc.buffer.line_count());
            pos.y < m.line_top(line)
        };
        let modifiers = ui.input(|i| i.modifiers);
        if response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Text);
        }
        // A type hint under the pointer is a link to its type: (line, hint, target, label).
        let chip_hover: Option<(usize, usize, usize, String)> = if doc.inlay_hints.is_empty() || response.dragged() {
            None
        } else {
            response.hover_pos().filter(|p| p.x >= m.text_left() && !in_lens(doc, *p)).and_then(|pos| {
                let (line, columns, x0, last) = row_at(doc, pos);
                let (galley, hints) = display_galley(ui, doc, line, columns, last, &m.font, th);
                chip_at(&galley, &hints, pos.x - x0).map(|(index, target)| (line, index, target, hints[index].text.trim_start_matches(':').trim().to_string()))
            })
        };
        if let Some((_, _, _, name)) = &chip_hover {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            response.clone().on_hover_text_at_pointer(trf("Go to {0}", &[name]));
        }
        // Ctrl held over a word: it becomes a link (Ctrl+click goes to its declaration, or shows
        // the documentation of a keyword).
        let mut link_word: Option<Range<usize>> = None;
        if modifiers.command && !modifiers.shift && !modifiers.alt {
            if let Some(pos) = response.hover_pos().filter(|p| p.x >= m.text_left() && !response.dragged() && !in_lens(doc, *p)) {
                let word = doc.buffer.word_range(hit(doc, pos));
                let navigable = !word.is_empty() && !matches!(doc.token_at(word.start), Some(Token::String | Token::Comment | Token::Number | Token::Punctuation | Token::Operator));
                if navigable && !doc.buffer.slice(word.clone()).chars().all(|c| c.is_ascii_digit()) {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    link_word = Some(word);
                }
            }
        }
        if let Some(pos) = response.interact_pointer_pos() {
            if response.drag_started() || response.clicked() || response.double_clicked() || response.triple_clicked() {
                ui.memory_mut(|mem| mem.request_focus(editor_id));
            }
            let at = hit(doc, pos);
            // The gutter stays put when the text scrolls horizontally.
            if pos.x < clip.left() + gutter - 8.0 {
                // The right edge of the gutter belongs to the Git marks, the column left of it
                // to the fold chevrons.
                let line = doc.buffer.line_col(at).0;
                let on_git_mark = pos.x > clip.left() + gutter - 17.0 && doc.git_marks.iter().any(|m| line >= m.line && line < m.line + m.count.max(1));
                let on_chevron = pos.x > clip.left() + gutter - 8.0 - FOLD_COLUMN - 9.0 && pos.x <= clip.left() + gutter - 17.0 && (doc.folded_at(line).is_some() || doc.region_at(line).is_some());
                if response.clicked() && on_chevron {
                    doc.toggle_fold(line);
                } else if response.clicked() && !on_git_mark {
                    actions.push(EditorAction::ToggleBreakpoint { line: doc.buffer.line_col(at).0 + 1 });
                }
            } else if response.triple_clicked() {
                let (line, _) = doc.buffer.line_col(at);
                let start = doc.buffer.line_start(line);
                doc.sel = Selection { anchor: start, head: start + doc.buffer.line_len(line) };
            } else if response.double_clicked() {
                let word = doc.buffer.word_range(at);
                doc.sel = Selection { anchor: word.start, head: word.end };
            } else if let Some((_, _, target, name)) = chip_hover.clone().filter(|_| response.clicked() && !modifiers.shift) {
                actions.push(EditorAction::GotoTypeDefinition { at: target, name });
            } else if response.clicked() && modifiers.command {
                doc.sel = Selection::caret(at);
                actions.push(EditorAction::GotoDefinition { at });
            } else if response.clicked() && modifiers.alt {
                // Alt+click (Alt+Shift+click in Rider): a caret added there, or removed.
                doc.toggle_caret_at(at);
                doc.completion = None;
            } else if response.drag_started() && (modifiers.alt || doc.column_mode || response.drag_started_by(egui::PointerButton::Middle)) {
                // Alt+drag, a middle-button drag or column selection mode: a box.
                let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or(pos);
                let anchor = box_place(doc, origin);
                doc.box_drag = true;
                doc.set_box(anchor, box_place(doc, pos));
                doc.completion = None;
            } else if response.dragged() && doc.box_drag {
                if let Some((anchor, _, _)) = doc.box_corners.filter(|(_, _, key)| *key == doc.carets_key) {
                    doc.set_box(anchor, box_place(doc, pos));
                }
            } else if response.drag_started() || response.clicked() {
                doc.sel = if modifiers.shift { Selection { anchor: doc.sel.anchor, head: at } } else { Selection::caret(at) };
                doc.completion = None;
                doc.signature = None;
            } else if response.dragged() {
                doc.sel.head = at;
                doc.reveal = true;
            }
            doc.desired_column = None;
            doc.hover = None;
            doc.hover_suppressed = Some(doc.buffer.word_range(at));
            doc.hover_probe = None;
            doc.caret_moved_at = now;
        }
        if !response.dragged() {
            doc.box_drag = false;
        }

        // Right click on the breakpoint column: the breakpoint popup, not the editor's menu.
        if let Some(pos) = response.interact_pointer_pos().filter(|p| response.secondary_clicked() && p.x < clip.left() + gutter - 8.0) {
            actions.push(EditorAction::Debug(super::debug_editor::DebugRequest::BreakpointMenu { line: doc.buffer.line_col(hit(doc, pos)).0 + 1, pos }));
            response.flags.remove(egui::response::Flags::CLICKED | egui::response::Flags::LONG_TOUCHED);
        }
        // Right click: put the caret under the pointer (unless it is inside the selection), then
        // show the editor's context menu.
        if response.secondary_clicked() {
            if let Some(pos) = response.interact_pointer_pos() {
                let at = hit(doc, pos);
                if !(doc.sel.range().contains(&at) && !doc.sel.is_empty()) {
                    doc.sel = Selection::caret(at);
                }
            }
            doc.completion = None;
            doc.hover = None;
            ui.memory_mut(|mem| mem.request_focus(editor_id));
            if lsp_ready {
                doc.code_actions = Some(CodeActions { at: doc.sel.head, version: doc.buffer.version, items: None, previews: HashMap::new() });
                actions.push(EditorAction::CodeActions { at: doc.sel.head });
            } else {
                doc.code_actions = None;
            }
        }
        response.context_menu(|ui| {
            ui.set_min_width(250.0);
            let has_selection = !doc.sel.is_empty();
            // Up to three fixes of the problem under the caret, first, as in Rider (Alt+Enter).
            let (line, _) = doc.buffer.line_col(doc.sel.head);
            let problem_here = doc.diagnostics.iter().any(|d| d.line == line + 1 || d.range.contains(&doc.sel.head));
            let offered = doc.code_actions.as_ref().filter(|c| c.version == doc.buffer.version);
            match offered.and_then(|c| c.items.as_ref()) {
                None if problem_here && offered.is_some() => {
                    ui.add_enabled(false, egui::Label::new(egui::RichText::new(tr("  Looking for fixes…")).font(widgets::small()).color(th.c.outline)));
                    ui.separator();
                }
                Some(items) if !items.is_empty() => {
                    let fixes: Vec<&crate::core::lsp::CodeAction> = items.iter().take(3).collect();
                    let title = if fixes.iter().any(|a| a.is_fix()) { "QUICK FIXES" } else { "SUGGESTIONS" };
                    ui.label(egui::RichText::new(format!("  {}", tr(title))).font(widgets::label_small()).color(th.c.primary));
                    let previews = doc.code_actions.as_ref().map(|c| c.previews.clone()).unwrap_or_default();
                    for action in fixes {
                        let glyph = if action.is_fix() { icons::LIGHTBULB } else { icons::AUTO_FIX_HIGH };
                        let label: String = if action.title.chars().count() > 60 { format!("{}…", action.title.chars().take(60).collect::<String>()) } else { action.title.clone() };
                        let response = widgets::menu_item_response(ui, th, glyph, &label, !doc.read_only);
                        if response.clicked() {
                            actions.push(EditorAction::ApplyCodeAction { action: action.clone() });
                        }
                        // Hovered: what it would change, beside the menu.
                        if response.hovered() {
                            match previews.get(&action.title) {
                                None => actions.push(EditorAction::PreviewCodeAction { action: action.clone() }),
                                Some(preview) => {
                                    let menu_right = ui.max_rect().right().max(ui.min_rect().right()).max(response.rect.right());
                                    show_code_preview(ui.ctx(), th, pos2(menu_right + 12.0, response.rect.top() - 6.0), preview, doc.language);
                                }
                            }
                        }
                    }
                    ui.separator();
                }
                _ => {}
            }
            super::spell::context_menu(ui, th, doc, &mut actions);
            if doc.language == Language::Markdown {
                super::markdown_view::context_menu(ui, th, doc);
                ui.separator();
            }
            // Navigation needs a language server (C#, C/C++, Rust, Go, JavaScript/TypeScript).
            let csharp = lsp_ready || doc.is_csharp();
            if widgets::menu_item(ui, th, icons::OPEN_IN_NEW, "Go to definition", "", csharp) {
                actions.push(EditorAction::GotoDefinition { at: doc.sel.head });
            }
            if widgets::menu_item(ui, th, icons::MANAGE_SEARCH, "Find usages", "", csharp) {
                actions.push(EditorAction::FindReferences { at: doc.sel.head });
            }
            if doc.language == Language::Html && widgets::menu_item(ui, th, icons::OPEN_IN_BROWSER, "Open preview in browser", "", true) {
                actions.push(EditorAction::OpenPreview);
            }
            if widgets::menu_item(ui, th, icons::EDIT_NOTE, "Rename…", "", csharp && !doc.read_only) {
                actions.push(EditorAction::Rename { at: doc.sel.head });
            }
            let refactor_icon = egui::RichText::new(icons::AUTO_FIX_HIGH).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
            ui.menu_button((refactor_icon, egui::RichText::new(crate::core::i18n::tr("Refactor")).font(widgets::body())), |ui| {
                ui.set_min_width(240.0);
                for command in super::analysis::CONTEXT_COMMANDS {
                    if widgets::menu_item(ui, th, command.icon(), command.title(), "", !doc.read_only || !super::analysis::edits(command)) {
                        actions.push(EditorAction::Analysis { command });
                    }
                }
            });
            ui.separator();
            if widgets::menu_item(ui, th, icons::CONTENT_CUT, "Cut", "", has_selection && !doc.read_only) {
                ui.ctx().copy_text(doc.selected_text());
                doc.insert("", false);
            }
            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy", "", true) {
                let text = if has_selection { doc.selected_text() } else { format!("{}\n", doc.buffer.line(doc.caret_line_col().0)) };
                ui.ctx().copy_text(text);
            }
            if widgets::menu_item(ui, th, icons::CONTENT_PASTE, "Paste", "", !doc.read_only) {
                match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text()) {
                    Ok(text) => doc.insert(&text, false),
                    Err(error) => log_clipboard_error(&error.to_string()),
                }
            }
            if widgets::menu_item(ui, th, icons::SELECT_ALL, "Select all", "", true) {
                doc.command(Command::SelectAll);
            }
            ui.separator();
            if widgets::menu_item(ui, th, icons::COMMENT, "Toggle line comment", "", doc.language.line_comment().is_some() && !doc.read_only) {
                doc.command(Command::ToggleComment);
            }
            // Markdown: its tables aligned.
            if widgets::menu_item(ui, th, icons::FORMAT_PAINT, "Format document", "", (csharp || doc.language == Language::Markdown) && !doc.read_only) {
                actions.push(EditorAction::Format);
            }
            if widgets::menu_item(ui, th, icons::FIBER_MANUAL_RECORD, "Toggle breakpoint", "", true) {
                actions.push(EditorAction::ToggleBreakpoint { line: doc.caret_line_col().0 + 1 });
            }
            super::debug_editor::context_menu(ui, th, doc, &mut actions);
            if widgets::menu_item(ui, th, Command::ToggleBookmark.icon(), "Toggle bookmark", "", doc.media.is_none()) {
                doc.command(Command::ToggleBookmark);
            }
            super::plugins_ui::editor_menu_tools(ui, th);
            if doc.language == Language::Http {
                ui.separator();
                if widgets::menu_item(ui, th, icons::SEND, "Send request", "Ctrl+Enter", true) {
                    actions.push(EditorAction::SendRequest { line: doc.caret_line_col().0 });
                }
            }
            if doc.language == Language::Sql {
                ui.separator();
                let label = if has_selection { "Run the selection in the database" } else { "Run the file in the database" };
                if widgets::menu_item(ui, th, icons::DATABASE, label, "", true) {
                    let sql = if has_selection { doc.selected_text() } else { doc.buffer.text() };
                    actions.push(EditorAction::RunSql { sql });
                }
            }
            ui.separator();
            let ai_icon = egui::RichText::new(icons::SMART_TOY).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
            ui.menu_button((ai_icon, egui::RichText::new(crate::core::i18n::tr("AI chat")).font(widgets::body())), |ui| {
                ui.set_min_width(230.0);
                let what = tr(if has_selection { "the selection" } else { "this file" });
                for (glyph, text, command) in [
                    (icons::LIGHTBULB, trf("Explain {0}", &[what]), "explain"),
                    (icons::BUG_REPORT, trf("Fix {0}", &[what]), "fix"),
                    (icons::SCIENCE, "Generate unit tests".to_string(), "tests"),
                    (icons::ARTICLE, "Add documentation comments".to_string(), "doc"),
                    (icons::SPEED, trf("Optimize {0}", &[what]), "optimize"),
                ] {
                    if widgets::menu_item(ui, th, glyph, &text, "", true) {
                        actions.push(EditorAction::AskAi { command });
                    }
                }
                ui.separator();
                if widgets::menu_item(ui, th, icons::ADD_COMMENT, "Add the selection to the chat", "", has_selection) {
                    actions.push(EditorAction::AskAi { command: "" });
                }
            });
            let git_icon = egui::RichText::new(icons::ACCOUNT_TREE).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
            ui.menu_button((git_icon, egui::RichText::new("Git").font(widgets::body())), |ui| {
                ui.set_min_width(220.0);
                if widgets::menu_item(ui, th, icons::HISTORY, "Show history of this file", "", true) {
                    actions.push(EditorAction::GitHistory);
                }
                if widgets::menu_item(ui, th, icons::PERSON, "Annotate (blame)", "", true) {
                    actions.push(EditorAction::GitBlame);
                }
            });
            ui.separator();
            if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy file path", "", true) {
                ui.ctx().copy_text(doc.path.to_string_lossy().to_string());
            }
        });

        // Documentation on hover, with the manners of Rider: the pointer has to rest on a word
        // for the delay; nothing pops up while typing, selecting, holding a modifier (Ctrl
        // makes the word a link), scrolling, with the completion list or a menu open, or on the
        // word just clicked. The card sits under the word and stays while the pointer travels
        // to it or rests on it.
        let delay = HOVER_DELAY_MS.load(std::sync::atomic::Ordering::Relaxed) as f64 / 1000.0;
        let pinned = doc.hover.as_ref().map(|h| h.pinned).unwrap_or(false);
        let (pointer_down, scrolling, window_focused, any_modifier) = ui.input(|i| (i.pointer.any_down(), i.smooth_scroll_delta != Vec2::ZERO || i.raw.events.iter().any(|e| matches!(e, Event::MouseWheel { .. })), i.focused, i.modifiers.command || i.modifiers.alt || i.modifiers.shift || i.modifiers.ctrl));
        if scrolling && !pinned {
            doc.hover = None; // the word moved away from its card
            doc.hover_probe = None;
        }
        let typing = now - doc.last_key_time < 1.2 || now - doc.last_edit_time < 1.2;
        let blocked = delay <= 0.0 || pointer_down || scrolling || !window_focused || any_modifier || typing || response.dragged() || doc.completion.is_some() || egui::Popup::is_any_open(ui.ctx());
        if pinned {
            // A card opened from the keyboard ignores the pointer.
        } else if let Some(pos) = response.hover_pos() {
            let at = hit(doc, pos);
            let word = doc.buffer.word_range(at);
            let on_text = pos.x >= m.text_left() && !word.is_empty() && !in_lens(doc, pos) && {
                // The pointer must be on the word itself, not in the blank after a line's end.
                let (line, columns, x0, last) = row_at(doc, pos);
                let (galley, _) = display_galley(ui, doc, line, columns, last, &m.font, th);
                pos.x <= x0 + galley.size().x + 2.0
            };
            if doc.hover_suppressed.as_ref().is_some_and(|w| *w != word || !on_text) {
                doc.hover_suppressed = None;
            }
            let inside_current = on_text && doc.hover.as_ref().map(|h| h.word == word).unwrap_or(false);
            if inside_current {
                doc.hover_left = None;
            } else if doc.hover.is_some() && doc.hover_left.is_none() {
                doc.hover_left = Some(now);
            }
            if on_text && doc.hover_suppressed.is_none() {
                let moved = doc.hover_probe.as_ref().map(|p| p.word != word || p.pos.distance(pos) > 4.0).unwrap_or(true);
                if moved {
                    let same_word = doc.hover_probe.as_ref().map(|p| p.word == word).unwrap_or(false);
                    let requested = same_word && doc.hover_probe.as_ref().map(|p| p.requested).unwrap_or(false);
                    let (line, columns, x0, last) = row_at(doc, pos);
                    let line_start = doc.buffer.rope.line_to_char(line) + columns.start;
                    let (galley, hints) = display_galley(ui, doc, line, columns, last, &m.font, th);
                    let left = x0 + column_x(&galley, to_display(word.start.saturating_sub(line_start), &hints));
                    let right = x0 + column_x(&galley, to_display(word.end.saturating_sub(line_start), &hints));
                    let top = m.origin.y + ((pos.y - m.origin.y - m.line_offset(line)) / m.row_height).floor().max(0.0) * m.row_height + m.line_offset(line);
                    let word_rect = Rect::from_min_max(pos2(left, top), pos2(right, top + m.row_height));
                    doc.hover_probe = Some(HoverProbe { word: word.clone(), since: now, held: false, pos, requested, word_rect });
                }
                // Waiting starts once the pointer, the keyboard and the menus are quiet.
                if let Some(p) = doc.hover_probe.as_mut() {
                    if p.held && !blocked {
                        p.since = now;
                    }
                    p.held = blocked;
                }
                let probe = doc.hover_probe.clone().expect("set above");
                if blocked {
                    // What holds it back ends with an event, which draws a frame; only the pause
                    // after typing ends by itself.
                    if typing && delay > 0.0 && window_focused && !inside_current {
                        let quiet_at = doc.last_key_time.max(doc.last_edit_time) + 1.2;
                        ui.ctx().request_repaint_after_secs((quiet_at - now).max(0.02) as f32);
                    }
                } else if !probe.requested && !inside_current {
                    if now - probe.since >= delay {
                        if let Some(p) = doc.hover_probe.as_mut() {
                            p.requested = true;
                        }
                        doc.hover_rect = None;
                        // The application builds the card: problems, keyword reference,
                        // declaration found in the code, then the language server's answer.
                        actions.push(EditorAction::Hover { at: word.start, pinned: false });
                    } else {
                        ui.ctx().request_repaint_after_secs((delay - (now - probe.since)).max(0.02) as f32);
                    }
                }
            } else {
                doc.hover_probe = None;
            }
        } else if doc.hover.is_some() && doc.hover_left.is_none() {
            // Out of the editor (maybe on its way to the card).
            doc.hover_left = Some(now);
            doc.hover_probe = None;
        } else if doc.hover.is_none() {
            doc.hover_probe = None;
        }
        if !window_focused && !pinned {
            doc.hover = None;
        }
        // The card stays while the pointer travels to it (a short grace) or rests on it.
        if doc.hover.is_some() {
            let pointer = ui.ctx().pointer_latest_pos();
            let on_card = pointer.zip(doc.hover_rect).map(|(p, r)| r.expand(8.0).contains(p)).unwrap_or(false);
            // On the way from the word to the card (the band between them, as wide as the
            // card): the card waits instead of closing after the short grace.
            let word_rect = doc.hover.as_ref().and_then(|h| h.word_rect);
            let travelling = match (pointer, doc.hover_rect, word_rect) {
                (Some(p), Some(card), Some(word)) => {
                    let (top, bottom) = if card.top() >= word.center().y { (word.top(), card.top() + 8.0) } else { (card.bottom() - 8.0, word.bottom()) };
                    let band = Rect::from_min_max(pos2(card.left().min(word.left()) - 8.0, top), pos2(card.right().max(word.right()) + 8.0, bottom));
                    band.contains(p) && ui.input(|i| i.pointer.velocity().length() > 20.0)
                }
                _ => false,
            };
            if travelling {
                if let Some(left) = doc.hover_left.as_mut() {
                    *left = (*left).max(now - 0.2); // keeps half of the grace while moving
                }
            }
            if on_card {
                doc.hover_left = None;
            } else if let Some(left) = doc.hover_left {
                if now - left > 0.4 {
                    doc.hover = None;
                    doc.hover_rect = None;
                    doc.hover_left = None;
                } else {
                    ui.ctx().request_repaint_after_secs(0.1);
                }
            }
        }

        // --------------------------------------------------------- keyboard
        if focused {
            let typed = ui.input(|i| i.events.iter().any(|e| matches!(e, Event::Text(_) | Event::Paste(_)) || matches!(e, Event::Key { pressed: true, key, .. } if !matches!(key, Key::Escape))));
            if typed {
                doc.last_key_time = now;
                if !doc.hover.as_ref().map(|h| h.pinned).unwrap_or(false) {
                    doc.hover = None;
                }
                doc.hover_probe = None;
            }
            let version_before = doc.buffer.version;
            let caret_before = doc.sel;
            let len_before = doc.buffer.len_chars();
            // A template whose text changed in another way (a click in the list, an undo) ends.
            if doc.template.as_ref().is_some_and(|s| s.version != doc.buffer.version) {
                doc.template = None;
            }
            handle_keys(ui, doc, &mut actions, lsp_ready, (viewport.height() / row_height) as isize - 2);
            if doc.buffer.version != version_before {
                doc.last_edit_time = now;
                doc.hover = None;
                doc.template_after_edit(caret_before, len_before);
            }
            if doc.sel != caret_before {
                doc.caret_moved_at = now;
                if doc.hover.as_ref().map(|h| h.pinned).unwrap_or(false) {
                    doc.hover = None; // quick documentation follows the caret's word
                }
            }
        }

        // ------------------------------------------------------------ paint
        doc.sync_carets();
        let (caret_line, caret_column) = doc.buffer.line_col(doc.sel.head);
        let selection = doc.sel.range();
        // Every caret (multiple carets), sorted; the lines with a caret but no selection.
        let (all_carets, primary_caret) = doc.all_carets();
        let multi = all_carets.len() > 1;
        let caret_lines: BTreeSet<usize> = if multi { all_carets.iter().filter(|s| s.is_empty()).map(|s| doc.buffer.line_col(s.head).0).filter(|l| (first..=last).contains(l)).collect() } else { BTreeSet::new() };
        let mut extra_carets: Vec<Rect> = Vec::new();
        let spans = doc.styled_highlights(first, last);
        let mut span_index = 0;
        // Fold chevrons: on every region while the pointer is over the gutter (or always, as
        // the setting says), on folded regions always.
        let gutter_hovered = response.hover_pos().is_some_and(|p| p.x < clip.left() + gutter - 8.0);
        let all_chevrons = gutter_hovered || super::editor_folding::FOLD_CHEVRONS.load(std::sync::atomic::Ordering::Relaxed) == 1;
        let regions = if all_chevrons { doc.fold_regions() } else { Arc::new(Vec::new()) };
        let rope = &doc.buffer.rope;
        let find_matches: &[Range<usize>] = doc.find.as_ref().map(|f| f.matches.as_slice()).unwrap_or(&[]);
        // The placeholders of a live template being filled.
        let template_ranges = doc.template_ranges();
        // The usages of the symbol at the caret (sorted), while it rests on one.
        let usage_marks: &[(Range<usize>, bool)] = doc.usage_marks.as_ref().filter(|m| selection.is_empty() && m.visible_for(doc.buffer.version, doc.sel.head)).map(|m| m.ranges.as_slice()).unwrap_or(&[]);
        let base_format = TextFormat { font_id: font.clone(), color: c.on_surface, ..Default::default() };
        let inlay_format = hint_format(&font, th);
        let show_ghost = doc.ghost_visible() && doc.completion.is_none() && !multi;
        let ghost_text = if show_ghost { doc.ghost.as_ref().map(|g| g.text.clone()).unwrap_or_default() } else { String::new() };
        let mut caret_rect = None;
        // The folded headers' chips: clicked to unfold.
        let mut unfold_clicked: Option<usize> = None;
        let visible_lines = m.rows.visible_lines(first, last);
        let (view_top, view_bottom) = (rect.min.y + viewport.min.y, rect.min.y + viewport.max.y);

        for &line in &visible_lines {
          let full_text = doc.buffer.line(line);
          let full_len = full_text.chars().count();
          let wrapped = doc.wrapped(line);
          for row in 0..wrapped.rows() {
            let last_row = row + 1 == wrapped.rows();
            let top = m.line_top(line) + row as f32 * row_height;
            if top + row_height < view_top || top > view_bottom {
                continue;
            }
            // The row's part of the line (all of it when not wrapping).
            let columns = wrapped.row_range(row, full_len);
            let byte_start = full_text.char_indices().nth(columns.start).map(|(b, _)| b).unwrap_or(full_text.len());
            let text: String = full_text.chars().skip(columns.start).take(columns.len()).collect();
            let line_start_char = rope.line_to_char(line) + columns.start;
            let line_len = text.chars().count();
            let line_start_byte = rope.line_to_byte(line) + byte_start;
            let line_end_byte = line_start_byte + text.len();
            let caret_here = line == caret_line && caret_column >= columns.start && (caret_column < columns.end || last_row);

            if doc.execution_line == Some(line + 1) {
                painter.rect_filled(Rect::from_min_size(pos2(clip.left(), top), vec2(clip.width(), row_height)), 0.0, Theme::alpha(c.warning, 0.22));
            } else if (line == caret_line && selection.is_empty() && !multi) || caret_lines.contains(&line) {
                painter.rect_filled(Rect::from_min_size(pos2(clip.left(), top), vec2(clip.width(), row_height)), 0.0, Theme::alpha(c.on_surface, 0.045));
            }

            // Highlighted text, with the inlay hints of the line.
            while span_index < spans.len() && spans[span_index].0.end <= line_start_byte {
                span_index += 1;
            }
            let mut colored: Vec<(Range<usize>, Color32, bool)> = Vec::new();
            let mut index = span_index;
            while index < spans.len() && spans[index].0.start < line_end_byte {
                let (range, token, italic) = &spans[index];
                colored.push((range.start.max(line_start_byte) - line_start_byte..range.end.min(line_end_byte) - line_start_byte, th.syntax(*token), *italic));
                index += 1;
            }
            let hints = row_hints(doc, rope.line_to_char(line), &columns, last_row);
            let job = line_job(&text, &hints, &colored, &base_format, &inlay_format);
            let galley = painter.layout_job(job);
            let x0 = m.text_left() + if row > 0 { wrapped.indent as f32 * char_width } else { 0.0 };
            let text_y = top + (row_height - galley.size().y.max(1.0)) / 2.0;
            let chip_line_hover = chip_hover.as_ref().filter(|h| h.0 == line).map(|h| h.1);
            // A folded documentation comment shows its summary in place of its first line, as Rider.
            let fold_summary = if last_row { doc.folded_at(line).and_then(|(start, end)| doc.fold_summary(start, end)) } else { None };
            let mut summary_chip: Option<Rect> = None;

            // Selection and find matches behind the text.
            let line_range = line_start_char..line_start_char + line_len;
            let paint_range = |range: &Range<usize>, color: Color32, extend: bool| {
                let start = range.start.max(line_range.start);
                let end = range.end.min(line_range.end);
                if start > end || range.end < line_range.start || range.start > line_range.end {
                    return;
                }
                let left = x0 + column_x(&galley, to_display(start - line_range.start, &hints));
                let mut right = x0 + column_x(&galley, to_display(end - line_range.start, &hints));
                if extend && last_row && range.end > line_range.end {
                    right += char_width * 0.6; // the line break is part of the selection
                }
                if right > left {
                    painter.rect_filled(Rect::from_min_max(pos2(left, top), pos2(right, top + row_height)), CornerRadius::same(2), color);
                }
            };
            for found in find_matches.iter().filter(|r| r.start <= line_range.end && r.end >= line_range.start) {
                paint_range(found, Theme::alpha(c.tertiary, 0.30), false);
            }
            for (placeholder, current) in template_ranges.iter().filter(|(r, _)| r.start <= line_range.end && r.end >= line_range.start) {
                paint_range(placeholder, super::editor_templates::placeholder_color(th, *current), false);
            }
            let first_usage = usage_marks.partition_point(|(r, _)| r.end < line_range.start);
            for (usage, write) in usage_marks[first_usage..].iter().take_while(|(r, _)| r.start <= line_range.end) {
                paint_range(usage, if *write { Theme::alpha(c.error, 0.17) } else { Theme::alpha(c.primary, if th.dark { 0.20 } else { 0.14 }) }, false);
            }
            // The selections of the carets on this line (sorted by start).
            let first_caret = all_carets.partition_point(|s| s.range().end < line_range.start);
            let line_carets = &all_carets[first_caret..all_carets.partition_point(|s| s.range().start <= line_range.end).max(first_caret)];
            for caret_selection in line_carets.iter().filter(|s| !s.is_empty()) {
                paint_range(&caret_selection.range(), Theme::alpha(c.primary, if th.dark { 0.34 } else { 0.26 }), true);
            }

            // Ghost suggestion: its first line is drawn at the caret and pushes the rest of
            // the line to the right; further lines are drawn in a box under the caret line.
            let ghost_first = (caret_here && show_ghost).then(|| ghost_text.split('\n').next().unwrap_or("").to_string()).filter(|g| !g.is_empty());
            if let Some(first) = ghost_first {
                let caret_x = x0 + column_x(&galley, to_display((caret_column - columns.start).min(line_len), &hints));
                let mut ghost_job = LayoutJob::default();
                ghost_job.append(&first, 0.0, TextFormat { font_id: font.clone(), color: Theme::alpha(c.on_surface_variant, 0.75), italics: true, ..Default::default() });
                let ghost_galley = painter.layout_job(ghost_job);
                let width = ghost_galley.size().x;
                let row = |left: f32, right: f32| Rect::from_min_max(pos2(left, top), pos2(right, top + row_height)).intersect(clip);
                let (before, after) = (painter.with_clip_rect(row(clip.left(), caret_x)), painter.with_clip_rect(row(caret_x + width, clip.right())));
                paint_chips(&before, &galley, &hints, pos2(x0, text_y), galley.size().y, chip_line_hover, th);
                paint_chips(&after, &galley, &hints, pos2(x0 + width, text_y), galley.size().y, chip_line_hover, th);
                before.galley(pos2(x0, text_y), galley.clone(), c.on_surface);
                painter.galley(pos2(caret_x, text_y), ghost_galley, c.on_surface_variant);
                after.galley(pos2(x0 + width, text_y), galley.clone(), c.on_surface);
            } else if let Some(summary) = &fold_summary {
                let indent = text.chars().take_while(|c| c.is_whitespace()).count();
                let left = x0 + column_x(&galley, to_display(indent, &hints));
                let marker = if text.trim_start().starts_with("//!") { "//!" } else { "///" };
                let summary_galley = painter.layout_no_wrap(format!("{marker} {summary}"), font.clone(), th.syntax(Token::Comment));
                let chip = Rect::from_min_size(pos2(left - char_width * 0.3, top + 1.0), vec2(summary_galley.size().x + char_width * 0.6, row_height - 2.0));
                painter.rect_filled(chip, CornerRadius::same(4), Theme::alpha(c.primary, 0.10));
                painter.galley(pos2(left, text_y), summary_galley, c.on_surface);
                summary_chip = Some(chip);
            } else {
                paint_chips(&painter, &galley, &hints, pos2(x0, text_y), galley.size().y, chip_line_hover, th);
                painter.galley(pos2(x0, text_y), galley.clone(), c.on_surface);
            }

            // Ctrl+hover link.
            if let Some(link) = link_word.as_ref().filter(|r| r.start >= line_range.start && r.end <= line_range.end) {
                let left = x0 + column_x(&galley, to_display(link.start - line_range.start, &hints));
                let right = x0 + column_x(&galley, to_display(link.end - line_range.start, &hints));
                let y = text_y + galley.size().y - 1.0;
                painter.line_segment([pos2(left, y), pos2(right, y)], Stroke::new(1.2, c.primary));
            }

            // Squiggles under diagnostics.
            for diagnostic in doc.diagnostics.iter().filter(|d| (d.range.start < line_range.end || (last_row && d.range.start == line_range.end)) && d.range.end >= line_range.start) {
                let start = diagnostic.range.start.max(line_range.start) - line_range.start;
                let end = (diagnostic.range.end.min(line_range.end) - line_range.start).max(start);
                let left = x0 + column_x(&galley, to_display(start, &hints));
                let right = (x0 + column_x(&galley, to_display(end, &hints))).max(left + char_width);
                squiggle(&painter, left, right, top + row_height - 2.5, th.severity(diagnostic.severity));
            }
            for mark in doc.marks.iter().filter(|m| m.range.start < line_range.end && m.range.end > line_range.start) {
                let start = mark.range.start.max(line_range.start) - line_range.start;
                let end = (mark.range.end.min(line_range.end) - line_range.start).max(start);
                let (left, right) = (x0 + column_x(&galley, to_display(start, &hints)), x0 + column_x(&galley, to_display(end, &hints)));
                super::analysis::paint_mark(&painter, th, mark.kind, Rect::from_min_max(pos2(left, top), pos2(right, top + row_height)));
            }

            if caret_here {
                let x = x0 + column_x(&galley, to_display((caret_column - columns.start).min(line_len), &hints));
                caret_rect = Some(Rect::from_min_size(pos2(x - 1.0, top + 1.0), vec2(2.0, row_height - 2.0)));
            }
            for (index, other) in line_carets.iter().enumerate() {
                if first_caret + index == primary_caret || other.head < line_range.start || other.head > line_range.end || (!last_row && other.head == line_range.end) {
                    continue;
                }
                let x = x0 + column_x(&galley, to_display(other.head - line_range.start, &hints));
                extra_carets.push(Rect::from_min_size(pos2(x - 1.0, top + 1.0), vec2(2.0, row_height - 2.0)));
            }
            if !last_row {
                continue;
            }
            // A folded region: a chip after its first line (a click unfolds, hovering shows the
            // hidden lines).
            let mut after_x = x0 + galley.size().x;
            if let Some((start, end)) = doc.folded_at(line) {
                let chip = match summary_chip {
                    // The summary is the chip.
                    Some(chip) => chip,
                    None => {
                        let label = doc.fold_chip(start, end);
                        let chip_galley = painter.layout_no_wrap(label, font.clone(), c.on_surface_variant);
                        let chip = Rect::from_min_size(pos2(after_x + char_width * 0.6, top + 2.0), vec2(chip_galley.size().x + char_width, row_height - 4.0));
                        painter.rect_filled(chip, CornerRadius::same(4), Theme::alpha(c.primary, 0.14));
                        painter.galley(pos2(chip.left() + char_width * 0.5, chip.center().y - chip_galley.size().y / 2.0), chip_galley, c.on_surface_variant);
                        chip
                    }
                };
                let chip_hit = ui.interact(chip, editor_id.with(("fold-chip", line)), Sense::click());
                if chip_hit.hovered() {
                    painter.rect_filled(chip, CornerRadius::same(4), Theme::alpha(c.primary, 0.12));
                }
                if chip_hit.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                let preview = doc.fold_preview(start, end, 20);
                let chip_hit = chip_hit.on_hover_ui(|ui| {
                    ui.label(egui::RichText::new(preview).font(widgets::mono((th.editor_font_size - 1.0).max(10.0))).color(c.on_surface));
                });
                if chip_hit.clicked() {
                    unfold_clicked = Some(line);
                }
                after_x = chip.right();
            }
            if !doc.inline_values.is_empty() {
                super::debug_editor::paint_inline_values(&painter, th, &font, pos2(after_x, top), row_height, line + 1, &doc.inline_values);
            }
          }
        }

        // Remaining lines of a multi-line ghost suggestion.
        let ghost_rest: Vec<&str> = if show_ghost { ghost_text.split('\n').skip(1).collect() } else { Vec::new() };
        if !ghost_rest.is_empty() {
            let top = m.line_top(caret_line) + m.line_height(caret_line);
            let format = TextFormat { font_id: font.clone(), color: Theme::alpha(c.on_surface_variant, 0.75), italics: true, ..Default::default() };
            let galleys: Vec<_> = ghost_rest
                .iter()
                .map(|text| {
                    let mut job = LayoutJob::default();
                    job.append(text, 0.0, format.clone());
                    painter.layout_job(job)
                })
                .collect();
            let width = galleys.iter().map(|g| g.size().x).fold(0.0, f32::max) + 16.0;
            let area = Rect::from_min_size(pos2(m.text_left() - 6.0, top), vec2(width + 6.0, galleys.len() as f32 * row_height));
            painter.rect_filled(area, CornerRadius::same(4), c.surface_container);
            for (index, ghost) in galleys.into_iter().enumerate() {
                let y = top + index as f32 * row_height + (row_height - ghost.size().y.max(1.0)) / 2.0;
                painter.galley(pos2(m.text_left(), y), ghost, c.on_surface_variant);
            }
        }

        // Caret.
        if let Some(caret) = caret_rect {
            doc.caret_screen = Some(caret);
            if focused {
                // The caret blinks while the window has the focus; behind another application it
                // stays on, and nothing is redrawn for it (each blink redraws the whole window).
                let window_focused = ui.input(|i| i.focused);
                let blink = !window_focused || ((now - doc.caret_moved_at) % 1.1) < 0.6;
                if blink {
                    painter.rect_filled(caret, 1.0, c.primary);
                    for other in &extra_carets {
                        painter.rect_filled(*other, 1.0, c.primary);
                    }
                }
                if window_focused {
                    ui.ctx().request_repaint_after_secs(0.55);
                }
                ui.ctx().output_mut(|o| {
                    o.ime = Some(egui::output::IMEOutput { rect, cursor_rect: caret, purpose: Default::default(), should_interrupt_composition: false });
                });
            }
        } else {
            doc.caret_screen = None;
        }

        // Code Vision: usages, implementations… in a band above each declaration.
        if !m.lens_lines.is_empty() {
            let lens_font = FontId::new((th.editor_font_size * 0.8).max(10.5), egui::FontFamily::Proportional);
            for lens in doc.lenses.iter().filter(|l| (first..=last + 1).contains(&l.line.saturating_sub(1)) && !m.rows.is_hidden(l.line.saturating_sub(1))) {
                let line = lens.line - 1;
                let band = Rect::from_min_size(pos2(m.text_left(), m.line_top(line) - lens_height), vec2(clip.right() - m.text_left(), lens_height));
                let mut x = m.text_left() + lens.column as f32 * char_width;
                for (index, item) in lens.items.iter().enumerate() {
                    if index > 0 {
                        painter.text(pos2(x + 6.0, band.center().y), Align2::CENTER_CENTER, "·", lens_font.clone(), Theme::alpha(c.outline, 0.8));
                        x += 12.0;
                    }
                    let label = lens_label(&item.label());
                    let galley = painter.layout_no_wrap(label.clone(), lens_font.clone(), c.outline);
                    let item_rect = Rect::from_min_size(pos2(x, band.center().y - galley.size().y / 2.0), galley.size());
                    let hit = ui.interact(item_rect.expand2(vec2(2.0, 1.0)), editor_id.with(("lens", line, index)), Sense::click());
                    let hovered = hit.hovered() && !item.targets.is_empty();
                    let color = if hovered { c.primary } else { Theme::alpha(c.on_surface_variant, 0.75) };
                    painter.galley_with_override_text_color(item_rect.min, galley, color);
                    if hovered {
                        painter.hline(item_rect.x_range(), item_rect.bottom(), Stroke::new(1.0, c.primary));
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    if hit.clicked() {
                        actions.push(EditorAction::ShowLocations { title: format!("{} — {}", lens.name, label), targets: item.targets.clone() });
                    }
                    x = item_rect.right();
                }
            }
        }

        // Gutter, painted last so it stays put while scrolling horizontally.
        let gutter_rect = Rect::from_min_max(pos2(clip.left(), clip.top()), pos2(clip.left() + gutter - 8.0, clip.bottom()));
        painter.rect_filled(gutter_rect, 0.0, c.surface);
        let chevron_x = gutter_rect.right() - 17.0;
        for &line in &visible_lines {
            let top = m.line_top(line);
            let color = if line == caret_line { c.on_surface } else { Theme::alpha(c.on_surface_variant, 0.6) };
            painter.text(pos2(gutter_rect.right() - 10.0 - FOLD_COLUMN, top + row_height / 2.0), Align2::RIGHT_CENTER, (line + 1).to_string(), font.clone(), color);
            let folded = doc.folded_at(line).is_some();
            let region = all_chevrons && regions.get(regions.partition_point(|r| r.start < line)).is_some_and(|r| r.start == line);
            if folded || region {
                let hovered = response.hover_pos().is_some_and(|p| (p.x - chevron_x).abs() <= 8.0 && p.y >= top && p.y < top + row_height);
                let color = if hovered { c.primary } else if folded { c.on_surface_variant } else { Theme::alpha(c.on_surface_variant, 0.7) };
                paint_chevron(&painter, pos2(chevron_x, top + row_height / 2.0), folded, color);
                if hovered {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
            }
            let line_start = rope.line_to_char(line);
            let line_end = line_start + doc.buffer.line_len(line);
            let marker = pos2(gutter_rect.left() + 10.0, top + row_height / 2.0);
            if doc.breakpoints.contains(&(line + 1)) {
                super::debug_editor::paint_breakpoint(&painter, marker, th, doc.breakpoint_marks.get(&(line + 1)));
            } else if let Some(worst) = doc.diagnostics.iter().filter(|d| d.range.start <= line_end && d.range.end >= line_start).map(|d| d.severity).min() {
                // A thin bar, so problems are not mistaken for breakpoints.
                painter.rect_filled(Rect::from_min_size(pos2(gutter_rect.left() + 1.0, top + 2.0), vec2(3.0, row_height - 4.0)), 1.5, th.severity(worst));
            }
            if doc.execution_line == Some(line + 1) {
                painter.text(marker, Align2::CENTER_CENTER, icons::ARROW_RIGHT, widgets::icon_font(20.0), c.warning);
            }
            if doc.bookmarks.contains(&line) {
                super::bookmarks::paint_ribbon(&painter, pos2(gutter_rect.left() + 26.0 + test_column, top + row_height / 2.0), (row_height * 0.62).min(13.0), c.primary);
            }
        }
        // Lines changed since Git's HEAD: bars between the line numbers and the code.
        for mark in doc.git_marks.iter() {
            use crate::core::gitbridge::LineChangeKind;
            let x = gutter_rect.right() - 6.0;
            let color = match mark.kind {
                LineChangeKind::Added => c.success,
                LineChangeKind::Modified => c.info,
                LineChangeKind::Deleted => c.error,
            };
            let rect = if mark.kind == LineChangeKind::Deleted {
                if mark.line < first || mark.line > last + 1 || m.rows.is_hidden(mark.line) {
                    continue;
                }
                let y = m.line_top(mark.line);
                painter.add(egui::Shape::convex_polygon(vec![pos2(x - 1.0, y - 4.0), pos2(x + 4.0, y), pos2(x - 1.0, y + 4.0)], color, Stroke::NONE));
                Rect::from_center_size(pos2(x + 1.0, y), vec2(8.0, 8.0))
            } else {
                let (start, end) = (mark.line.max(first), (mark.line + mark.count).min(last + 1));
                if start >= end {
                    continue;
                }
                // Line by line, so the Code Vision bands between them stay clear.
                for line in m.rows.visible_lines(start, end - 1) {
                    painter.rect_filled(Rect::from_min_max(pos2(x, m.line_top(line) + 1.0), pos2(x + 3.0, m.line_top(line) + m.line_height(line) - 1.0)), 1.0, color);
                }
                let last_shown = m.rows.shown_line(end - 1);
                Rect::from_min_max(pos2(x, m.line_top(start)), pos2(x + 3.0, m.line_top(last_shown) + m.line_height(last_shown)))
            };
            if response.hover_pos().is_some_and(|p| rect.expand2(vec2(4.0, 0.0)).contains(p)) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                if response.clicked() {
                    actions.push(EditorAction::GitMark { line: mark.line });
                }
            }
        }
        super::coverage::paint_gutter(ui, &painter, th, doc, gutter_rect, first, last, &|line| (!m.rows.is_hidden(line)).then(|| (m.line_top(line), m.line_height(line))));
        // Breakpoint column under the pointer, as in Rider: a hand cursor and a ghost breakpoint
        // on the line a click would set it on (a stronger ring when the click would remove one).
        if let Some(pos) = response.hover_pos().filter(|p| gutter_rect.contains(*p) && !response.dragged() && !in_lens(doc, *p)) {
            let on_test_mark = test_column > 0.0 && (pos.x - (gutter_rect.left() + 28.0)).abs() <= 9.0 && {
                let line = m.line_at(pos.y - m.origin.y, line_count) + 1;
                doc.test_marks.iter().any(|mark| mark.line == line) || run_marks.iter().any(|mark| mark.line + 1 == line)
            };
            let line = m.line_at(pos.y - m.origin.y, line_count);
            let on_chevron = (pos.x - chevron_x).abs() <= 8.0;
            if !on_test_mark && !on_chevron && (first..=last).contains(&line) {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                let marker = pos2(gutter_rect.left() + 10.0, m.line_top(line) + row_height / 2.0);
                if doc.breakpoints.contains(&(line + 1)) {
                    painter.circle_stroke(marker, 7.5, Stroke::new(1.5, Theme::alpha(c.error, 0.55)));
                    if let Some(mark) = doc.breakpoint_marks.get(&(line + 1)).filter(|m| !m.tooltip.is_empty()) {
                        response.clone().on_hover_text_at_pointer(&mark.tooltip);
                    }
                } else {
                    painter.circle_filled(marker, 5.5, Theme::alpha(c.error, 0.35));
                }
            }
        }
        // Run icons of the tests, between the breakpoints and the line numbers.
        if test_column > 0.0 {
            let mut run: Option<Vec<String>> = None;
            for mark in doc.test_marks.iter().filter(|mark| mark.line >= first + 1 && mark.line <= last + 1 && !m.rows.is_hidden(mark.line - 1)) {
                let center = pos2(gutter_rect.left() + 28.0, m.line_top(mark.line - 1) + row_height / 2.0);
                let rect = Rect::from_center_size(center, vec2(18.0, row_height.min(20.0)));
                let hit = ui.interact(rect, editor_id.with(("test-mark", mark.line)), Sense::click());
                let (glyph, color) = match mark.outcome {
                    crate::core::unittest::Outcome::NotRun => (icons::PLAY_ARROW, c.success),
                    outcome => (super::unittests::outcome_glyph(outcome), super::unittests::outcome_color(th, outcome)),
                };
                if hit.hovered() {
                    painter.rect_filled(rect.expand(1.0), 5.0, Theme::alpha(c.on_surface, 0.10));
                }
                let glyph = if hit.hovered() { icons::PLAY_ARROW } else { glyph };
                let color = if hit.hovered() { c.success } else { color };
                painter.text(center, Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), color);
                let tip = match mark.outcome {
                    crate::core::unittest::Outcome::NotRun => trf("Run '{0}'", &[&mark.title]),
                    outcome => trf("Run '{0}'  ·  last result: {1}", &[&mark.title, &tr(outcome.label()).to_lowercase()]),
                };
                super::debug_editor::test_mark_menu(&hit, th, &mark.ids, doc.is_csharp(), &mut actions);
                if hit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                    run = Some(mark.ids.clone());
                }
            }
            if let Some(ids) = run {
                actions.push(EditorAction::RunTests { ids });
            }
            // An .http file's requests, a .proto file's rpcs.
            for mark in run_marks.iter().filter(|mark| (first..=last).contains(&mark.line) && !m.rows.is_hidden(mark.line)) {
                let center = pos2(gutter_rect.left() + 28.0, m.line_top(mark.line) + row_height / 2.0);
                let rect = Rect::from_center_size(center, vec2(18.0, row_height.min(20.0)));
                let hit = ui.interact(rect, editor_id.with(("run-mark", mark.line)), Sense::click());
                if hit.hovered() {
                    painter.rect_filled(rect.expand(1.0), 5.0, Theme::alpha(c.on_surface, 0.10));
                }
                let (glyph, color, tip) = if mark.rpc {
                    (icons::API, c.primary, trf("New gRPC request for {0}", &[&mark.title]))
                } else {
                    (icons::PLAY_ARROW, c.success, trf("Send '{0}'{1}", &[&mark.title, if doc.language == Language::Http { " (Ctrl+Enter)" } else { "" }]))
                };
                painter.text(center, Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), color);
                if hit.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip).clicked() {
                    actions.push(if mark.rpc { EditorAction::NewGrpcRequest { line: mark.line } } else { EditorAction::SendRequest { line: mark.line } });
                }
            }
        }

        // Sticky lines: headers of the enclosing blocks stay pinned at the top while scrolling.
        let top_line = {
            let line = m.line_at(viewport.min.y, line_count);
            if m.line_offset(line) - m.lens_height_of(line) < viewport.min.y - 0.5 { line + 1 } else { line }
        };
        let sticky = if top_line > 0 { doc.sticky_lines(top_line, 5) } else { Vec::new() };
        if !sticky.is_empty() {
            let area = Rect::from_min_size(clip.min, vec2(clip.width(), sticky.len() as f32 * row_height));
            painter.rect_filled(area, 0.0, c.surface_container_low);
            for (index, row) in sticky.iter().enumerate() {
                let y = clip.top() + index as f32 * row_height;
                let text = doc.buffer.line(*row);
                let line_start_byte = doc.buffer.rope.line_to_byte(*row);
                let spans = doc.line_highlights(*row);
                let mut job = LayoutJob::default();
                let mut cursor = 0usize;
                for (range, token) in &spans {
                    let start = range.start.saturating_sub(line_start_byte).min(text.len());
                    let end = range.end.saturating_sub(line_start_byte).min(text.len());
                    if start > cursor && text.is_char_boundary(cursor) && text.is_char_boundary(start) {
                        job.append(&text[cursor..start], 0.0, base_format.clone());
                        cursor = start;
                    }
                    if end > cursor && text.is_char_boundary(cursor) && text.is_char_boundary(end) {
                        job.append(&text[cursor..end], 0.0, TextFormat { color: th.syntax(*token), ..base_format.clone() });
                        cursor = end;
                    }
                }
                if cursor < text.len() && text.is_char_boundary(cursor) {
                    job.append(&text[cursor..], 0.0, base_format.clone());
                }
                let galley = painter.layout_job(job);
                let row_rect = Rect::from_min_size(pos2(clip.left(), y), vec2(clip.width(), row_height));
                let hit = ui.interact(row_rect, editor_id.with(("sticky", index)), Sense::click());
                if hit.hovered() {
                    painter.rect_filled(row_rect, 0.0, th.hover());
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                painter.galley(pos2(m.text_left(), y + (row_height - galley.size().y.max(1.0)) / 2.0), galley, c.on_surface);
                painter.rect_filled(Rect::from_min_max(row_rect.min, pos2(clip.left() + gutter - 8.0, row_rect.bottom())), 0.0, c.surface_container_low);
                painter.text(pos2(clip.left() + gutter - 18.0 - FOLD_COLUMN, y + row_height / 2.0), Align2::RIGHT_CENTER, (row + 1).to_string(), font.clone(), Theme::alpha(c.on_surface_variant, 0.6));
                if hit.clicked() {
                    let indent = text.chars().take_while(|c| c.is_whitespace()).count();
                    doc.goto(row + 1, indent, 0);
                }
            }
            // Separator and a soft shadow under the pinned rows.
            painter.hline(clip.x_range(), area.bottom(), Stroke::new(1.0, c.outline_variant));
            painter.rect_filled(Rect::from_min_size(pos2(clip.left(), area.bottom() + 1.0), vec2(clip.width(), 3.0)), 0.0, Theme::alpha(egui::Color32::BLACK, if th.dark { 0.25 } else { 0.06 }));
        }

        if let Some(line) = unfold_clicked {
            doc.unfold(line);
            doc.request_focus = true;
        }

        // Keep the caret in view after it moved.
        if doc.reveal {
            let caret_row = doc.wrapped(caret_line).row_of(caret_column);
            let top = m.line_top(caret_line) + caret_row as f32 * row_height;
            let x = if wrap { m.text_left() } else { m.text_left() + caret_column as f32 * char_width };
            let target = Rect::from_min_max(pos2(x - gutter - char_width * 4.0, top - row_height * 2.0), pos2(x + char_width * 8.0, top + row_height * 3.0));
            let visible = Rect::from_min_size(rect.min + viewport.min.to_vec2(), viewport.size());
            if !visible.contains_rect(Rect::from_min_max(pos2(x - gutter, top), pos2(x + char_width * 2.0, top + row_height))) {
                ui.scroll_to_rect(target, None);
            }
            doc.reveal = false;
        }
    })).inner;
    if minimap {
        // Left of the vertical scroll bar, which floats over the code too.
        let bar = ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_inner_margin + ui.spacing().scroll.bar_outer_margin;
        let right = available.right() - bar;
        let map = Rect::from_min_max(pos2(right - MINIMAP_WIDTH, available.top()), pos2(right, available.bottom()));
        let rows = doc.current_rows();
        minimap_view(ui, th, doc, map, &scroll, row_height, &rows, lens_height, editor_id);
    }

    actions.extend(popups(ui, th, doc, row_height));
    // A method was completed: its parameters (and overloads) are shown, Tab fills them.
    if let Some(open) = doc.call_opened.take() {
        if open > 0 && doc.buffer.char(open) == Some('(') {
            doc.arguments = Some(ArgumentSession { open });
            if lsp_ready {
                actions.push(EditorAction::SignatureHelp);
            }
        }
    }
    if let Some(item) = doc.resolve_after_accept.take() {
        if lsp_ready {
            actions.push(EditorAction::ResolveAccepted { item });
        }
    }
    super::editor_folding::bench_end(ui, bench);
    actions
}

/// A signature coloured as code, its active parameter (char range) in bold on a light
/// background.
fn signature_job(th: &Theme, label: &str, active: Option<(usize, usize)>, language: Language, width: f32) -> LayoutJob {
    let code = crate::core::docs::Code::new(label, language);
    let text = code.text.as_str();
    let mut colors = vec![th.c.on_surface; text.len()];
    for (range, token) in &code.spans {
        let end = range.end.min(colors.len());
        for byte in range.start.min(end)..end {
            colors[byte] = th.syntax(*token);
        }
    }
    let byte_of = |char_index: usize| text.char_indices().nth(char_index).map(|(i, _)| i).unwrap_or(text.len());
    let active = active.map(|(a, b)| byte_of(a)..byte_of(b)).filter(|r| r.start < r.end);
    let style = |byte: usize| (colors[byte], active.as_ref().is_some_and(|r| r.contains(&byte)));
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: width, ..Default::default() }, ..Default::default() };
    let starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let mut i = 0;
    while i < starts.len() {
        let current = style(starts[i]);
        let mut j = i + 1;
        while j < starts.len() && style(starts[j]) == current {
            j += 1;
        }
        let end = starts.get(j).copied().unwrap_or(text.len());
        let (color, bold) = current;
        let format = TextFormat {
            font_id: if bold { FontId::new(12.5, super::theme::mono_bold()) } else { widgets::mono(12.5) },
            color,
            background: if bold { Theme::alpha(th.c.primary, 0.18) } else { Color32::TRANSPARENT },
            ..Default::default()
        };
        job.append(&text[starts[i]..end], 0.0, format);
        i = j;
    }
    job
}

/// The next (or previous) overload of the parameter info, remembered as the user's choice.
fn step_overload(help: &mut SignatureHelp, next: bool) {
    let count = help.signatures.len().max(1);
    help.active_signature = if next { (help.active_signature + 1) % count } else { (help.active_signature + count - 1) % count };
    help.active_parameter = 0;
    help.chosen = Some(help.active_signature);
}

/// The fixes and refactorings offered at the caret, fixes first (Alt+Enter).
fn context_actions(doc: &Doc) -> Vec<crate::core::lsp::CodeAction> {
    let Some(items) = doc.code_actions.as_ref().filter(|c| c.version == doc.buffer.version).and_then(|c| c.items.clone()) else { return Vec::new() };
    let (mut fixes, others): (Vec<_>, Vec<_>) = items.into_iter().partition(|a| a.is_fix());
    fixes.extend(others);
    fixes
}

const MINIMAP_WIDTH: f32 = 100.0;

/// Width of the gutter's fold chevrons column, between the line numbers and the Git marks.
const FOLD_COLUMN: f32 = 16.0;

/// A fold chevron of the gutter: pointing down (a region that can be folded) or right (folded).
fn paint_chevron(painter: &egui::Painter, center: Pos2, folded: bool, color: Color32) {
    let s = 3.5;
    let points = if folded { vec![center + vec2(-s * 0.5, -s), center + vec2(s * 0.5, 0.0), center + vec2(-s * 0.5, s)] } else { vec![center + vec2(-s, -s * 0.5), center + vec2(0.0, s * 0.5), center + vec2(s, -s * 0.5)] };
    painter.add(egui::Shape::line(points, Stroke::new(1.4, color)));
}

/// The minimap: the whole file in small (2 px a line, a pixel a character), the part on screen
/// framed, the problems marked at its edge. A click or a drag scrolls the code there. Files
/// taller than it scroll with the view. It lies over the code, as opaque as the setting says.
#[allow(clippy::too_many_arguments)]
fn minimap_view(ui: &mut Ui, th: &Theme, doc: &mut Doc, map: Rect, scroll: &egui::scroll_area::ScrollAreaOutput<()>, row_height: f32, rows: &crate::core::visual_rows::VisualRows, lens_height: f32, editor_id: Id) {
    let c = th.c;
    let line_count = doc.buffer.line_count().max(1);
    let line_h = 2.0_f32;
    let offset = scroll.state.clamped_offset().y;
    let view_h = scroll.inner_rect.height();
    let total = (scroll.content_size.y - view_h).max(1.0);
    // The map shows every line; the view's offsets follow its folds and wrapped rows.
    let line_offset = |line: usize| rows.y_of(line, row_height, lens_height);
    let line_at = |y: f32| rows.line_at_y(y, row_height, lens_height).0;
    let capacity = ((map.height() - 8.0) / line_h).max(1.0) as usize;
    let first_shown = line_at(offset);
    let last_shown = line_at(offset + view_h).max(first_shown);
    let map_first = if line_count <= capacity { 0 } else { ((offset / total).clamp(0.0, 1.0) * (line_count - capacity) as f32) as usize };
    let map_last = (map_first + capacity).min(line_count);

    let response = ui.interact(map, editor_id.with("minimap"), Sense::click_and_drag());
    let painter = ui.painter_at(map);
    let opacity = MINIMAP_OPACITY.load(std::sync::atomic::Ordering::Relaxed).min(100) as f32 / 100.0;
    // The code behind shows through; the bars stay readable even when the map is see-through.
    painter.rect_filled(map, 0.0, Theme::alpha(c.surface, opacity));
    let bars = 0.7 * (0.45 + 0.55 * opacity);
    painter.vline(map.left(), map.y_range(), Stroke::new(1.0, Theme::alpha(c.outline_variant, 0.6 * opacity)));
    let top = map.top() + 4.0;
    let left = map.left() + 6.0;

    // The code: a bar per word, in the colour of its token.
    let spans = doc.minimap_highlights(map_first, map_last.saturating_sub(1));
    let tab = doc.indent.chars().count().max(1);
    let max_columns = ((map.width() - 10.0) / 1.0) as usize;
    for line in map_first..map_last {
        let y = top + (line - map_first) as f32 * line_h;
        let text = doc.buffer.line(line);
        let line_byte = doc.buffer.rope.line_to_byte(line);
        let mut column = 0usize;
        let mut word: Option<(usize, usize)> = None; // (column, byte) where it starts
        let paint = |from: (usize, usize), to_column: usize| {
            if from.0 >= max_columns {
                return;
            }
            let byte = line_byte + from.1;
            let index = spans.partition_point(|(range, _)| range.end <= byte);
            let color = spans.get(index).filter(|(range, _)| range.start <= byte).map(|(_, token)| th.syntax(*token)).unwrap_or(c.on_surface);
            let width = (to_column.min(max_columns) - from.0) as f32;
            painter.rect_filled(Rect::from_min_size(pos2(left + from.0 as f32, y), vec2(width, line_h - 0.6)), 0.0, Theme::alpha(color, bars));
        };
        for (byte, ch) in text.char_indices() {
            if ch.is_whitespace() {
                if let Some(start) = word.take() {
                    paint(start, column);
                }
                column += if ch == '\t' { tab } else { 1 };
            } else {
                if word.is_none() {
                    word = Some((column, byte));
                }
                column += 1;
            }
        }
        if let Some(start) = word {
            paint(start, column);
        }
    }

    // The part on screen.
    let frame_top = top + (first_shown as f32 - map_first as f32) * line_h;
    let frame = Rect::from_min_max(pos2(map.left() + 1.0, frame_top), pos2(map.right(), frame_top + ((last_shown - first_shown + 1) as f32 * line_h).max(6.0)));
    painter.rect_filled(frame, 0.0, Theme::alpha(c.on_surface, if response.hovered() || response.dragged() { 0.13 } else { 0.07 }));

    // Folded lines, dimmed.
    for hidden in rows.hidden_in(map_first..map_last) {
        let (from, to) = (hidden.start.max(map_first), hidden.end.min(map_last));
        if to > from {
            let rect = Rect::from_min_max(pos2(map.left() + 1.0, top + (from - map_first) as f32 * line_h), pos2(map.right(), top + (to - map_first) as f32 * line_h));
            painter.rect_filled(rect, 0.0, Theme::alpha(c.surface, 0.6 * opacity.max(0.5)));
        }
    }

    // Problems and the caret line at the right edge.
    let caret_line = doc.buffer.line_col(doc.sel.head).0;
    if (map_first..map_last).contains(&caret_line) {
        let y = top + (caret_line - map_first) as f32 * line_h;
        painter.rect_filled(Rect::from_min_size(pos2(map.left() + 1.0, y), vec2(map.width() - 1.0, line_h)), 0.0, Theme::alpha(c.primary, 0.35));
    }
    for diagnostic in &doc.diagnostics {
        let line = diagnostic.line.saturating_sub(1);
        if (map_first..map_last).contains(&line) {
            let y = top + (line - map_first) as f32 * line_h;
            painter.rect_filled(Rect::from_min_size(pos2(map.right() - 5.0, y - 1.0), vec2(4.0, line_h + 2.0)), 1.0, th.severity(diagnostic.severity));
        }
    }
    // The usages of the symbol at the caret, beside the problems.
    if let Some(marks) = doc.usage_marks.as_ref().filter(|m| doc.sel.is_empty() && m.visible_for(doc.buffer.version, doc.sel.head)) {
        for (line, write) in marks.lines.iter().filter(|(l, _)| (map_first..map_last).contains(l)) {
            let y = top + (line - map_first) as f32 * line_h;
            painter.rect_filled(Rect::from_min_size(pos2(map.right() - 11.0, y - 0.5), vec2(5.0, line_h + 1.0)), 1.0, if *write { c.error } else { c.primary });
        }
    }

    // A click or a drag: the code there, centred.
    if let Some(pos) = response.interact_pointer_pos().filter(|_| response.clicked() || response.dragged()) {
        let target = if line_count <= capacity {
            let line = (map_first + ((pos.y - top) / line_h).max(0.0) as usize).min(line_count - 1);
            line_offset(line) - view_h / 2.0
        } else {
            ((pos.y - map.top()) / map.height()).clamp(0.0, 1.0) * total
        };
        doc.scroll_to_y = Some(target.clamp(0.0, total));
        ui.ctx().request_repaint();
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
    }
}

fn squiggle(painter: &egui::Painter, left: f32, right: f32, y: f32, color: Color32) {
    let step = 2.5;
    let mut points = Vec::new();
    let mut x = left;
    let mut up = true;
    while x <= right + 0.1 {
        points.push(pos2(x, if up { y - 1.5 } else { y + 1.0 }));
        up = !up;
        x += step;
    }
    if points.len() >= 2 {
        painter.line(points, Stroke::new(1.2, color));
    }
}

fn handle_keys(ui: &mut Ui, doc: &mut Doc, actions: &mut Vec<EditorAction>, lsp_ready: bool, page: isize) {
    let events = ui.input(|i| i.events.clone());
    let intelligent = lsp_ready;
    for event in events {
        match event {
            Event::Text(text) | Event::Ime(egui::ImeEvent::Commit(text)) => {
                if text.is_empty() || text.chars().any(|c| c.is_control()) {
                    continue;
                }
                // Typing what the ghost suggests keeps the rest of the suggestion.
                let follows_ghost = doc.ghost_visible() && doc.ghost.as_ref().map(|g| g.text.starts_with(text.as_str())).unwrap_or(false);
                if !doc.extra.is_empty() {
                    doc.ghost = None;
                    doc.each_caret(true, |doc| doc.type_char(&text));
                } else if follows_ghost {
                    doc.insert(&text, true);
                    if let Some(ghost) = &mut doc.ghost {
                        ghost.text = ghost.text[text.len()..].to_string();
                        ghost.at = doc.sel.head;
                        ghost.version = doc.buffer.version;
                    }
                    if doc.ghost.as_ref().map(|g| g.text.is_empty()).unwrap_or(false) {
                        doc.ghost = None;
                    }
                } else {
                    doc.ghost = None;
                    doc.type_char(&text);
                }
                let typed = text.chars().last().unwrap_or(' ');
                if doc.completion.is_some() {
                    if Buffer::is_word_char(typed) {
                        doc.update_completion_filter();
                    } else {
                        doc.completion = None;
                    }
                }
                // Markdown: the files and headings a link can lead to, after `](`, `/` and `#`.
                if doc.language == Language::Markdown && matches!(typed, '(' | '/' | '#') {
                    doc.md_complete();
                }
                // Completion pops up while typing: after a `.`, and once per identifier as soon
                // as its first letter is typed (again later in the word if nothing was offered).
                if doc.completes_while_typing() {
                    if let Some(trigger) = doc.member_trigger(typed) {
                        actions.push(EditorAction::Complete { trigger: Some(trigger) });
                    } else if Buffer::is_word_char(typed) && doc.completion.is_none() {
                        let word = doc.buffer.word_range(doc.sel.head);
                        let first = doc.buffer.char(word.start).unwrap_or('0');
                        if !first.is_ascii_digit() && doc.completion_word != Some(word.start) {
                            doc.completion_word = Some(word.start);
                            actions.push(EditorAction::Complete { trigger: None });
                        }
                    }
                }
                if intelligent {
                    if matches!(typed, '(' | ',') {
                        actions.push(EditorAction::SignatureHelp);
                    } else if typed == ')' {
                        doc.signature = None;
                    }
                }
            }
            Event::Copy => {
                ui.ctx().copy_text(doc.copy_text());
            }
            Event::Cut => {
                let text = doc.cut();
                ui.ctx().copy_text(text);
            }
            Event::Paste(text) => {
                doc.completion = None;
                // Markdown: a URL pasted over selected text makes a link of it.
                if !(doc.language == Language::Markdown && doc.md_paste_link(&text)) {
                    doc.paste(&text);
                }
            }
            Event::Key { key, pressed: true, modifiers, .. } => {
                let (ctrl, shift, alt) = (modifiers.command, modifiers.shift, modifiers.alt);

                // The Alt+Enter list takes navigation keys while it is open; another key closes it.
                if let Some(selected) = doc.actions_popup {
                    let items = context_actions(doc);
                    let count = items.len().max(1);
                    let handled = match key {
                        Key::ArrowDown => {
                            doc.actions_popup = Some((selected + 1) % count);
                            true
                        }
                        Key::ArrowUp => {
                            doc.actions_popup = Some((selected + count - 1) % count);
                            true
                        }
                        Key::Enter | Key::Tab => {
                            if let Some(action) = items.get(selected).filter(|_| !doc.read_only) {
                                actions.push(EditorAction::ApplyCodeAction { action: action.clone() });
                            }
                            doc.actions_popup = None;
                            true
                        }
                        Key::Escape => {
                            doc.actions_popup = None;
                            true
                        }
                        _ => {
                            doc.actions_popup = None;
                            false
                        }
                    };
                    if handled {
                        continue;
                    }
                }

                // Alt+Up / Alt+Down: the overloads of the method selected in the list.
                if alt && matches!(key, Key::ArrowUp | Key::ArrowDown) && doc.completion.is_some() {
                    if let Some(action) = doc.step_completion_overload(key == Key::ArrowDown) {
                        actions.push(action);
                    }
                    continue;
                }

                // The completion list takes navigation keys while it is open.
                if let Some(completion) = &mut doc.completion {
                    let count = completion.filtered.len();
                    let handled = match key {
                        Key::ArrowDown => {
                            completion.selected = (completion.selected + 1) % count;
                            true
                        }
                        Key::ArrowUp => {
                            completion.selected = (completion.selected + count - 1) % count;
                            true
                        }
                        Key::PageDown => {
                            completion.selected = (completion.selected + COMPLETION_ROWS).min(count - 1);
                            true
                        }
                        Key::PageUp => {
                            completion.selected = completion.selected.saturating_sub(COMPLETION_ROWS);
                            true
                        }
                        Key::Enter | Key::Tab => {
                            let (before, length) = (doc.sel, doc.buffer.len_chars());
                            let template_item = completion.filtered.get(completion.selected).is_some_and(|&i| super::editor_templates::template_of(&completion.items[i]).is_some());
                            doc.accept_completion();
                            // In a live template, Tab also goes on to the next placeholder.
                            if key == Key::Tab && doc.template.is_some() && !template_item {
                                doc.template_after_edit(before, length);
                                doc.template_key(Key::Tab, shift);
                            }
                            true
                        }
                        Key::Escape => {
                            doc.completion = None;
                            true
                        }
                        _ => false,
                    };
                    if let Some(completion) = &mut doc.completion {
                        if completion.selected < completion.scroll {
                            completion.scroll = completion.selected;
                        } else if completion.selected >= completion.scroll + COMPLETION_ROWS {
                            completion.scroll = completion.selected + 1 - COMPLETION_ROWS;
                        }
                    }
                    if handled {
                        continue;
                    }
                }

                // A call opened by a completion: Up / Down choose among its overloads while it
                // is still empty, Tab fills its arguments and goes from one to the next.
                // The parameter info shows several overloads: Up / Down go through them, as in
                // Visual Studio and VS Code (Escape closes it to move between lines again).
                if matches!(key, Key::ArrowUp | Key::ArrowDown) && !alt && !shift && !ctrl && doc.completion.is_none() && doc.signature.as_ref().is_some_and(|h| h.signatures.len() > 1) {
                    if let Some(help) = &mut doc.signature {
                        step_overload(help, key == Key::ArrowDown);
                    }
                    continue;
                }
                if key == Key::Tab && !ctrl && !alt && doc.extra.is_empty() && doc.arguments.is_some() && !doc.ghost_visible() && doc.tab_argument(shift) {
                    if doc.arguments.is_some() {
                        actions.push(EditorAction::SignatureHelp);
                    }
                    continue;
                }
                // Live templates: Tab / Shift+Tab between the placeholders, Enter or Escape ends;
                // Tab after an abbreviation expands it.
                if matches!(key, Key::Tab | Key::Enter | Key::Escape) && !ctrl && !alt && doc.extra.is_empty() && doc.template.is_some() && doc.template_key(key, shift) {
                    continue;
                }
                if key == Key::Tab && !shift && !ctrl && !alt && doc.extra.is_empty() && !doc.ghost_visible() && doc.expand_template_at_caret() {
                    continue;
                }
                // Markdown: Tab between the cells of a table, Tab on a list item indents it.
                if key == Key::Tab && !ctrl && !alt && doc.language == Language::Markdown && doc.md_tab(shift) {
                    continue;
                }

                match key {
                    Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown if alt => {}
                    // Column selection mode: Shift+arrows make a box.
                    Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown if doc.column_mode && shift && !ctrl => {
                        let (lines, columns) = match key {
                            Key::ArrowUp => (-1, 0),
                            Key::ArrowDown => (1, 0),
                            Key::ArrowLeft => (0, -1),
                            _ => (0, 1),
                        };
                        doc.column_select(lines, columns);
                    }
                    Key::ArrowLeft | Key::ArrowRight | Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown | Key::Home | Key::End => {
                        doc.each_caret(false, |doc| move_key(doc, key, ctrl, shift, page));
                    }
                    Key::Enter => {
                        doc.each_caret(false, |doc| doc.newline());
                        doc.signature = None;
                    }
                    Key::Tab if !shift && doc.ghost_visible() && doc.extra.is_empty() => {
                        doc.accept_ghost();
                    }
                    Key::Tab => {
                        use super::editor_carets::BlockFollow;
                        let (carets, _) = doc.all_carets();
                        let multi_line = carets.iter().any(|s| {
                            let (first, (last, column)) = (doc.buffer.line_col(s.range().start).0, doc.buffer.line_col(s.range().end));
                            last > first && !(last == first + 1 && column == 0)
                        });
                        if shift || multi_line {
                            doc.each_line_block(BlockFollow::Edits, |doc| doc.indent_lines(shift));
                        } else {
                            doc.each_caret(false, |doc| {
                                if doc.indent == "\t" {
                                    doc.insert("\t", false);
                                } else {
                                    let column = doc.buffer.line_col(doc.sel.head).1;
                                    let width = doc.indent.len().max(1);
                                    let spaces = width - (column % width);
                                    doc.insert(&" ".repeat(spaces), false);
                                }
                            });
                        }
                    }
                    Key::Backspace => {
                        doc.each_caret(!ctrl, |doc| doc.backspace(ctrl));
                        doc.update_completion_filter();
                    }
                    Key::Delete => doc.each_caret(false, |doc| doc.delete_forward(ctrl)),
                    Key::Escape if doc.caret_count() > 1 => doc.collapse_carets(),
                    Key::Escape if doc.ghost_visible() => {
                        doc.ghost = None;
                    }
                    Key::Escape => {
                        doc.signature = None;
                        doc.arguments = None;
                        doc.hover = None;
                        if doc.find.is_some() {
                            doc.find = None;
                        } else if !doc.sel.is_empty() {
                            doc.sel = Selection::caret(doc.sel.head);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// A caret move from the keyboard (arrows, Page Up / Down, Home, End; `shift` selects).
fn move_key(doc: &mut Doc, key: Key, ctrl: bool, shift: bool, page: isize) {
    let head = doc.sel.head;
    let (line, column) = doc.buffer.line_col(head);
    match key {
        Key::ArrowLeft => {
            let target = if ctrl {
                doc.buffer.word_left(head)
            } else if !shift && !doc.sel.is_empty() {
                doc.sel.range().start
            } else {
                head.saturating_sub(1)
            };
            let target = doc.skip_folded(target, false);
            doc.move_to(target, shift, false);
        }
        Key::ArrowRight => {
            let target = if ctrl {
                doc.buffer.word_right(head)
            } else if !shift && !doc.sel.is_empty() {
                doc.sel.range().end
            } else {
                head + 1
            };
            let target = doc.skip_folded(target.min(doc.buffer.len_chars()), true);
            doc.move_to(target, shift, false);
        }
        Key::ArrowUp => doc.move_vertical(-1, shift),
        Key::ArrowDown => doc.move_vertical(1, shift),
        Key::PageUp => doc.move_vertical(-page.max(1), shift),
        Key::PageDown => doc.move_vertical(page.max(1), shift),
        Key::Home if ctrl => doc.move_to(0, shift, false),
        Key::End if ctrl => doc.move_to(doc.buffer.len_chars(), shift, false),
        Key::Home => {
            // Smart home: first non-blank character, then column 0. On a wrapped row, its
            // start first (as VS Code).
            let wrapped = doc.wrapped(line);
            let row = wrapped.row_of(column);
            let row_start = wrapped.row_range(row, doc.buffer.line_len(line)).start;
            let indent = doc.buffer.indent_of(line).chars().count();
            let target = if row > 0 && column != row_start { row_start } else if column == indent { 0 } else { indent };
            doc.move_to(doc.buffer.line_start(line) + target, shift, false);
        }
        Key::End => {
            // On a wrapped row, its end first, then the line's.
            let length = doc.buffer.line_len(line);
            let wrapped = doc.wrapped(line);
            let range = wrapped.row_range(wrapped.row_of(column), length);
            let target = if range.end < length && column + 1 != range.end { range.end - 1 } else { length };
            doc.move_to(doc.buffer.line_start(line) + target, shift, false);
        }
        _ => {}
    }
}

fn find_step(doc: &mut Doc, forward: bool) {
    super::editor_replace::step(doc, forward);
}

fn find_bar(ui: &mut Ui, th: &Theme, doc: &mut Doc) {
    super::editor_replace::bar(ui, th, doc);
}

/// Completion list, signature help and hover card, anchored to the caret / hovered word.
fn popups(ui: &mut Ui, th: &Theme, doc: &mut Doc, row_height: f32) -> Vec<EditorAction> {
    let mut actions = Vec::new();
    // Hover card under the hovered word.
    if let Some(hover) = &mut doc.hover {
        // The language server did not answer in time: stop waiting.
        let now = ui.input(|i| i.time);
        if hover.loading.as_ref().is_some_and(|(_, since)| now - since > 6.0) {
            hover.loading = None;
        }
        if hover.placeholder && hover.loading.is_none() {
            doc.hover = None;
            doc.hover_rect = None;
            return popups_rest(ui, th, doc, actions);
        }
        let Some(hover) = doc.hover.as_mut() else { return popups_rest(ui, th, doc, actions) };
        if hover.anchor.is_none() {
            // Under the word (Rider does not cover what is being read); under the caret when
            // the card was asked from the keyboard.
            let caret = doc.caret_screen.map(|c| Rect::from_min_max(pos2(c.left(), c.top()), pos2(c.left() + 1.0, c.bottom())));
            let pointer = ui.ctx().pointer_latest_pos().map(|p| Rect::from_center_size(p, vec2(1.0, row_height)));
            let word = if hover.pinned { caret.or(hover.word_rect).or(pointer) } else { hover.word_rect.or(pointer).or(caret) };
            hover.anchor = word.map(|r| r.left_bottom());
            hover.word_rect = word;
        }
        if let (Some(anchor), Some(word)) = (hover.anchor, hover.word_rect.or(hover.anchor.map(|a| Rect::from_min_size(a, Vec2::ZERO)))) {
            // Below the line; above it when the card would not fit under it.
            let screen = ui.ctx().content_rect();
            let height = doc.hover_rect.map(|r| r.height()).unwrap_or(180.0);
            let below = word.bottom() + 3.0 + height <= screen.bottom() - 4.0 || word.top() - height < screen.top() + 60.0;
            let (at, pivot) = if below { (pos2(anchor.x - 12.0, word.bottom() + 3.0), Align2::LEFT_TOP) } else { (pos2(anchor.x - 12.0, word.top() - 3.0), Align2::LEFT_BOTTOM) };
            let loading = hover.loading.as_ref().map(|(server, _)| server.as_str());
            let (rect, action) = super::hovercard::show(ui, th, &hover.card, at, pivot, loading, None, hover.explainable);
            if loading.is_some() {
                ui.ctx().request_repaint_after_secs(0.1);
            }
            doc.hover_rect = Some(rect);
            match action {
                Some(super::hovercard::CardAction::GoTo(path, line)) => actions.push(EditorAction::OpenLocation { path, line }),
                Some(super::hovercard::CardAction::Explain) => actions.push(EditorAction::ExplainHover),
                None => {}
            }
        }
    }
    popups_rest(ui, th, doc, actions)
}

/// Signature help and completion list.
fn popups_rest(ui: &mut Ui, th: &Theme, doc: &mut Doc, mut actions: Vec<EditorAction>) -> Vec<EditorAction> {
    let c = th.c;
    let Some(caret) = doc.caret_screen else {
        return actions;
    };
    let screen = ui.ctx().content_rect();

    // Signature help sits above the caret line; with several overloads, arrows (and Up /
    // Down) go through them.
    let choosing = doc.choosing_overload();
    let filling = doc.arguments.is_some();
    let mut step: Option<bool> = None;
    if let Some(help) = &doc.signature {
        if let Some(signature) = help.signatures.get(help.active_signature) {
            let overloads = help.signatures.len();
            egui::Area::new(Id::unique("nextide-signature")).order(egui::Order::Foreground).fixed_pos(pos2(caret.left(), caret.top() - 8.0)).pivot(Align2::LEFT_BOTTOM).show(ui.ctx(), |ui| {
                widgets::popup_frame(th).inner_margin(egui::Margin::symmetric(10, 6)).show(ui, |ui| {
                    ui.set_max_width(680.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if overloads > 1 {
                            // ▲ 2/13 ▼, as in Rider.
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                if widgets::icon_button_colored(ui, th, icons::KEYBOARD_ARROW_UP, "Previous overload (Up)", c.primary, 20.0).clicked() {
                                    step = Some(false);
                                }
                                if widgets::icon_button_colored(ui, th, icons::KEYBOARD_ARROW_DOWN, "Next overload (Down)", c.primary, 20.0).clicked() {
                                    step = Some(true);
                                }
                            });
                            widgets::text(ui, format!("{}/{overloads}", help.active_signature + 1), widgets::label_small(), c.primary);
                            ui.add_space(6.0);
                        }
                        let range = signature.parameters.get(help.active_parameter).copied();
                        ui.label(signature_job(th, &signature.label, range, doc.language, 600.0));
                    });
                    let hint = match (overloads > 1, choosing, filling) {
                        (true, true, _) => "Up / Down: other overloads · Tab fills the arguments · Esc closes",
                        (true, false, true) => "Up / Down: other overloads · Tab: next argument · Esc closes",
                        (true, false, false) => "Up / Down: other overloads · Esc closes",
                        (false, _, true) => "Tab fills the arguments, then goes to the next one",
                        (false, _, false) => "",
                    };
                    if !hint.is_empty() {
                        widgets::text(ui, hint, widgets::small(), c.outline);
                    }
                    if !signature.documentation.is_empty() {
                        widgets::text(ui, &signature.documentation, widgets::small(), c.on_surface_variant);
                    }
                });
            });
        }
    }
    if let Some(next) = step {
        if let Some(help) = &mut doc.signature {
            step_overload(help, next);
        }
        doc.request_focus = true;
    }

    // Completion list below the caret (or above when there is no room).
    let mut accept = None;
    let mut list_rect = None;
    let mut to_resolve: Vec<(usize, serde_json::Value)> = Vec::new();
    if let Some(completion) = &mut doc.completion {
        let rows = completion.filtered.len().min(COMPLETION_ROWS);
        let item_height = 26.0;
        let height = rows as f32 * item_height + 12.0;
        let below = caret.bottom() + 4.0 + height < screen.bottom();
        let pos = if below { pos2(caret.left() - 30.0, caret.bottom() + 4.0) } else { pos2(caret.left() - 30.0, caret.top() - 4.0 - height) };
        let shown = egui::Area::new(Id::unique("nextide-completion")).order(egui::Order::Foreground).fixed_pos(pos2(pos.x.clamp(4.0, (screen.right() - 460.0).max(4.0)), pos.y)).show(ui.ctx(), |ui| {
            widgets::popup_frame(th).show(ui, |ui| {
                ui.set_width(440.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                let scroll_delta = ui.input(|i| i.smooth_scroll_delta.y);
                if ui.rect_contains_pointer(ui.max_rect()) && scroll_delta.abs() > 0.0 {
                    let max_scroll = completion.filtered.len().saturating_sub(COMPLETION_ROWS);
                    completion.scroll = (completion.scroll as f32 - scroll_delta.signum()).clamp(0.0, max_scroll as f32) as usize;
                }
                for row in completion.scroll..(completion.scroll + rows).min(completion.filtered.len()) {
                    let index = completion.filtered[row];
                    let item = &completion.items[index];
                    // The server describes the items shown (their type, their documentation).
                    if !item.raw.is_null() && !completion.requested.contains(&index) && super::editor_templates::template_of(item).is_none() {
                        to_resolve.push((index, item.raw.clone()));
                    }
                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), item_height), Sense::click());
                    let selected = row == completion.selected;
                    if selected {
                        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS_S), c.secondary_container);
                    } else if response.hovered() {
                        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS_S), th.hover());
                    }
                    let fg = if selected { c.on_secondary_container } else { c.on_surface };
                    let predicted = completion.ai_pick.as_deref() == Some(item.label.as_str());
                    let glyph = if predicted { icons::AUTO_AWESOME } else { completion_icon(item.kind) };
                    widgets::paint_icon(ui, Rect::from_min_size(rect.min + vec2(4.0, 3.0), Vec2::splat(20.0)), glyph, 16.0, if predicted { c.tertiary } else if selected { fg } else { completion_color(th, item.kind) });
                    let detail = completion_type(item, completion.resolved.get(&index));
                    let detail_width = ui.painter().layout_no_wrap(detail.clone(), widgets::small(), fg).size().x.min(190.0);
                    widgets::paint_text_clipped(ui, pos2(rect.left() + 30.0, rect.center().y), rect.width() - 46.0 - detail_width, &item.label, widgets::mono(12.5), fg);
                    widgets::paint_text_clipped(ui, pos2(rect.right() - 8.0 - detail_width, rect.center().y), detail_width, &detail, widgets::small(), Theme::alpha(fg, 0.7));
                    if response.clicked() {
                        accept = Some(row);
                    }
                }
                if let Some(note) = &completion.note {
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.add_space(6.0);
                        widgets::icon(ui, icons::INFO, 13.0, c.outline);
                        widgets::text(ui, note, widgets::small(), c.outline);
                    });
                }
            });
        });
        list_rect = Some(shown.response.rect);
        if !to_resolve.is_empty() {
            completion.requested.extend(to_resolve.iter().map(|(index, _)| *index));
            actions.push(EditorAction::ResolveCompletion { id: completion.id, items: std::mem::take(&mut to_resolve) });
        }
    }
    // The documentation of the selected item beside the list, as in Rider: its signature
    // coloured, its overloads to go through (arrows, Alt+Up / Alt+Down), its documentation.
    let mut overload_step: Option<bool> = None;
    if let (Some(completion), Some(list)) = (&doc.completion, list_rect) {
        if let Some(&index) = completion.filtered.get(completion.selected) {
            let item = &completion.items[index];
            let resolved = completion.resolved.get(&index);
            let fetched = completion.overloads.get(&index).filter(|o| !o.is_empty());
            let total = resolved.map(|r| r.overloads).unwrap_or(1).max(fetched.map(Vec::len).unwrap_or(0));
            let shown = if completion.overload.0 == index { completion.overload.1.min(total.saturating_sub(1)) } else { 0 };
            let loading = shown > 0 && fetched.is_none() && completion.overloads_requested.contains(&index) && !completion.overloads.contains_key(&index);
            let (signature, documentation) = match fetched.and_then(|o| o.get(shown)) {
                Some(overload) => (overload.label.clone(), overload.documentation.clone()),
                None => (
                    resolved.map(|r| r.signature.clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| item.detail.clone()),
                    resolved.map(|r| r.documentation.clone()).unwrap_or_default(),
                ),
            };
            if !signature.is_empty() || !documentation.is_empty() {
                let width = 440.0;
                let right = list.right() + 6.0 + width <= screen.right() - 4.0;
                let (at, pivot) = if right { (pos2(list.right() + 6.0, list.top()), Align2::LEFT_TOP) } else { (pos2(list.left() - 6.0, list.top()), Align2::RIGHT_TOP) };
                let language = doc.language;
                egui::Area::new(Id::unique("nextide-completion-doc")).order(egui::Order::Foreground).fixed_pos(at).pivot(pivot).show(ui.ctx(), |ui| {
                    widgets::popup_frame(th).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
                        ui.set_max_width(width);
                        if total > 1 {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 2.0;
                                if widgets::icon_button_colored(ui, th, icons::KEYBOARD_ARROW_UP, "Previous overload (Alt+Up)", c.primary, 22.0).clicked() {
                                    overload_step = Some(false);
                                }
                                if widgets::icon_button_colored(ui, th, icons::KEYBOARD_ARROW_DOWN, "Next overload (Alt+Down)", c.primary, 22.0).clicked() {
                                    overload_step = Some(true);
                                }
                                widgets::text(ui, format!("{}/{total}", shown + 1), widgets::label_small(), c.primary);
                                widgets::text(ui, "   Alt+Up / Alt+Down: other overloads", widgets::small(), c.outline);
                            });
                            ui.add_space(4.0);
                        }
                        if loading {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                widgets::text(ui, "Looking for the other overloads…", widgets::small(), c.on_surface_variant);
                            });
                            ui.ctx().request_repaint_after_secs(0.1);
                        } else if !signature.is_empty() {
                            let code = crate::core::docs::Code::new(&signature, language);
                            ui.label(super::hovercard::code_job(th, &code, 12.5, width));
                        }
                        let kind = completion_kind_label(item.kind);
                        if !kind.is_empty() {
                            widgets::text(ui, kind, widgets::small(), c.outline);
                        }
                        if !documentation.is_empty() && !loading {
                            ui.add_space(4.0);
                            let text: String = documentation.lines().take(14).collect::<Vec<_>>().join("\n");
                            ui.label(egui::RichText::new(text).font(widgets::small()).color(c.on_surface_variant));
                        }
                    });
                });
            }
        }
    }
    if let Some(next) = overload_step {
        if let Some(action) = doc.step_completion_overload(next) {
            actions.push(action);
        }
        doc.request_focus = true;
    }
    if let Some(row) = accept {
        if let Some(completion) = &mut doc.completion {
            completion.selected = row;
        }
        doc.accept_completion();
        doc.request_focus = true;
    }

    // Alt+Enter: the fixes and refactorings of the caret, as in Rider.
    if let Some(selected) = doc.actions_popup {
        let offered = doc.code_actions.as_ref().filter(|c| c.version == doc.buffer.version).cloned();
        match offered {
            None => doc.actions_popup = None,
            Some(offered) => {
                let items = context_actions(doc);
                let mut apply = None;
                let mut hovered_row = None;
                let shown = egui::Area::new(Id::unique("nextide-context-actions")).order(egui::Order::Foreground).fixed_pos(pos2(caret.left() - 10.0, caret.bottom() + 4.0)).show(ui.ctx(), |ui| {
                    widgets::popup_frame(th).show(ui, |ui| {
                        ui.set_width(400.0);
                        ui.spacing_mut().item_spacing.y = 0.0;
                        let mut rows = Vec::new();
                        match &offered.items {
                            None => {
                                ui.horizontal(|ui| {
                                    ui.add_space(8.0);
                                    ui.spinner();
                                    widgets::text(ui, "Looking for fixes and refactorings…", widgets::small(), c.on_surface_variant);
                                });
                                ui.ctx().request_repaint_after_secs(0.1);
                            }
                            Some(_) if items.is_empty() => {
                                ui.add_space(4.0);
                                widgets::text(ui, "  No fixes or refactorings here", widgets::small(), c.outline);
                                ui.add_space(4.0);
                            }
                            Some(_) => {
                                let mut section = None;
                                for (row, action) in items.iter().enumerate() {
                                    let fix = action.is_fix();
                                    if section != Some(fix) {
                                        section = Some(fix);
                                        ui.add_space(2.0);
                                        widgets::text(ui, if fix { "  QUICK FIXES" } else { "  REFACTORINGS" }, widgets::label_small(), c.primary);
                                        ui.add_space(2.0);
                                    }
                                    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::click());
                                    let active = row == selected;
                                    if active {
                                        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS_S), c.secondary_container);
                                    } else if response.hovered() {
                                        ui.painter().rect_filled(rect, CornerRadius::same(RADIUS_S), th.hover());
                                    }
                                    let fg = if active { c.on_secondary_container } else { c.on_surface };
                                    let (glyph, color) = if fix { (icons::LIGHTBULB, c.warning) } else { (icons::AUTO_FIX_HIGH, c.primary) };
                                    widgets::paint_icon(ui, Rect::from_min_size(rect.min + vec2(6.0, 3.0), Vec2::splat(20.0)), glyph, 16.0, color);
                                    widgets::paint_text_clipped(ui, pos2(rect.left() + 32.0, rect.center().y), rect.width() - 40.0, &action.title, widgets::body(), fg);
                                    if response.clicked() {
                                        apply = Some(row);
                                    }
                                    if response.hovered() {
                                        hovered_row = Some(row);
                                    }
                                    rows.push(rect);
                                }
                                ui.add_space(4.0);
                                widgets::text(ui, "  Up / Down to choose · Enter applies · Esc closes", widgets::small(), c.outline);
                                ui.add_space(2.0);
                            }
                        }
                        rows
                    })
                    .inner
                });
                let rows = shown.inner;
                if let Some(row) = hovered_row {
                    doc.actions_popup = Some(row);
                }
                let selected = doc.actions_popup.unwrap_or(selected);
                // What the selected action would change, beside the list.
                if let (Some(action), Some(rect)) = (items.get(selected), rows.get(selected)) {
                    match offered.previews.get(&action.title) {
                        None => actions.push(EditorAction::PreviewCodeAction { action: action.clone() }),
                        Some(preview) => show_code_preview(ui.ctx(), th, pos2(shown.response.rect.right() + 8.0, rect.top() - 6.0), preview, doc.language),
                    }
                }
                if let Some(row) = apply {
                    if let Some(action) = items.get(row).filter(|_| !doc.read_only) {
                        actions.push(EditorAction::ApplyCodeAction { action: action.clone() });
                    }
                    doc.actions_popup = None;
                    doc.request_focus = true;
                }
                // A click elsewhere closes it.
                if ui.input(|i| i.pointer.any_pressed()) && !shown.response.rect.contains(ui.input(|i| i.pointer.interact_pos().unwrap_or_default())) {
                    doc.actions_popup = None;
                }
            }
        }
    }

    actions
}

/// A Code Vision label in the interface language ("3 usages" → "3 utilisations").
fn lens_label(label: &str) -> String {
    match label.split_once(' ') {
        Some((count, rest)) if count.parse::<usize>().is_ok_and(|n| n > 1) => trf(&format!("{{0}} {rest}"), &[count]),
        _ => tr(label).to_string(),
    }
}

/// What the completion list shows at the right of an item: its type once the server described
/// it, else what the item says, else its kind.
fn completion_type(item: &CompletionItem, resolved: Option<&crate::core::lsp::ResolvedCompletion>) -> String {
    if let Some(description) = super::editor_templates::description(item) {
        return description;
    }
    // Items of a built-in reference (C/C++ standard library) say their type themselves.
    if item.raw.is_null() && resolved.is_some() && !item.detail.is_empty() {
        return item.detail.clone();
    }
    if let Some(resolved) = resolved {
        let text = crate::core::completion::signature_type(&resolved.signature, &item.label, item.kind);
        if !text.is_empty() {
            return text;
        }
    }
    if item.detail.is_empty() { tr(completion_kind_label(item.kind)).to_string() } else { item.detail.clone() }
}

/// Colour of an item's icon by kind, as the code shows it (types, methods, members).
fn completion_color(th: &Theme, kind: u8) -> Color32 {
    match kind {
        2 | 3 | 4 => th.syntax(Token::Function),
        5 | 6 | 10 | 20 | 21 | 23 => th.syntax(Token::Property),
        7 | 8 | 13 | 22 | 25 => th.syntax(Token::Type),
        14 => th.syntax(Token::Keyword),
        15 => th.c.tertiary,
        9 => th.syntax(Token::Namespace),
        _ => th.c.primary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(text: &str) -> Doc {
        Doc::from_text(Path::new("/tmp/Test.cs"), text)
    }

    #[test]
    fn a_utf16_file_opens_as_text_and_is_saved_in_utf16() {
        use crate::core::textenc::{Encoding, encode};
        let path = std::env::temp_dir().join(format!("nextide-utf16-{}.txt", std::process::id()));
        std::fs::write(&path, encode("--------- beginning of crash\r\nFATAL EXCEPTION: main\r\n", Encoding::Utf16Le, true)).unwrap();
        let mut d = Doc::open(&path).unwrap();
        assert!(d.media.is_none(), "text, not the byte view");
        assert_eq!(d.buffer.text(), "--------- beginning of crash\nFATAL EXCEPTION: main\n");
        assert_eq!((d.encoding, d.bom), (Encoding::Utf16Le, true));
        d.buffer.begin(d.sel);
        d.buffer.replace(0..9, "#");
        d.buffer.commit(Selection::caret(1), false);
        d.save().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), encode("# beginning of crash\r\nFATAL EXCEPTION: main\r\n", Encoding::Utf16Le, true), "UTF-16 and CRLF kept");
        // Undo after saving still works on the text.
        d.buffer.undo();
        assert!(d.buffer.text().starts_with("---------"));
        let _ = std::fs::remove_file(&path);
    }

    fn caret(doc: &mut Doc, at: usize) {
        doc.sel = Selection::caret(at);
    }

    #[test]
    fn hint_chips_map_columns_and_clicks() {
        // `var total = 1;` drawn as `var total :int = 1;`: the chip sits after the name.
        let hint = LineHint { column: 9, text: ":int".into(), caret_after: false, pad_left: true, pad_right: false, target: Some(4) };
        let hints = [hint];
        assert_eq!(hints[0].len(), 7);
        assert_eq!(to_display(9, &hints), 9, "the caret at the end of the name stays before the chip");
        assert_eq!(to_display(10, &hints), 17);
        assert_eq!(from_display(12, &hints), 9, "inside the chip: its place");
        assert_eq!(from_display(17, &hints), 10);
        assert_eq!(chip_ranges(&hints), vec![(0, 10..16)]);
    }

    #[test]
    fn doc_comments_are_prepared_and_continued() {
        let mut d = doc("    \n    public int Add(int a, int b) => a + b;\n");
        caret(&mut d, 4);
        for c in ["/", "/", "/"] {
            d.type_char(c);
        }
        assert_eq!(d.buffer.text(), "    /// <summary>\n    /// \n    /// </summary>\n    /// <param name=\"a\"></param>\n    /// <param name=\"b\"></param>\n    /// <returns></returns>\n    public int Add(int a, int b) => a + b;\n");
        assert_eq!(d.caret_line_col(), (1, 8));
        // Enter in a /// line continues the comment.
        d.type_char("x");
        d.newline();
        assert_eq!(d.buffer.line(2), "    /// ");
        let mut d = Doc::from_text(Path::new("/tmp/app.ts"), "/**\nfunction add(a: number, b: number): number {}\n");
        caret(&mut d, 3);
        d.newline();
        assert!(d.buffer.text().starts_with("/**\n * \n * @param a \n * @param b \n * @returns \n */\nfunction"), "{}", d.buffer.text());
    }

    #[test]
    fn brackets_auto_close_and_step_over() {
        let mut d = doc("");
        d.type_char("(");
        assert_eq!((d.buffer.text().as_str(), d.sel.head), ("()", 1));
        d.type_char(")");
        assert_eq!((d.buffer.text().as_str(), d.sel.head), ("()", 2));
        // No pairing right before an identifier.
        let mut d = doc("name");
        d.type_char("\"");
        assert_eq!(d.buffer.text(), "\"name");
        // Backspace inside an empty pair removes both halves.
        let mut d = doc("");
        d.type_char("{");
        d.backspace(false);
        assert_eq!(d.buffer.text(), "");
    }

    #[test]
    fn enter_keeps_indentation_and_opens_blocks() {
        let mut d = doc("class A\n{\n    void M() {}\n}");
        let at = d.buffer.text().find("{}").unwrap() + 1;
        caret(&mut d, at);
        d.newline();
        assert_eq!(d.buffer.text(), "class A\n{\n    void M() {\n        \n    }\n}");
        assert_eq!(d.caret_line_col(), (3, 8));

        let mut d = doc("    int x = 1;");
        caret(&mut d, 14);
        d.newline();
        assert_eq!(d.buffer.text(), "    int x = 1;\n    ");
    }

    #[test]
    fn backspace_removes_indent_steps() {
        let mut d = doc("        x");
        caret(&mut d, 8);
        d.backspace(false);
        assert_eq!(d.buffer.text(), "    x");
        let mut d = doc("int value = 12;");
        caret(&mut d, 9);
        d.backspace(true);
        assert_eq!(d.buffer.text(), "int  = 12;");
    }

    #[test]
    fn comment_toggle_round_trips_a_selection() {
        let source = "class A\n{\n    int x;\n\n    int y;\n}";
        let mut d = doc(source);
        d.sel = Selection { anchor: source.find("int x").unwrap(), head: source.find("int y").unwrap() + 3 };
        d.toggle_comment();
        assert_eq!(d.buffer.text(), "class A\n{\n    // int x;\n\n    // int y;\n}");
        assert_eq!(d.selected_text(), "// int x;\n\n    // int");
        d.toggle_comment();
        assert_eq!(d.buffer.text(), source);
        d.undo();
        d.undo();
        assert_eq!(d.buffer.text(), source);
    }

    #[test]
    fn line_commands() {
        let mut d = doc("one\ntwo\nthree");
        caret(&mut d, 5);
        d.duplicate_line();
        assert_eq!(d.buffer.text(), "one\ntwo\ntwo\nthree");
        assert_eq!(d.caret_line_col(), (2, 1));
        d.move_lines(false);
        assert_eq!(d.caret_line_col(), (1, 1));
        d.move_lines(false);
        assert_eq!(d.buffer.text(), "two\none\ntwo\nthree");
        d.move_lines(true);
        d.move_lines(true);
        d.move_lines(true);
        assert_eq!(d.buffer.text(), "one\ntwo\nthree\ntwo");
        d.delete_line();
        assert_eq!(d.buffer.text(), "one\ntwo\nthree");

        d.sel = Selection { anchor: 0, head: 6 };
        d.indent_lines(false);
        assert_eq!(d.buffer.text(), "    one\n    two\nthree");
        d.indent_lines(true);
        assert_eq!(d.buffer.text(), "one\ntwo\nthree");
    }

    #[test]
    fn vertical_movement_remembers_the_column() {
        let mut d = doc("a long first line\nab\nanother long line");
        caret(&mut d, 12);
        d.move_vertical(1, false);
        assert_eq!(d.caret_line_col(), (1, 2));
        d.move_vertical(1, false);
        assert_eq!(d.caret_line_col(), (2, 12));
        d.move_vertical(-5, true);
        assert_eq!(d.caret_line_col(), (0, 12));
        assert!(!d.sel.is_empty());
    }

    fn item(label: &str, kind: u8) -> CompletionItem {
        CompletionItem { label: label.into(), kind, detail: String::new(), sort_text: label.into(), filter_text: label.into(), insert_text: label.into(), range: None, preselect: false, raw: serde_json::Value::Null }
    }

    #[test]
    fn completion_filters_ranks_and_replaces_the_typed_prefix() {
        let mut d = doc("greeter.");
        caret(&mut d, 8);
        d.set_completion(vec![item("ToString", 2), item("Greet", 2), item("GetHashCode", 2), item("Equals", 2)]);
        assert_eq!(d.completion.as_ref().unwrap().filtered.len(), 4);

        d.insert("g", true);
        d.update_completion_filter();
        let labels = |d: &Doc| {
            let completion = d.completion.as_ref().unwrap();
            completion.filtered.iter().map(|i| completion.items[*i].label.clone()).collect::<Vec<_>>()
        };
        // Prefix matches first (case-insensitive), then substring / subsequence matches.
        assert_eq!(labels(&d), ["GetHashCode", "Greet", "ToString"]);

        d.insert("r", true);
        d.update_completion_filter();
        assert_eq!(labels(&d), ["Greet"]);
        d.accept_completion();
        // A method: parentheses (its parameters are unknown, so the caret goes inside).
        assert_eq!(d.buffer.text(), "greeter.Greet()");
        assert!(d.completion.is_none());

        // A method that takes arguments gets its parentheses, the caret inside.
        let mut d = doc("greeter.Gr");
        caret(&mut d, 10);
        let mut greet = item("Greet", 2);
        greet.detail = "string Greeter.Greet(string name)".into();
        d.set_completion(vec![greet]);
        d.accept_completion();
        assert_eq!(d.buffer.text(), "greeter.Greet()");
        assert_eq!(d.sel.head, 14);
        let mut d = doc("    publ");
        caret(&mut d, 8);
        d.set_completion(vec![item("public", 14)]);
        d.accept_completion();
        assert_eq!((d.buffer.text().as_str(), d.sel.head), ("    public ", 11));

        // Typing something that matches nothing closes the list.
        d.set_completion(vec![item("Greet", 2)]);
        d.insert("zz", true);
        d.update_completion_filter();
        assert!(d.completion.is_none());
    }

    #[test]
    fn smart_ranking_uses_boosts_match_quality_and_the_ai_pick() {
        let labels = |d: &Doc| {
            let completion = d.completion.as_ref().unwrap();
            completion.filtered.iter().map(|i| completion.items[*i].label.clone()).collect::<Vec<_>>()
        };
        let mut d = doc("greeter.G");
        caret(&mut d, 9);
        let items = vec![item("GetHashCode", 2), item("GetType", 2), item("Greet", 2), item("ToString", 2)];
        d.set_completion_ranked(items.clone(), HashMap::new(), true, None);
        // Word starts only for a single letter (no "ToString"); shorter names first.
        assert_eq!(labels(&d), ["Greet", "GetType", "GetHashCode"]);

        // The member used most often comes first.
        d.set_completion_ranked(items.clone(), HashMap::from([("Greet".to_string(), 500)]), true, None);
        assert_eq!(labels(&d)[0], "Greet");

        // The AI's prediction wins.
        d.set_completion_ranked(items, HashMap::new(), true, None);
        d.set_ai_pick(Some("GetHashCode".into()));
        assert_eq!(labels(&d)[0], "GetHashCode");

        // Camel humps: "GH" finds GetHashCode.
        let mut d = doc("x.GH");
        caret(&mut d, 4);
        d.set_completion_ranked(vec![item("GetHashCode", 2), item("Greet", 2)], HashMap::new(), true, None);
        assert_eq!(labels(&d), ["GetHashCode"]);

        // Accepting records the label for the usage statistics.
        d.accept_completion();
        assert_eq!(d.accepted.as_deref(), Some("GetHashCode"));
    }

    #[test]
    fn ghost_suggestions_are_followed_accepted_and_dismissed() {
        let mut d = doc("var total = ");
        caret(&mut d, 12);
        let version = d.buffer.version;
        d.ghost = Some(Ghost { at: 12, version, text: "Calculator.Add(1, 2);".into() });
        assert!(d.ghost_visible());

        // Typing the suggested characters keeps the rest (no auto-pairing on the way).
        d.insert("Calc", true);
        assert!(!d.ghost_visible(), "a plain edit invalidates the ghost");
        let mut d = doc("var total = ");
        caret(&mut d, 12);
        d.ghost = Some(Ghost { at: 12, version: d.buffer.version, text: "Calculator.Add(1, 2);".into() });
        assert!(d.accept_ghost());
        assert_eq!(d.buffer.text(), "var total = Calculator.Add(1, 2);");
        assert!(d.ghost.is_none() && !d.accept_ghost());

        // A moved caret hides it.
        let mut d = doc("var total = ");
        caret(&mut d, 12);
        d.ghost = Some(Ghost { at: 12, version: d.buffer.version, text: "1;".into() });
        caret(&mut d, 3);
        assert!(!d.ghost_visible());
    }

    #[test]
    fn diagnostics_are_resolved_to_char_ranges() {
        use crate::core::lsp::{LspPosition, LspRange};
        let mut d = doc("var s = \"😀\"; totl = 1;");
        let column = d.buffer.to_lsp(d.buffer.text().chars().position(|c| c == 't').unwrap()).1;
        d.diagnostic_sources.insert(
            "semantic".into(),
            vec![LspDiagnostic { range: LspRange { start: LspPosition { line: 0, character: column }, end: LspPosition { line: 0, character: column + 4 } }, severity: Severity::Error, code: "CS0103".into(), message: "The name 'totl' does not exist".into() }],
        );
        d.resolve_diagnostics();
        assert_eq!(d.buffer.slice(d.diagnostics[0].range.clone()), "totl");
        assert_eq!(d.diagnostics[0].line, 1);
    }

    #[test]
    fn find_locates_matches_case_insensitively() {
        let mut d = doc("Foo foo FOO bar");
        d.find = Some(Find { query: "foo".into(), ..Default::default() });
        find_step(&mut d, true);
        assert_eq!(d.find.as_ref().unwrap().matches.len(), 3);
        assert_eq!(d.sel.range(), 0..3);
        find_step(&mut d, true);
        assert_eq!(d.sel.range(), 4..7);
        find_step(&mut d, true);
        assert_eq!(d.sel.range(), 8..11);
        find_step(&mut d, true);
        assert_eq!(d.sel.range(), 0..3); // wraps around
        find_step(&mut d, false);
        assert_eq!(d.sel.range(), 8..11);
    }
}

/// The lines a fix changes, beside the context menu: removed ones in red, added ones in
/// green, with the lines around, coloured like the code.
pub(super) fn show_code_preview(ctx: &egui::Context, th: &Theme, at: Pos2, preview: &CodePreview, language: Language) {
    let c = th.c;
    egui::Area::new(egui::Id::unique("code-action-preview")).order(egui::Order::Tooltip).fixed_pos(at).interactable(false).show(ctx, |ui| {
        widgets::popup_frame(th).inner_margin(egui::Margin::same(10)).show(ui, |ui| {
            ui.set_max_width(640.0);
            match preview {
                CodePreview::Loading => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        widgets::text(ui, "Computing the change…", widgets::small(), c.on_surface_variant);
                    });
                }
                CodePreview::Unavailable => {
                    widgets::text(ui, "This fix is applied by the language server: no preview.", widgets::small(), c.on_surface_variant);
                }
                CodePreview::Ready { lines, others, .. } => {
                    if lines.is_empty() && others.is_empty() {
                        widgets::text(ui, "Nothing changes in the code.", widgets::small(), c.on_surface_variant);
                    }
                    let font = widgets::mono(12.5);
                    let mut syntax = Syntax::new(language);
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for line in lines {
                        let (background, sign, sign_color) = match line.kind {
                            '-' => (Theme::alpha(c.error, 0.16), "−", c.error),
                            '+' => (Theme::alpha(c.success, 0.16), "+", c.success),
                            '…' => (Color32::TRANSPARENT, "…", c.outline),
                            _ => (Color32::TRANSPARENT, " ", c.outline),
                        };
                        let mut job = LayoutJob::default();
                        let number = if line.number > 0 { format!("{:>4} ", line.number) } else { "     ".to_string() };
                        job.append(&number, 0.0, TextFormat { font_id: font.clone(), color: c.outline, ..Default::default() });
                        job.append(&format!("{sign} "), 0.0, TextFormat { font_id: font.clone(), color: sign_color, ..Default::default() });
                        // The line coloured on its own (enough for one line of code).
                        let text = line.text.replace('\t', "    ");
                        let mut spans = Vec::new();
                        if let Some(syntax) = syntax.as_mut() {
                            let rope = ropey::Rope::from_str(&text);
                            syntax.reparse(&rope);
                            spans = syntax.highlights(&rope, 0..text.len());
                        }
                        let mut cursor = 0;
                        for (range, token) in spans {
                            if range.start > cursor {
                                job.append(&text[cursor..range.start], 0.0, TextFormat { font_id: font.clone(), color: c.on_surface, ..Default::default() });
                            }
                            job.append(&text[range.clone()], 0.0, TextFormat { font_id: font.clone(), color: th.syntax(token), ..Default::default() });
                            cursor = range.end;
                        }
                        if cursor < text.len() {
                            job.append(&text[cursor..], 0.0, TextFormat { font_id: font.clone(), color: c.on_surface, ..Default::default() });
                        }
                        job.wrap.max_width = 620.0;
                        job.wrap.max_rows = 1;
                        job.wrap.overflow_character = Some('…');
                        let galley = ui.painter().layout_job(job);
                        let (rect, _) = ui.allocate_exact_size(vec2(galley.size().x.max(200.0), galley.size().y + 2.0), Sense::hover());
                        ui.painter().rect_filled(rect, CornerRadius::same(2), background);
                        ui.painter().galley(pos2(rect.left(), rect.top() + 1.0), galley, c.on_surface);
                    }
                    for (file, edits) in others {
                        ui.add_space(4.0);
                        widgets::text(ui, format!("and {edits} change(s) in {file}"), widgets::small(), c.on_surface_variant);
                    }
                }
            }
        });
    });
}

/// The time and size of a file on disk.
pub fn disk_stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}
