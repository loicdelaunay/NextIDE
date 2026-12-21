//! Application state and behaviour: solutions, documents, background jobs, the language
//! server session. Painting lives in `shell`, `explorer`, `panels` and `dialogs`.

use super::debug::{DebugSession, Step};
use super::dialogs::Dialog;
use super::keymap::{Command, Keymap, Preset};
use super::editor::{Doc, EditorAction};
use super::explorer::Explorer;
use super::theme::{self, Theme, ThemePreset};
use crate::core::buffer::Buffer;
use crate::core::build::{self, BuildAction, BuildResult, Diagnostic, OutputKind, Severity};
use crate::core::db::{Database, SavedTab, keys};
use crate::core::i18n::{tr, trf};
use crate::core::index::{CodeIndex, FileHit, IndexStats, SymbolHit, TextHit, TextSearchOptions};
use crate::core::lsp::{self, LspClient, LspEvent, LspLaunch, LspPosition};
use crate::core::nuget::{self, Package};
use crate::core::paths::WorkspacePaths;
use crate::core::process::CancelToken;
use crate::core::project::Solution;
use crate::core::sdk::{self, Channel, Component, DotnetEnv, InstallProgress, MissingResource, ResourceKind};
use crate::core::templates::{self, NewProject};
use crate::core::toolchain::{self, ServerKind, Toolchain};
use crate::core::update::{self, Release};
use crossbeam_channel::{Receiver, Sender, unbounded};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub use crate::core::toollayout::{Anchor, Tool};
use crate::core::toollayout::ToolLayout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Log {
    Build,
    Run,
    Tools,
}

/// Results of background work, delivered to the UI thread.
pub enum Msg {
    /// A background job stopped on an internal error (its text).
    WorkerPanicked(String),
    Output(Log, String, OutputKind),
    BuildFinished(Result<BuildResult, String>),
    RunFinished(Result<Option<i32>, String>),
    IndexProgress(usize, usize),
    IndexDone(Result<IndexStats, String>),
    SearchResults(u64, Vec<TextHit>),
    /// Replace in files: what each file written on disk gave, and what was done in open
    /// documents (occurrences, files).
    ReplacedInFiles { results: Vec<(PathBuf, Result<crate::core::replace::FileOutcome, String>)>, in_buffers: crate::core::replace::FileOutcome, buffer_files: usize },
    Channels(Result<Vec<Channel>, String>),
    InstallProgress(String, InstallProgress),
    InstallDone(String, Result<(), String>),
    Workloads(Vec<String>),
    NuGetResults(u64, Result<Vec<Package>, String>),
    ToolDone { title: String, result: Result<(), String>, reload_solution: bool },
    ProjectCreated(Result<PathBuf, String>),
    Restored(Result<(), String>),
    StorageSizes(Vec<(String, String, u64)>),
    /// Full-text results for the search-everywhere window: (generation, hits).
    QuickText(u64, Vec<TextHit>),
    /// An inline suggestion from the AI provider.
    AiSuggestion { generation: u64, path: PathBuf, version: u64, at: usize, result: Result<String, String> },
    AiModels(Result<Vec<String>, String>),
    AiTest(Result<(String, f32), String>),
    LocalAiStarted(Result<crate::core::ai::LocalServer, String>),
    /// The NVIDIA card found (if any) and the machine's memory, in MB.
    GpuDetected(Option<crate::core::gpu::Gpu>, Option<u64>),
    FontsScanned(Vec<crate::core::fonts::SystemFont>),
    /// The plugins read for a solution root (`plugins_ui.rs`), and an external tool that ended.
    PluginsLoaded(Option<PathBuf>, Vec<crate::core::plugins::Plugin>),
    ExternalToolDone(String, Result<i32, String>),
    /// Work of the Remote window done in the background, applied on the interface thread.
    Remote(Box<dyn FnOnce(&mut App) + Send>),
    NuGetUpdates(HashMap<PathBuf, Vec<crate::core::nuget::PackageUpdate>>),
    /// The restore of every .NET project checked; `true` when the solution was just opened for
    /// the first time (its dependencies are then installed if needed).
    RestoreChecked(Vec<crate::core::nuget::RestoreCheck>, bool),
    /// The HTTP Client's background work (requests sent, history read), applied to the app.
    Http(super::httpclient::HttpApply),
    /// The project was built for debugging: the program and how to launch it.
    DebugReady(Result<(PathBuf, crate::core::runconfig::Launch), String>),
    /// The debugger's background work (adapter found, processes listed, test host waiting…).
    Debug(super::debug::DebugMsg),
    UpdateChecked { result: Result<Option<Release>, String>, manual: bool },
    UpdateProgress(InstallProgress),
    UpdateInstalled(Result<(), String>),
    /// What was found of the C/C++, Rust, Go and Node.js toolchains.
    Toolchains(Vec<toolchain::Status>),
    ToolchainInstalled(toolchain::Component, Result<String, String>),
    /// Settings > Network > Test the connection: (address, result) per server tried.
    NetworkTested(Vec<(String, Result<String, String>)>),
    /// "Explain with AI" on the hover card: (document, start of the word, explanation).
    HoverExplained { path: PathBuf, start: usize, result: Result<String, String> },
    /// Tests found in the source of a project.
    TestsDiscovered(PathBuf, Vec<crate::core::unittest::TestCase>),
    TestEvent(crate::core::unittest::Event),
    TestOutput(String, bool),
    TestsFinished { cancelled: bool, error: Option<String> },
    /// Security: the packages of the solution and the rules' findings, then OSV's answer.
    SecurityInventory { dependencies: Vec<crate::core::audit::Dependency>, notes: Vec<String>, rules: Vec<crate::core::codescan::CodeFinding> },
    SecurityProgress(usize, usize),
    SecurityChecked(Result<Vec<crate::core::audit::Vulnerability>, String>),
    SecurityReview { findings: Result<Vec<crate::core::codescan::CodeFinding>, String>, done: usize, total: usize, last: bool },
    /// A piece of the answer being streamed in the AI chat, then its end.
    ChatDelta { generation: u64, text: String },
    /// Another launch handed its request over (show the window, open what it asked).
    Instance(crate::core::instance::Request),
    /// The notification-area icon's Quit.
    Quit,
    /// Reasoning of a thinking model, streamed before (or with) its answer.
    ChatReasoning { generation: u64, text: String },
    ChatDone { generation: u64, error: Option<String> },
    /// Code Vision hints of a file, for a version of its buffer.
    CodeVision { path: PathBuf, version: u64, lenses: Vec<crate::core::codevision::Lens> },
    /// Database tool window: a schema read, a page of rows, a console run, files found.
    DbSchema(PathBuf, Result<crate::core::sqlite::Schema, String>),
    DbPage(u64, Result<crate::core::sqlite::QueryResult, String>),
    DbScript { generation: u64, path: PathBuf, changed: bool, result: Result<Vec<crate::core::sqlite::QueryResult>, String> },
    DbFound(Vec<PathBuf>),
    /// Git: the result of work done off the UI thread, applied to the app.
    Git(super::git::GitApply),
    /// Refactoring and code analysis: work done off the UI thread, applied to the app.
    Analysis(super::analysis::AnalysisApply),
}

/// Where the self-update stands.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    Available(Release),
    Downloading(Release, f32),
    /// Installed: takes effect at the next start.
    Ready(Release),
}

const CSHARP_KEYWORDS: &[&str] = &[
    "abstract", "async", "await", "base", "bool", "break", "byte", "case", "catch", "char", "checked", "class", "const", "continue",
    "decimal", "default", "delegate", "double", "else", "enum", "event", "explicit", "extern", "false", "finally", "fixed", "float",
    "for", "foreach", "get", "global", "goto", "if", "implicit", "init", "in", "int", "interface", "internal", "is", "lock", "long",
    "namespace", "new", "null", "nameof", "object", "operator", "out", "override", "params", "partial", "private", "protected",
    "public", "readonly", "record", "ref", "required", "return", "sbyte", "sealed", "set", "short", "sizeof", "stackalloc", "static",
    "string", "struct", "switch", "this", "throw", "true", "try", "typeof", "uint", "ulong", "unchecked", "unsafe", "ushort", "using",
    "value", "var", "virtual", "void", "volatile", "when", "where", "while", "with", "yield",
];

/// Key of the language-server download in the list of installs in progress.
pub const LANGUAGE_SERVER_KEY: &str = "C# language server";

#[derive(Debug, Clone, PartialEq)]
pub enum LspState {
    /// Not running; the text explains why (no SDK, server not installed…).
    Off(String),
    Starting,
    Loading,
    Ready,
}

pub(super) enum Pending {
    Completion { path: PathBuf, version: u64 },
    /// The description of an item of a completion list (`list` names the list).
    ResolveCompletion { path: PathBuf, list: u64, item: usize },
    /// An item accepted before it was described: its edits elsewhere (a `using`).
    AcceptedCompletion { path: PathBuf },
    /// The overloads of a method of a completion list (`list` names the list).
    CompletionOverloads { path: PathBuf, list: u64, item: usize },
    Hover { kind: ServerKind, path: PathBuf, at: usize, pinned: bool },
    Signature { path: PathBuf },
    Definition { path: PathBuf, at: usize },
    /// A type hint clicked: the type, by name when the server does not know it.
    TypeDefinition { name: String },
    References,
    /// A rename: the old and the new name (for the preview and the check); `force`: preview it.
    Rename { old: String, new: String, force: bool },
    Format { path: PathBuf, version: u64, save: bool },
    CodeActions { path: PathBuf, version: u64, at: usize },
    ResolveCodeAction { kind: ServerKind, title: String },
    PreviewCodeAction { path: PathBuf, title: String },
    InlayHints { path: PathBuf, version: u64 },
    /// The usages of the symbol at `at` in a version of a document.
    DocumentHighlight { path: PathBuf, version: u64, at: usize },
    /// The semantic tokens of a version of a document.
    SemanticTokens { path: PathBuf, version: u64 },
    Command,
    /// The answer goes to a callback (refactoring and analysis features).
    Then(super::analysis::LspCallback),
}

#[derive(Default)]
pub struct SearchPanel {
    pub query: String,
    pub options: TextSearchOptions,
    pub results: Vec<TextHit>,
    pub generation: u64,
    pub busy: bool,
    pub searched: String,
    pub focus: bool,
    /// The replace field and what replacing needs.
    pub replace: super::search_replace::ReplaceState,
}

/// Categories of the "search everywhere" window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QuickTab {
    #[default]
    All,
    Types,
    Members,
    Files,
    Text,
    Actions,
}

impl QuickTab {
    pub const ALL: [QuickTab; 6] = [QuickTab::All, QuickTab::Types, QuickTab::Members, QuickTab::Files, QuickTab::Text, QuickTab::Actions];

    pub fn title(self) -> &'static str {
        match self {
            QuickTab::All => "All",
            QuickTab::Types => "Types",
            QuickTab::Members => "Members",
            QuickTab::Files => "Files",
            QuickTab::Text => "Text",
            QuickTab::Actions => "Actions",
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            QuickTab::All => super::icons::APPS,
            QuickTab::Types => super::icons::DATA_OBJECT,
            QuickTab::Members => super::icons::FUNCTION,
            QuickTab::Files => super::icons::DESCRIPTION,
            QuickTab::Text => super::icons::NOTES,
            QuickTab::Actions => super::icons::BOLT,
        }
    }
}

#[derive(Default)]
pub struct QuickOpen {
    pub query: String,
    pub tab: QuickTab,
    pub types: Vec<SymbolHit>,
    pub members: Vec<SymbolHit>,
    pub files: Vec<FileHit>,
    /// Commands and external tools of plugins.
    pub actions: Vec<super::keymap::Action>,
    pub text: Vec<TextHit>,
    /// The shortened query actually used when nothing matched the full one.
    pub near: Option<String>,
    pub selected: usize,
    pub searched: Option<String>,
    pub text_searched: Option<String>,
    pub text_generation: u64,
    pub text_busy: bool,
    pub focus: bool,
    /// Match the case of the query (the "Aa" toggle).
    pub match_case: bool,
    /// The All tab: every type, member and file, best first (kind 0 type, 1 member, 2 file).
    pub ranked: Vec<(u8, usize)>,
    pub searched_case: bool,
}

/// Sub-tab of the SDK settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SdkLang {
    #[default]
    Dotnet,
    Toolchain(Toolchain),
}

#[derive(Default)]
pub struct SdkPanel {
    pub lang: SdkLang,
    pub channels: Option<Result<Vec<Channel>, String>>,
    pub loading: bool,
    pub installs: HashMap<String, InstallProgress>,
    pub workloads: Option<Vec<String>>,
    pub busy_tool: Option<String>,
    pub sizes: Vec<(String, String, u64)>,
    pub sizes_requested: bool,
}

#[derive(Default)]
pub struct NuGetPanel {
    pub view: NuGetView,
    /// Newer versions per project file, found on nuget.org.
    pub updates: HashMap<PathBuf, Vec<crate::core::nuget::PackageUpdate>>,
    pub updates_busy: bool,
    pub query: String,
    pub results: Option<Result<Vec<Package>, String>>,
    pub busy: bool,
    pub generation: u64,
    pub project: usize,
    pub prerelease: bool,
    pub searched: String,
    /// Whether every project's packages are restored and ready (the Check view).
    pub checks: Vec<crate::core::nuget::RestoreCheck>,
    pub checking: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NuGetView {
    #[default]
    Installed,
    Updates,
    Browse,
    /// Restored and ready? (every project, missing packages, restore errors).
    Check,
}

/// A location listed in the Usages tool window.
#[derive(Debug, Clone)]
pub struct Usage {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub length: usize,
    pub text: String,
}

pub struct Snackbar {
    pub text: String,
    pub until: f64,
    pub severity: Option<Severity>,
}

/// Options for scripted start-up (command line): used for screenshots and smoke tests.
#[derive(Debug, Clone, Default)]
pub struct Startup {
    pub open: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    pub goto: Option<(usize, usize)>,
    pub side: Option<String>,
    pub bottom: Option<String>,
    /// Tool windows to move or detach at start-up ("Problems:right,Tests:float").
    pub layout: Option<String>,
    pub dialog: Option<String>,
    pub quick: Option<String>,
    pub search: Option<String>,
    pub type_text: Option<String>,
    pub build: bool,
    pub debug: bool,
    /// Open the hover card of the word under the caret (scenario of `--hover`).
    pub hover: bool,
    pub breakpoints: Vec<usize>,
    /// Run every unit test once they are found (scenario of `--tests`).
    pub tests: bool,
    /// Start the AI security review (scenario of `--review`).
    pub review: bool,
    /// Run this command line in a terminal (scenario of `--terminal-run`).
    pub terminal_run: Option<String>,
    /// Show the lines of this file in the Run window, as a program's output (`--run-log`;
    /// a line starting with `!` is written on the error output).
    pub run_log: Option<PathBuf>,
    /// Open the AI chat and send this request; "draft:…" only types it (scenario of `--chat`).
    pub chat: Option<String>,
    pub light: bool,
    pub seed: Option<String>,
    pub theme: Option<String>,
    pub keymap: Option<String>,
    /// Interface language for this run (en, fr, system), and where to write the texts shown
    /// without a translation.
    pub lang: Option<String>,
    pub dump_untranslated: Option<PathBuf>,
    pub screenshot: Option<PathBuf>,
    pub wait: f64,
    /// Started at login: hidden, waiting in the background (`--background`).
    pub background: bool,
    /// A window of its own, not handed to the running NextIDE (`--new-window`).
    pub new_window: bool,
}

impl Startup {
    /// Scenario options (screenshots, automated runs): such a run never hands over to another
    /// NextIDE.
    pub fn automated(&self) -> bool {
        self.screenshot.is_some() || self.dump_untranslated.is_some() || self.dialog.is_some() || self.quick.is_some() || self.search.is_some() || self.type_text.is_some() || self.chat.is_some() || self.terminal_run.is_some() || self.run_log.is_some() || self.build || self.tests || self.review || self.debug || self.hover
    }

    /// What this launch asks of a running NextIDE.
    pub fn request(&self) -> crate::core::instance::Request {
        let absolute = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
        crate::core::instance::Request { open: self.open.as_ref().map(absolute), files: self.files.iter().map(absolute).collect(), goto: self.goto, quit: false }
    }
}

pub struct App {
    pub(super) paths: WorkspacePaths,
    pub(super) db: Database,
    pub(super) index: CodeIndex,
    pub(super) env: DotnetEnv,
    pub(super) th: Theme,
    pub(super) ctx: egui::Context,
    pub(super) tx: Sender<Msg>,
    rx: Receiver<Msg>,

    pub(super) solution: Option<Arc<Solution>>,
    pub(super) explorer: Explorer,
    /// The structure of the current file, under the explorer, and its height.
    pub(super) structure: super::structure::StructureView,
    pub(super) structure_height: f32,
    /// The file the explorer last selected for "Always select opened file".
    pub(super) explorer_followed: Option<PathBuf>,
    pub(super) docs: Vec<Doc>,
    pub(super) active: usize,

    /// Where the tool windows are (left, right, bottom, own window) and which are shown.
    pub(super) layout: ToolLayout,
    /// A floating window moved: when, so the layout is saved once it settles.
    pub(super) layout_saved_at: Option<f64>,

    pub(super) build_log: Vec<(String, OutputKind)>,
    /// Font size of the Build, Run and Tools logs (Ctrl + mouse wheel over them).
    pub(super) log_font_size: f32,
    /// Text selected in a console.
    pub(super) log_selection: Option<super::panels::LogSelection>,
    pub(super) run_log: Vec<(String, OutputKind)>,
    pub(super) tools_log: Vec<(String, OutputKind)>,
    pub(super) build_diagnostics: Vec<Diagnostic>,
    pub(super) build_cancel: Option<CancelToken>,
    /// The project a build is limited to (its context menu), while it starts.
    pub(super) build_scope: Option<PathBuf>,
    /// Rider's advanced build options for the next build only.
    pub(super) build_options: crate::core::build::BuildOptions,
    pub(super) run_cancel: Option<CancelToken>,
    pub(super) configuration: String,
    pub(super) startup_project: Option<PathBuf>,
    /// The solution's run configurations (Rider's); the startup project is the selected one's.
    pub(super) run_configs: crate::core::runconfig::RunConfigs,
    /// They were saved (edited); otherwise they are the ones offered for the projects.
    pub(super) run_configs_saved: bool,

    pub(super) lsp: Option<LspClient>,
    pub(super) lsp_state: LspState,
    pub(super) lsp_status: String,
    pub(super) pending: HashMap<(ServerKind, i64), Pending>,
    restoring: bool,
    /// Language servers of the other languages (clangd, rust-analyzer, gopls, TypeScript).
    pub(super) servers: HashMap<ServerKind, super::servers::LangServer>,
    /// Servers that stopped on their own, to start again once the events are handled.
    pub(super) stopped_servers: Vec<ServerKind>,
    pub(super) server_restarts: HashMap<ServerKind, lsp::Restarts>,
    pub(super) toolchains: HashMap<Toolchain, toolchain::Status>,
    pub(super) toolchains_scanning: bool,

    pub(super) search: SearchPanel,
    pub(super) quick: Option<QuickOpen>,
    pub(super) sdk: SdkPanel,
    pub(super) nuget: NuGetPanel,
    pub(super) usages: (String, Vec<Usage>),
    pub(super) missing: Vec<MissingResource>,
    pub(super) dialog: Option<Dialog>,
    pub(super) snackbar: Option<Snackbar>,
    pub(super) index_progress: Option<(usize, usize)>,
    pub(super) index_stats: Option<IndexStats>,
    index_cancel: Arc<AtomicBool>,

    pub(super) keymap: Keymap,
    /// Settings > Keymap: search, find by shortcut, the shortcut being captured.
    pub(super) keymap_editor: super::keymap_editor::KeymapEditor,
    /// The settings page shown last, reopened next time.
    pub(super) settings_tab: super::dialogs::SettingsTab,
    pub(super) quick_text: Option<(u64, Vec<TextHit>)>,
    pub(super) ai: super::ai::AiState,
    pub(super) network: super::network::NetworkState,
    /// Size of the side panel and of the tool windows, dragged with the separators.
    pub(super) side_width: f32,
    pub(super) bottom_height: f32,
    /// Where the bottom splits, left and right halves both open (0..1 of its width).
    pub(super) bottom_split: f32,
    /// Editor tab being dragged to a new position.
    pub(super) tab_drag: Option<usize>,
    /// When updates were last looked for (every hour), and the version whose notification
    /// was closed with "Later".
    pub(super) update_checked_at: Option<f64>,
    pub(super) update_notice_closed: Option<String>,
    /// Problems of every file of the solution, from the servers that analyse it all
    /// (`workspace/diagnostic`): by server and source, then by file.
    pub(super) workspace_diagnostics: HashMap<(ServerKind, String), HashMap<PathBuf, Vec<lsp::LspDiagnostic>>>,
    /// When they were last asked for, and whether a change (save, build, reload) outdated them.
    pub(super) workspace_pulled_at: f64,
    /// Changes each time `workspace_diagnostics` do; with the documents' and the build's, it
    /// tells when the list of problems must be computed again.
    pub(super) workspace_generation: u64,
    pub(super) problems_cache: std::cell::RefCell<Option<super::panels::ProblemsCache>>,
    pub(super) workspace_outdated: bool,
    /// When the Problems window was last painted, and which files it lists.
    pub(super) problems_shown_at: f64,
    pub(super) problems_scope: super::panels::ProblemsScope,
    /// Severities the Problems window shows: 1 errors, 2 warnings, 4 the rest.
    pub(super) problems_severities: u8,
    /// The live preview of web pages (a local server), and the version of each document it
    /// was given.
    pub(super) preview: Option<crate::core::preview::PreviewServer>,
    pub(super) preview_versions: HashMap<PathBuf, u64>,
    /// Editor splits and editor windows.
    pub(super) editors: super::editorgroups::EditorLayout,
    /// An editor window asked to be docked back (its button or tab menu).
    pub(super) editor_dock_requested: Option<super::editorgroups::GroupId>,
    /// Fonts installed on the machine (scanned on demand for the appearance settings).
    pub(super) system_fonts: Option<Vec<crate::core::fonts::SystemFont>>,
    pub(super) fonts_scanning: bool,
    pub(super) breakpoints: crate::core::breakpoints::Breakpoints,
    pub(super) debug: Option<DebugSession>,
    pub(super) debugger: super::debug::Debugger,
    pub(super) update: UpdateState,
    /// Settings > Updates > Other versions: asked to GitHub (`None` until shown).
    pub(super) versions: Option<Option<Result<Vec<Release>, String>>>,

    pub(super) startup: Startup,
    pub(super) started_at: Option<f64>,
    pub(super) screenshot_requested: bool,
    pub(super) screenshot_done: Arc<AtomicBool>,
    /// Explorer items to hand to the system's drag and drop (next frame).
    pub(super) drag_out: Option<Vec<PathBuf>>,
    /// The unit tests of the solution (Tests tool window).
    pub(super) tests: super::unittests::TestsState,
    /// Code coverage of the last run with coverage.
    pub(super) coverage: super::coverage::CoverageView,
    /// The Profiler window.
    pub(super) profiler: super::profiler::ProfilerView,
    /// Vulnerabilities of the packages and security findings in the code (CVE tool window).
    pub(super) security: super::security::SecurityState,
    pub(super) chat: super::chat::ChatState,
    pub(super) vision_busy: bool,
    /// Usages, definitions or Code Vision results listed next to the pointer.
    pub(super) usages_popup: Option<super::usagespopup::UsagesPopup>,
    /// Navigate back / forward: the places the caret jumped from.
    pub(super) nav: super::navigation::NavState,
    /// The files opened recently in the solution, and their popup (Ctrl+E).
    pub(super) recent: super::recentfiles::RecentState,
    /// The solution's bookmarks and their list.
    pub(super) bookmarks: super::bookmarks::BookmarkState,
    /// Highlight usages: the caret being watched.
    pub(super) usage_highlight: super::usage_highlight::HighlightState,
    /// The live template being written in the settings.
    pub(super) template_editor: super::editor_templates::TemplateEditor,
    /// Semantic colouring: which servers were ready.
    pub(super) semantic: super::semantic_tokens::SemanticState,
    pub(super) database: super::database::DatabaseView,
    /// The HTTP Client window: requests sent from .http files and their responses.
    pub(super) http: super::httpclient::HttpView,
    /// The Endpoints window.
    pub(super) endpoints: super::endpoints::EndpointsView,
    /// The Git window.
    pub(super) git: super::git::GitView,
    /// The Terminal window.
    pub(super) terminal: super::terminal::TerminalView,
    /// Images decoded, zoom and players of the media previews.
    pub(super) media: super::mediaview::MediaCache,
    /// The Protobuf Explorer.
    pub(super) protos: super::protoexplorer::ProtoExplorer,
    /// The refactorings applied lately, to undo in every file at once.
    pub(super) journal: super::refactorpreview::Journal,
    /// The rename field open at a symbol.
    pub(super) inline_rename: Option<super::refactorpreview::InlineRename>,
    /// Automatic saves and the files changed by other programs.
    pub(super) disk: super::filewatch::DiskWatch,
    /// The graphics card in use and the cards found (Settings > Advanced).
    pub(super) graphics: super::graphics::Graphics,
    /// Running in the background, and the requests of the next launches.
    pub(super) background: super::background::Background,
    /// Whether NextIDE starts at login, as the system says (read when Settings shows it).
    pub(super) autostart: Option<bool>,
    /// The previews of Markdown files.
    pub(super) markdown: super::markdown_view::MarkdownState,
    /// A solution to open on the next frame (chosen in a dialog).
    pub(super) pending_open: Option<PathBuf>,
    /// Refactoring and code analysis (TODO window, Refactor This, Generate, hierarchies…).
    pub(super) analysis: super::analysis::AnalysisState,
    /// Plugins: the list, the tool waiting for the user, Settings > Plugins.
    pub(super) plugins: super::plugins_ui::PluginsState,
    /// The Remote window: targets, the folder shown, remote files open in the editor.
    pub(super) remote: super::remote_ui::RemoteState,
    /// .NET technologies around the code: .resx grids, EF Core, publish profiles, Docker…
    pub(super) tech: super::tech::TechState,
}

impl App {
    pub fn new(ctx: &egui::Context, paths: WorkspacePaths, startup: Startup) -> Result<Self, String> {
        paths.ensure_created().map_err(|e| trf("Cannot create the workspace folder {0}: {1}", &[&paths.root.display().to_string(), &e.to_string()]))?;
        super::shell::install_crash_log(paths.logs.clone());
        let db = Database::open(&paths.database)?;
        let mut env = DotnetEnv::new(paths.clone());
        env.prefer_workspace = db.setting_bool(keys::PREFER_WORKSPACE_SDK, true);
        // Documentation of the framework types (hover, Ctrl+click), read in the background.
        crate::core::dotnetdocs::load_in_background([env.active().map(|i| i.root), env.system_installation().map(|i| i.root), Some(env.workspace_installation().root)].into_iter().flatten().collect());

        let seed = startup.seed.clone().unwrap_or_else(|| db.setting_or(keys::THEME_SEED, theme::DEFAULT_SEED));
        let dark = if startup.light { false } else { db.setting_bool(keys::THEME_DARK, true) };
        let preset = ThemePreset::from_id(&startup.theme.clone().unwrap_or_else(|| db.setting_or(keys::THEME_PRESET, "material")));
        let mut th = Theme::with_preset(preset, theme::parse_hex(&seed).unwrap_or(egui::Color32::from_rgb(0x67, 0x50, 0xA4)), dark);
        th.editor_font_size = db.setting_f32(keys::EDITOR_FONT_SIZE, 13.5).clamp(8.0, 40.0);
        let load_font = |key: &str| db.setting(key).filter(|p| !p.is_empty()).and_then(|p| crate::core::fonts::load(Path::new(&p)));
        crate::core::textrender::set(Self::read_text_rendering(&db).resolve());
        super::editor::CODE_VISION.store(db.setting_bool(keys::EDITOR_CODE_VISION, true), std::sync::atomic::Ordering::Relaxed);
        super::editor::MINIMAP.store(db.setting_bool(keys::EDITOR_MINIMAP, true), std::sync::atomic::Ordering::Relaxed);
        super::markdown_view::DEFAULT_LAYOUT.store(db.setting(keys::EDITOR_MARKDOWN_LAYOUT).and_then(|v| v.parse().ok()).unwrap_or(1), std::sync::atomic::Ordering::Relaxed);
        super::editor_folding::load_settings(&db);
        super::usage_highlight::HIGHLIGHT_USAGES.store(db.setting_bool(keys::EDITOR_HIGHLIGHT_USAGES, true), std::sync::atomic::Ordering::Relaxed);
        super::editor_templates::load(&db);
        super::semantic_tokens::SEMANTIC_COLORING.store(db.setting_bool(keys::EDITOR_SEMANTIC_COLORS, true), std::sync::atomic::Ordering::Relaxed);
        let opacity = db.setting(keys::EDITOR_MINIMAP_OPACITY).and_then(|v| v.parse::<u8>().ok()).unwrap_or(super::editor::DEFAULT_MINIMAP_OPACITY);
        super::editor::MINIMAP_OPACITY.store(opacity.clamp(10, 100), std::sync::atomic::Ordering::Relaxed);
        super::widgets::DENSITY.store(db.setting(keys::UI_DENSITY).and_then(|v| v.parse::<u8>().ok()).unwrap_or(1).min(super::widgets::SUPER_COMPACT), std::sync::atomic::Ordering::Relaxed);
        let inlay = db.setting(keys::INLAY_HINTS).and_then(|v| v.parse::<u8>().ok()).unwrap_or(crate::core::inlay::InlayOptions::ALL_ON.to_bits());
        super::editor::INLAY_HINTS.store(inlay, std::sync::atomic::Ordering::Relaxed);
        super::inspections::load_settings(&db);
        super::spell::load_settings(&db);
        let suffix = db.setting(keys::COMPLETION_SUFFIX).and_then(|v| v.parse::<u8>().ok()).unwrap_or(crate::core::completion::Options::ALL_ON.to_bits());
        super::editor::COMPLETION_SUFFIX.store(suffix, std::sync::atomic::Ordering::Relaxed);
        super::editor::HOVER_DELAY_MS.store(db.setting(keys::EDITOR_HOVER_DELAY).and_then(|v| v.parse::<u32>().ok()).unwrap_or(600), std::sync::atomic::Ordering::Relaxed);
        theme::install_fonts(ctx, load_font(keys::UI_FONT), load_font(keys::EDITOR_FONT));
        th.apply(ctx);
        ctx.set_zoom_factor(db.setting_f32(keys::UI_SCALE, 1.0).clamp(0.75, 2.0));

        let (tx, rx) = unbounded();
        let mut app = Self {
            index: CodeIndex::new(db.clone()),
            configuration: db.setting_or(keys::BUILD_CONFIGURATION, "Debug"),
            env,
            th,
            ctx: ctx.clone(),
            tx,
            rx,
            solution: None,
            explorer: Explorer::with_options(super::explorer::ExplorerOptions::from_bits(db.setting(keys::EXPLORER_OPTIONS).and_then(|v| v.parse::<u8>().ok()).unwrap_or(super::explorer::ExplorerOptions::DEFAULT.to_bits()))),
            structure: super::structure::StructureView::new(db.setting_bool(keys::STRUCTURE_SORT, false)),
            structure_height: db.setting_f32(keys::STRUCTURE_HEIGHT, 260.0).clamp(80.0, 1200.0),
            explorer_followed: None,
            docs: vec![],
            active: 0,
            layout: {
                let saved = db.setting_or(keys::TOOL_LAYOUT, "");
                if saved.is_empty() {
                    // First start with tool windows: the chat keeps its earlier open state.
                    let mut layout = ToolLayout::default();
                    layout.set_open(Anchor::Right, db.setting_bool(keys::CHAT_OPEN, false));
                    layout
                } else {
                    ToolLayout::from_json(&saved)
                }
            },
            layout_saved_at: None,
            build_log: vec![],
            log_font_size: db.setting_f32(keys::LOG_FONT_SIZE, 12.0).clamp(8.0, 32.0),
            log_selection: None,
            run_log: vec![],
            tools_log: vec![],
            build_diagnostics: vec![],
            build_cancel: None,
            build_scope: None,
            build_options: Default::default(),
            run_cancel: None,
            startup_project: None,
            run_configs: Default::default(),
            run_configs_saved: false,
            lsp: None,
            lsp_state: LspState::Off("No solution is open.".into()),
            lsp_status: String::new(),
            pending: HashMap::new(),
            restoring: false,
            servers: HashMap::new(),
            stopped_servers: Vec::new(),
            server_restarts: HashMap::new(),
            toolchains: HashMap::new(),
            toolchains_scanning: false,
            search: SearchPanel::default(),
            quick: None,
            sdk: SdkPanel::default(),
            nuget: NuGetPanel::default(),
            usages: (String::new(), vec![]),
            missing: vec![],
            dialog: None,
            snackbar: None,
            index_progress: None,
            index_stats: None,
            index_cancel: Arc::new(AtomicBool::new(false)),
            quick_text: None,
            ai: Default::default(),
            network: Default::default(),
            side_width: db.setting_f32(keys::SIDE_WIDTH, 300.0).clamp(200.0, 700.0),
            bottom_height: db.setting_f32(keys::BOTTOM_HEIGHT, 240.0).clamp(90.0, 900.0),
            bottom_split: db.setting_f32(keys::BOTTOM_SPLIT, 0.5).clamp(0.15, 0.85),
            tab_drag: None,
            update_checked_at: None,
            update_notice_closed: None,
            workspace_diagnostics: HashMap::new(),
            workspace_pulled_at: f64::NEG_INFINITY,
            workspace_generation: 0,
            problems_cache: std::cell::RefCell::new(None),
            workspace_outdated: true,
            problems_shown_at: f64::NEG_INFINITY,
            problems_scope: super::panels::ProblemsScope::from_id(&db.setting_or(keys::PROBLEMS_SCOPE, "all")),
            problems_severities: db.setting(keys::PROBLEMS_SEVERITIES).and_then(|v| v.parse().ok()).unwrap_or(7),
            preview: None,
            preview_versions: HashMap::new(),
            editors: Default::default(),
            editor_dock_requested: None,
            system_fonts: None,
            fonts_scanning: false,
            settings_tab: super::dialogs::SettingsTab::Appearance,
            keymap: Keymap::new(Preset::from_id(&startup.keymap.clone().unwrap_or_else(|| db.setting_or(keys::KEYMAP, "vscode")))),
            keymap_editor: Default::default(),
            breakpoints: Default::default(),
            debug: None,
            debugger: Default::default(),
            update: UpdateState::Idle,
            versions: None,
            started_at: None,
            screenshot_requested: false,
            screenshot_done: Arc::new(AtomicBool::new(false)),
            drag_out: None,
            tests: Default::default(),
            coverage: Default::default(),
            profiler: Default::default(),
            security: Default::default(),
            chat: Default::default(),
            vision_busy: false,
            usages_popup: None,
            nav: Default::default(),
            recent: Default::default(),
            bookmarks: Default::default(),
            usage_highlight: Default::default(),
            template_editor: Default::default(),
            semantic: Default::default(),
            database: Default::default(),
            http: Default::default(),
            endpoints: Default::default(),
            git: Default::default(),
            terminal: Default::default(),
            media: Default::default(),
            background: Default::default(),
            protos: Default::default(),
            journal: Default::default(),
            inline_rename: None,
            disk: Default::default(),
            graphics: Default::default(),
            autostart: None,
            markdown: Default::default(),
            pending_open: None,
            analysis: Default::default(),
            plugins: Default::default(),
            remote: Default::default(),
            tech: Default::default(),
            startup: startup.clone(),
            paths,
            db,
        };

        if let Ok(executable) = std::env::current_exe() {
            update::cleanup(&executable);
        }
        app.rebuild_keymap();
        app.apply_language();
        app.start_untranslated_dump();
        app.apply_network_settings();
        app.check_for_updates(false);

        let to_open = startup.open.clone().or_else(|| {
            app.db.setting_bool(keys::REOPEN_LAST, true).then(|| app.db.setting(keys::LAST_SOLUTION)).flatten().map(PathBuf::from).filter(|p| p.exists())
        });
        if let Some(path) = to_open {
            app.open_solution(&path);
        }
        for file in &startup.files {
            app.open_file(file);
        }
        if let (Some((line, column)), Some(doc)) = (startup.goto, app.docs.get_mut(app.active)) {
            doc.goto(line, column, 0);
        }
        app.start_background();
        app.background.hidden.store(startup.background && super::background::supported(), std::sync::atomic::Ordering::Relaxed);
        app.sync_open_with();
        app.refresh_jump_list();
        Ok(app)
    }

    // ------------------------------------------------------------------ helpers

    /// Runs `work` on a thread of its own. A panic there is reported (it is written to
    /// logs/crash.log by the panic hook) instead of silently ending the thread.
    pub(super) fn spawn(&self, work: impl FnOnce(&Sender<Msg>, &egui::Context) + Send + 'static) {
        self.spawn_or(|_| None, work);
    }

    /// As `spawn`, for work whose end message the interface waits for (a run, a build, the
    /// tests, an install…): when it panics, `fallback` gives that message, with the error, so
    /// that the interface is not left waiting ("a run is already in progress" until restart).
    pub(super) fn spawn_or<M: Into<Option<Msg>>>(&self, fallback: impl FnOnce(String) -> M + Send + 'static, work: impl FnOnce(&Sender<Msg>, &egui::Context) + Send + 'static) {
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || guarded(&tx, &ctx, fallback, work));
    }

    pub(super) fn toast(&mut self, text: impl Into<String>, severity: Option<Severity>) {
        let now = self.ctx.input(|i| i.time);
        self.snackbar = Some(Snackbar { text: text.into(), until: now + 5.0, severity });
    }

    pub(super) fn error(&mut self, text: impl Into<String>) {
        self.toast(text, Some(Severity::Error));
    }

    pub(super) fn active_doc(&mut self) -> Option<&mut Doc> {
        self.docs.get_mut(self.active)
    }

    pub(super) fn open_settings(&mut self, tab: super::dialogs::SettingsTab) {
        self.settings_tab = tab;
        self.dialog = Some(Dialog::Settings(tab));
    }

    /// Applies the interface / editor font choice (`None` = the bundled font).
    pub(super) fn set_font(&mut self, key: &str, path: Option<&Path>) {
        if let Some(path) = path {
            if crate::core::fonts::load(path).is_none() {
                self.error(trf("{0} is not a usable font.", &[&path.display().to_string()]));
                return;
            }
        }
        self.db.set_setting(key, &path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default());
        let load = |key: &str| self.db.setting(key).filter(|p| !p.is_empty()).and_then(|p| crate::core::fonts::load(Path::new(&p)));
        theme::install_fonts(&self.ctx, load(keys::UI_FONT), load(keys::EDITOR_FONT));
    }

    fn read_text_rendering(db: &Database) -> crate::core::textrender::Settings {
        crate::core::textrender::Settings {
            mode: crate::core::textrender::Mode::from_id(&db.setting_or(keys::TEXT_RENDERING, "system")),
            contrast: db.setting(keys::TEXT_CONTRAST).and_then(|v| v.parse::<u8>().ok()).map(|v| v.min(100)),
        }
    }

    pub(super) fn text_rendering_settings(&self) -> crate::core::textrender::Settings {
        Self::read_text_rendering(&self.db)
    }

    /// Saves and applies a text rendering choice: the fonts are rebuilt with the new hinting.
    pub(super) fn set_text_rendering(&mut self, settings: crate::core::textrender::Settings) {
        self.db.set_setting(keys::TEXT_RENDERING, settings.mode.id());
        self.db.set_setting(keys::TEXT_CONTRAST, &settings.contrast.map(|c| c.to_string()).unwrap_or_default());
        crate::core::textrender::set(settings.resolve());
        let load = |key: &str| self.db.setting(key).filter(|p| !p.is_empty()).and_then(|p| crate::core::fonts::load(Path::new(&p)));
        theme::install_fonts(&self.ctx, load(keys::UI_FONT), load(keys::EDITOR_FONT));
        self.th.apply(&self.ctx);
    }

    pub(super) fn scan_fonts(&mut self) {
        if self.fonts_scanning || self.system_fonts.is_some() {
            return;
        }
        self.fonts_scanning = true;
        self.spawn(|tx, _| {
            let _ = tx.send(Msg::FontsScanned(crate::core::fonts::scan()));
        });
    }

    pub(super) fn set_keymap(&mut self, preset: Preset) {
        self.keymap = Keymap::new(preset);
        self.db.set_setting(keys::KEYMAP, preset.id());
        self.rebuild_keymap();
    }

    /// Runs a command coming from the keymap or a menu.
    pub(super) fn run_command(&mut self, command: Command) {
        match command {
            Command::Save => self.save_doc(self.active),
            Command::SaveAll => self.save_all(),
            Command::SearchEverywhere => self.quick = Some(QuickOpen { focus: true, ..Default::default() }),
            Command::FindInFiles => {
                self.show_tool(Tool::Search);
                self.search.focus = true;
                if let Some(doc) = self.docs.get(self.active).filter(|d| !d.sel.is_empty()) {
                    let selected = doc.buffer.slice(doc.sel.range());
                    if !selected.contains('\n') {
                        self.search.query = selected;
                    }
                }
            }
            Command::ReplaceInFiles => self.open_replace_in_files(),
            Command::NavigateBack => self.navigate(true),
            Command::NavigateForward => self.navigate(false),
            Command::RecentFiles => self.toggle_recent_files(),
            Command::NextBookmark => self.next_bookmark(true),
            Command::PreviousBookmark => self.next_bookmark(false),
            Command::ShowBookmarks => self.toggle_bookmarks_popup(),
            Command::GoToLine => {
                if !self.docs.is_empty() {
                    self.dialog = Some(Dialog::input(super::dialogs::InputKind::GoToLine));
                }
            }
            Command::Build => self.build(BuildAction::Build),
            Command::Run => self.run(),
            Command::Debug => self.debug_or_continue(),
            Command::StepOver => self.debug_step(Step::Over),
            Command::StepInto => self.debug_step(Step::Into),
            Command::StepOut => self.debug_step(Step::Out),
            Command::Evaluate => {
                let expression = self.docs.get(self.active).filter(|d| !d.sel.is_empty()).map(|d| d.buffer.slice(d.sel.range())).filter(|t| !t.contains('\n')).unwrap_or_default();
                self.evaluate_expression(expression);
            }
            Command::RunToCursor => {
                if let Some((path, line)) = self.docs.get(self.active).map(|d| (d.path.clone(), d.caret_line_col().0 + 1)) {
                    self.run_to_cursor(&path, line);
                }
            }
            Command::Stop => self.stop(),
            Command::CloseTab => {
                if !self.docs.is_empty() {
                    self.request_close_doc(self.active);
                }
            }
            Command::NextTab | Command::PreviousTab => {
                if self.docs.len() > 1 {
                    let count = self.docs.len();
                    self.active = if command == Command::NextTab { (self.active + 1) % count } else { (self.active + count - 1) % count };
                    self.docs[self.active].request_focus = true;
                }
            }
            Command::NewProject => self.dialog = Some(Dialog::new_project(self)),
            Command::OpenFolder => self.pick_folder(),
            Command::Settings => self.open_settings(self.settings_tab),
            Command::ToggleExplorer => self.toggle_tool(Tool::Explorer),
            Command::ToggleToolWindows => self.toggle_bottom(),
            Command::ToggleChat => self.toggle_chat(),
            Command::ToggleTerminal => self.toggle_terminal(),
            Command::GitCommit => self.git_commit_shortcut(),
            Command::ShowTodo | Command::CodeCleanup | Command::RefactorThis | Command::Generate | Command::TypeHierarchy | Command::CallHierarchy => self.analysis_command(command),
            // The step of a refactoring: undone (redone) in every file it changed.
            Command::Undo if self.undo_refactoring(false) => {}
            Command::Redo if self.undo_refactoring(true) => {}
            editor_command => {
                let action = self.docs.get_mut(self.active).and_then(|doc| doc.command(editor_command));
                if let Some(action) = action {
                    self.handle_editor_actions(vec![action]);
                }
            }
        }
    }

    pub(super) fn set_theme(&mut self, preset: ThemePreset, seed: egui::Color32, dark: bool) {
        let size = self.th.editor_font_size;
        self.th = Theme::with_preset(preset, seed, dark);
        self.db.set_setting(keys::THEME_PRESET, preset.id());
        self.th.editor_font_size = size;
        self.th.apply(&self.ctx);
        self.db.set_setting(keys::THEME_SEED, &theme::to_hex(seed));
        self.db.set_setting_bool(keys::THEME_DARK, dark);
    }

    pub(super) fn log(&mut self, log: Log) -> &mut Vec<(String, OutputKind)> {
        match log {
            Log::Build => &mut self.build_log,
            Log::Run => &mut self.run_log,
            Log::Tools => &mut self.tools_log,
        }
    }

    // ---------------------------------------------------------------- solutions

    /// Opens a solution, asking first, when another one is open, whether to replace it or to
    /// open a new window (Settings › Workspace remembers the answer).
    pub(super) fn request_open_solution(&mut self, path: &Path) {
        let same = self.solution.as_ref().is_some_and(|s| crate::core::paths::same_path(&s.path, path) || crate::core::paths::same_path(&s.root, path));
        if self.solution.is_none() || same {
            self.open_solution(path);
            return;
        }
        match self.db.setting_or(keys::OPEN_SOLUTION_IN, "ask").as_str() {
            "this" => self.open_solution(path),
            "new" => self.open_in_new_window(path),
            _ => self.dialog = Some(Dialog::OpenWhere { path: path.to_path_buf(), remember: false }),
        }
    }

    /// Starts another NextIDE process on the solution (same workspace and database).
    pub(super) fn open_in_new_window(&mut self, path: &Path) {
        let result = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).arg("--new-window").arg("--open").arg(path).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn());
        match result {
            Ok(_) => self.toast(trf("Opening {0} in a new window…", &[path.file_name().and_then(|n| n.to_str()).unwrap_or(tr("the solution"))]), Some(Severity::Info)),
            Err(error) => self.error(trf("Could not start a new window: {0}", &[&error.to_string()])),
        }
    }

    pub fn open_solution(&mut self, path: &Path) {
        let solution = match Solution::load(path) {
            Ok(solution) => Arc::new(solution),
            Err(error) => {
                self.error(error);
                return;
            }
        };
        self.close_solution();
        self.db.touch_recent(&solution.path.to_string_lossy(), &solution.name);
        self.refresh_jump_list();
        self.db.set_setting(keys::LAST_SOLUTION, &solution.path.to_string_lossy());
        let options = self.explorer.options;
        self.explorer = Explorer::for_solution(&solution);
        self.explorer.options = options;
        self.explorer_followed = None;
        self.show_tool(Tool::Explorer);
        self.solution = Some(solution.clone());
        self.load_run_configs();
        self.load_debug_state();

        // Restore the tabs that were open last time.
        let tabs = self.db.load_tabs(&solution.path.to_string_lossy());
        let mut active_path = None;
        for tab in tabs {
            let path = PathBuf::from(&tab.path);
            if path.is_file() && self.open_file(&path) {
                if let Some(doc) = self.docs.last_mut() {
                    doc.sel = crate::core::buffer::Selection::caret(tab.caret.min(doc.buffer.len_chars()));
                    doc.reveal = true;
                }
                if tab.active {
                    active_path = Some(path);
                }
            }
        }
        if let Some(path) = active_path {
            self.active = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, &path)).unwrap_or(0);
        }

        self.reindex();
        self.scan_protos();
        self.refresh_resources(true);
        self.prepare_language_server();
        self.ensure_language_servers();
        self.nuget.updates.clear();
        self.check_nuget_updates();
        // The first time a solution is opened, its dependencies are installed if they are not
        // there yet (Settings > Features).
        let first_time = !self.db.setting_bool(&format!("{}{}", keys::RESTORED_PREFIX, solution.path.to_string_lossy()), false);
        self.check_restores(first_time && self.db.setting_bool(keys::AUTO_RESTORE, true));
        self.discover_tests(None);
    }

    /// Checks that the packages of every .NET project are restored and ready; with `install`,
    /// then installs the dependencies of the solution when something is missing.
    pub(super) fn check_restores(&mut self, install: bool) {
        let Some(solution) = self.solution.clone() else { return };
        self.nuget.checking = true;
        let folder = self.paths.nuget_packages.clone();
        self.spawn(move |tx, ctx| {
            let checks: Vec<crate::core::nuget::RestoreCheck> = solution.projects.iter().filter(|p| p.is_dotnet()).map(|p| nuget::check_restore(&p.path, &folder)).collect();
            let _ = tx.send(Msg::RestoreChecked(checks, install));
            ctx.request_repaint();
        });
    }

    /// The first opening of a solution: its dependencies are installed when the check found
    /// some missing (NuGet packages, `node_modules`, a Python environment).
    fn install_dependencies_once(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        let dotnet_needed = self.nuget.checks.iter().any(|c| c.state != crate::core::nuget::RestoreState::Ready || c.other_folder.is_some());
        let native_needed = solution.projects.iter().any(build::needs_install);
        // Without a .NET SDK yet, the restore waits for the next opening.
        if dotnet_needed && self.env.active().is_none() {
            return;
        }
        self.db.set_setting(&format!("{}{}", keys::RESTORED_PREFIX, solution.path.to_string_lossy()), "1");
        if (dotnet_needed || native_needed) && self.build_cancel.is_none() {
            self.toast(trf("Installing the dependencies of {0} (first opening)…", &[&solution.name]), None);
            self.build(BuildAction::Restore);
        }
    }

    /// Builds (or restores, cleans…) one project, or the whole solution.
    pub(super) fn build_project(&mut self, action: BuildAction, project: Option<PathBuf>) {
        self.build_project_with(action, project, build::BuildOptions::default());
    }

    /// The same with Rider's advanced options: the project only, a forced restore, a detailed log.
    pub(super) fn build_project_with(&mut self, action: BuildAction, project: Option<PathBuf>, options: build::BuildOptions) {
        self.build_scope = project;
        self.build_options = options;
        self.build(action);
        self.build_scope = None;
        self.build_options = build::BuildOptions::default();
    }

    pub(super) fn close_solution(&mut self) {
        self.save_session();
        if let Some(cancel) = self.run_cancel.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.build_cancel.take() {
            cancel.cancel();
        }
        self.lsp = None;
        self.lsp_state = LspState::Off("No solution is open.".into());
        self.lsp_status.clear();
        self.servers.clear();
        self.pending.clear();
        self.docs.clear();
        self.active = 0;
        self.solution = None;
        self.explorer = Explorer::with_options(self.explorer.options);
        self.explorer_followed = None;
        self.build_diagnostics.clear();
        self.build_log.clear();
        self.run_log.clear();
        self.debug = None;
        self.usages = (String::new(), vec![]);
        self.search.results.clear();
        self.missing.clear();
        self.index_stats = None;
        if let Some(cancel) = self.tests.running.take() {
            cancel.cancel();
        }
        self.tests = Default::default();
        for cancel in [self.security.scanning.take(), self.security.reviewing.take()].into_iter().flatten() {
            cancel.cancel();
        }
        self.security = Default::default();
        // The terminals end with the solution (what runs in them too).
        self.terminal.close_all();
    }

    pub(super) fn save_session(&mut self) {
        let Some(solution) = &self.solution else { return };
        let tabs: Vec<SavedTab> = self
            .docs
            .iter()
            .enumerate()
            .filter(|(_, d)| !d.read_only)
            .map(|(i, d)| SavedTab { path: d.path.to_string_lossy().to_string(), caret: d.sel.head, active: i == self.active })
            .collect();
        self.db.save_tabs(&solution.path.to_string_lossy(), &tabs);
        self.save_folds();
    }

    pub(super) fn reload_solution(&mut self) {
        let Some(path) = self.solution.as_ref().map(|s| s.path.clone()) else { return };
        match Solution::load(&path) {
            Ok(solution) => {
                let solution = Arc::new(solution);
                self.explorer.set_solution(&solution);
                self.solution = Some(solution);
                self.load_run_configs();
                self.refresh_resources(false);
                self.discover_tests(None);
            }
            Err(error) => self.error(error),
        }
    }

    pub(super) fn reindex(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        let index = self.index.clone();
        self.index_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        self.index_cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.index_cancel.clone();
        self.index_progress = Some((0, 0));
        self.spawn_or(|e| Msg::IndexDone(Err(e)), move |tx, ctx| {
            let progress_tx = tx.clone();
            let progress_ctx = ctx.clone();
            let result = index.update(&solution.root, &cancel, &move |done, total| {
                let _ = progress_tx.send(Msg::IndexProgress(done, total));
                progress_ctx.request_repaint();
            });
            let _ = tx.send(Msg::IndexDone(result));
        });
    }

    /// Recomputes what the solution needs that is not installed, and offers to download it.
    pub(super) fn refresh_resources(&mut self, prompt: bool) {
        let Some(solution) = self.solution.clone() else { return };
        let active = self.env.active();
        let mut missing = sdk::analyze(&solution, active.as_ref(), self.sdk.workloads.as_deref());

        let has_csharp = solution.projects.iter().any(|p| p.path.extension().map(|e| e == "csproj").unwrap_or(false));
        if has_csharp && active.is_some() {
            let runtime_ok = active.as_ref().map(|i| i.runtimes("Microsoft.NETCore.App").iter().any(|r| r.major >= 10)).unwrap_or(false);
            if !runtime_ok && !missing.iter().any(|m| m.kind == ResourceKind::Sdk && m.id.split('.').next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0) >= 10) {
                missing.push(MissingResource {
                    kind: ResourceKind::Runtime,
                    id: "10.0".into(),
                    title: ".NET 10 Runtime".into(),
                    reason: "The C# language server (completion, diagnostics, navigation) runs on .NET 10.".into(),
                });
            }
            if sdk::language_server_executable(&self.paths).is_none() {
                missing.push(MissingResource {
                    kind: ResourceKind::LanguageServer,
                    id: sdk::LANGUAGE_SERVER_PACKAGE.into(),
                    title: "C# language server".into(),
                    reason: "Provides completion, live diagnostics, navigation, rename and formatting (Roslyn, from nuget.org).".into(),
                });
            }
        }

        let dismissed = self.db.setting_or(keys::DISMISSED_RESOURCES, "");
        let unseen = missing.iter().any(|m| !dismissed.split('|').any(|d| d == m.key()));
        self.missing = missing;
        if prompt && unseen && self.dialog.is_none() && self.startup.dialog.is_none() {
            self.dialog = Some(Dialog::resources(&self.missing));
        }
    }

    // ------------------------------------------------------------------- files

    /// Opens (or focuses) a file. Returns false when it could not be opened.
    pub fn open_file(&mut self, path: &Path) -> bool {
        if let Some(index) = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, path)) {
            self.active = index;
            self.docs[index].request_focus = true;
            return true;
        }
        // SQLite files open in the Database tool window.
        if crate::core::sqlite::is_database(path) {
            self.open_database(path);
            return true;
        }
        match Doc::open(path) {
            Ok(mut doc) => {
                super::debug_breakpoints::apply_marks(&self.breakpoints, &mut doc);
                doc.bookmarks = self.bookmarks_of(path);
                self.restore_folds(&mut doc);
                self.docs.push(doc);
                self.active = self.docs.len() - 1;
                self.ensure_language_servers();
                true
            }
            Err(error) => {
                self.error(error);
                false
            }
        }
    }

    /// Opens a file at a 1-based line and 0-based column, selecting `length` chars.
    pub(super) fn open_at(&mut self, path: &Path, line: usize, column: usize, length: usize) {
        if self.open_file(path) {
            if let Some(doc) = self.active_doc() {
                doc.goto(line, column, length);
            }
        }
    }

    pub(super) fn close_doc(&mut self, index: usize) {
        if index >= self.docs.len() {
            return;
        }
        let doc = self.docs.remove(index);
        for (_, client) in self.all_clients() {
            client.close(&doc.path);
        }
        if self.active > index || self.active >= self.docs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if let Some(doc) = self.active_doc() {
            doc.request_focus = true;
        }
    }

    pub(super) fn request_close_doc(&mut self, index: usize) {
        match self.docs.get(index) {
            Some(doc) if doc.buffer.is_modified() || self.tech_unsaved(&doc.path) => self.dialog = Some(Dialog::confirm_close(index, &doc.name)),
            Some(_) => self.close_doc(index),
            None => {}
        }
    }

    pub(super) fn save_doc(&mut self, index: usize) {
        if self.cleanup_on_save(index) {
            return;
        }
        let format = self.db.setting_bool(keys::EDITOR_FORMAT_ON_SAVE, false);
        let Some(doc) = self.docs.get(index) else { return };
        let formats = ServerKind::for_file(doc.language, &doc.path).map(|k| self.server_ready(k)).unwrap_or(false) || doc.language == crate::core::syntax::Language::Json;
        if format && formats {
            self.format_doc(index, true);
            return;
        }
        self.write_doc(index);
    }

    pub(super) fn write_doc(&mut self, index: usize) {
        let Some(doc) = self.docs.get_mut(index) else { return };
        if doc.read_only {
            return;
        }
        match doc.save() {
            Ok(()) => {
                let path = doc.path.clone();
                let kind = ServerKind::for_file(doc.language, &doc.path);
                // Disjoint fields: the document is borrowed mutably, the clients immutably.
                let mut clients: Vec<(ServerKind, &LspClient)> = self.lsp.iter().map(|c| (ServerKind::CSharp, c)).collect();
                clients.extend(self.servers.iter().filter_map(|(k, s)| s.client.as_ref().map(|c| (*k, c))));
                for (client_kind, client) in clients {
                    if Some(client_kind) == kind {
                        client.sync(&path, &doc.buffer.text());
                        doc.synced_version = Some(doc.buffer.version);
                        client.did_save(&path);
                    } else {
                        client.files_changed(std::slice::from_ref(&path));
                    }
                }
                self.code_vision_outdated();
                self.workspace_outdated = true;
                if let Some(solution) = self.solution.clone() {
                    let index = self.index.clone();
                    let file = path.clone();
                    self.spawn(move |_, _| {
                        let _ = index.update_file(&solution.root, &file);
                    });
                    // A project file changed: re-read the model (packages, frameworks).
                    if crate::core::project::is_project_file(&path)
                        || crate::core::project::is_solution_file(&path)
                        || crate::core::project::manifest_toolchain(&path).is_some()
                    {
                        self.reload_solution();
                    } else {
                        self.tests_file_saved(&path);
                        self.testing_file_saved(&path);
                    }
                }
                self.git_file_saved(&path);
                self.analysis_file_saved(&path);
                self.remote_file_saved(&path);
                self.tech_file_saved(&path);
                self.proto_saved(&path);
            }
            Err(error) => self.error(error),
        }
    }

    pub(super) fn save_all(&mut self) {
        for index in 0..self.docs.len() {
            if self.docs[index].buffer.is_modified() {
                self.write_doc(index);
            }
        }
    }

    /// A file or folder was created, renamed or deleted from the explorer.
    pub(super) fn files_changed(&mut self, paths: &[PathBuf]) {
        self.explorer.refresh();
        for (_, client) in self.all_clients() {
            client.files_changed(paths);
        }
        if let Some(solution) = self.solution.clone() {
            let index = self.index.clone();
            let paths = paths.to_vec();
            self.spawn(move |_, _| {
                for path in &paths {
                    let _ = index.update_file(&solution.root, path);
                }
            });
        }
        if paths.iter().any(|p| crate::core::project::is_project_file(p) || crate::core::project::manifest_toolchain(p).is_some()) {
            self.reload_solution();
        }
    }

    // --------------------------------------------------------- language server

    /// Restores packages if needed, then starts the language server.
    pub(super) fn prepare_language_server(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        if self.lsp.is_some() || self.restoring {
            return;
        }
        if !solution.projects.iter().any(|p| p.path.extension().map(|e| e == "csproj").unwrap_or(false)) {
            self.lsp_state = LspState::Off("No C# project in this folder.".into());
            return;
        }
        let Some(installation) = self.env.active() else {
            self.lsp_state = LspState::Off("Install a .NET SDK to enable code intelligence.".into());
            return;
        };
        if sdk::language_server_executable(&self.paths).is_none() {
            self.lsp_state = LspState::Off("The C# language server is not installed yet.".into());
            return;
        }
        if !installation.runtimes("Microsoft.NETCore.App").iter().any(|r| r.major >= 10) {
            self.lsp_state = LspState::Off("The C# language server needs the .NET 10 runtime.".into());
            return;
        }

        let needs_restore = solution.projects.iter().any(|p| p.load_error.is_none() && !p.dir().join("obj/project.assets.json").is_file());
        if needs_restore {
            self.restoring = true;
            self.lsp_state = LspState::Starting;
            self.lsp_status = "Restoring NuGet packages…".into();
            let env = self.env.clone();
            let target = solution.build_target().to_path_buf();
            self.spawn_or(|e| Msg::Restored(Err(e)), move |tx, ctx| {
                let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
                let result = build::run_build(&env, BuildAction::Restore, &target, "Debug", Default::default(), &CancelToken::new(), move |line, kind| {
                    let _ = line_tx.send(Msg::Output(Log::Tools, line, kind));
                    line_ctx.request_repaint();
                });
                let _ = tx.send(Msg::Restored(result.map(|_| ())));
            });
        } else {
            self.start_language_server();
        }
    }

    fn start_language_server(&mut self) {
        let (Some(solution), Some(server), Some(installation)) = (self.solution.clone(), sdk::language_server(&self.paths), self.env.active()) else { return };
        let mut variables = self.env.environment(Some(&installation));
        variables.insert("DOTNET_gcServer".into(), "0".into());
        variables.insert("DOTNET_ROLL_FORWARD".into(), "Major".into());
        let mut args: Vec<String> = Vec::new();
        let server = match server {
            sdk::ServerLaunch::Assembly(assembly) => {
                args.push(assembly.to_string_lossy().to_string());
                installation.host()
            }
            sdk::ServerLaunch::Executable(executable) => executable,
        };
        args.extend([
            "--stdio".to_string(),
            "--logLevel".into(),
            "Information".into(),
            "--extensionLogDirectory".into(),
            self.paths.logs.to_string_lossy().to_string(),
        ]);
        let is_solution_file = crate::core::project::is_solution_file(&solution.path);
        let projects: Vec<PathBuf> = solution.projects.iter().filter(|p| p.load_error.is_none()).map(|p| p.path.clone()).collect();
        let ctx = self.ctx.clone();
        let launch = LspLaunch {
            program: &server,
            args: &args,
            env: &variables,
            root: &solution.root,
            folders: &[],
            init_options: &serde_json::Value::Null,
            settings: &Self::with_inlay_settings(ServerKind::CSharp, serde_json::Value::Null),
            workspace: if is_solution_file { lsp::Workspace::Solution(&solution.path) } else { lsp::Workspace::Projects(&projects) },
        };
        match LspClient::start(launch, move || ctx.request_repaint()) {
            Ok(client) => {
                self.lsp = Some(client);
                self.lsp_state = LspState::Starting;
                self.lsp_status = "Starting the C# language server…".into();
                for doc in &mut self.docs {
                    doc.synced_version = None;
                    doc.diagnostics_pulled_version = None;
                }
            }
            Err(error) => {
                self.lsp_state = LspState::Off(error.clone());
                self.error(error);
            }
        }
    }

    pub(super) fn restart_language_server(&mut self) {
        self.lsp = None;
        self.pending.clear();
        for doc in &mut self.docs {
            doc.diagnostic_sources.clear();
            doc.diagnostics.clear();
            doc.diagnostics_version += 1;
        }
        self.prepare_language_server();
    }

    pub(super) fn lsp_position(doc: &Doc, at: usize) -> LspPosition {
        let (line, character) = doc.buffer.to_lsp(at);
        LspPosition { line, character }
    }

    /// Pushes the current text of a document to the server if it changed.
    pub(super) fn sync_doc(&mut self, index: usize) {
        let Some(kind) = self.server_kind(index) else { return };
        let client = match kind {
            ServerKind::CSharp => self.lsp.as_ref(),
            other => self.servers.get(&other).and_then(|s| s.client.as_ref()),
        };
        let (Some(client), Some(doc)) = (client, self.docs.get_mut(index)) else { return };
        if doc.synced_version == Some(doc.buffer.version) {
            return;
        }
        client.sync(&doc.path, &doc.buffer.text());
        doc.synced_version = Some(doc.buffer.version);
    }

    /// Keeps the servers in step with the editors: debounced sync, then diagnostics. Data files
    /// (JSON, YAML, TOML) are checked by the parser too (JSON also by its server, when installed).
    fn pump_documents(&mut self, now: f64) {
        for index in 0..self.docs.len() {
            let doc = &self.docs[index];
            if doc.read_only {
                continue;
            }
            let idle = now - doc.last_edit_time;
            let markdown = doc.language == crate::core::syntax::Language::Markdown;
            if (doc.language.is_data() || markdown) && doc.syntax_checked != Some(doc.buffer.version) {
                if idle > if markdown { 0.8 } else { 0.4 } {
                    let doc = &mut self.docs[index];
                    doc.check_syntax();
                    doc.syntax_checked = Some(doc.buffer.version);
                } else {
                    self.ctx.request_repaint_after_secs(0.15);
                }
            }
            let doc = &self.docs[index];
            let Some(kind) = ServerKind::for_file(doc.language, &doc.path) else { continue };
            let usable = match kind {
                ServerKind::CSharp => self.lsp.is_some() && self.lsp_state != LspState::Starting,
                other => self.servers.get(&other).map(|s| s.client.is_some()).unwrap_or(false),
            };
            if !usable {
                continue;
            }
            if doc.synced_version != Some(doc.buffer.version) {
                if doc.synced_version.is_none() || idle > 0.25 {
                    self.sync_doc(index);
                } else {
                    self.ctx.request_repaint_after_secs(0.1);
                }
            }
            let doc = &self.docs[index];
            if doc.synced_version == Some(doc.buffer.version) && doc.diagnostics_pulled_version != Some(doc.buffer.version) {
                if idle > 0.5 {
                    if let Some(client) = self.client(kind) {
                        client.pull_diagnostics(&doc.path);
                    }
                    let doc = &mut self.docs[index];
                    doc.diagnostics_pulled_version = Some(doc.buffer.version);
                } else {
                    self.ctx.request_repaint_after_secs(0.15);
                }
            }
        }
    }

    pub(super) fn handle_editor_actions(&mut self, actions: Vec<EditorAction>) {
        let index = self.active;
        for action in actions {
            match action {
                EditorAction::Save => self.save_doc(index),
                EditorAction::Format => self.format_doc(index, false),
                EditorAction::RunTests { ids } => self.run_tests(ids),
                EditorAction::AskAi { command } => self.ask_ai(command),
                EditorAction::RunSql { sql } => self.run_sql_in_console(sql),
                EditorAction::SendRequest { line } => {
                    if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
                        self.send_http_request(&path, line);
                    }
                }
                EditorAction::NewGrpcRequest { line } => {
                    if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
                        self.new_grpc_request(&path, line);
                    }
                }
                EditorAction::CodeActions { at } => self.request_code_actions(index, at),
                EditorAction::Analysis { command } => self.analysis_command(command),
                EditorAction::Spelling { range, replacement, solution } => self.spelling_editor_action(index, range, replacement, solution),
                EditorAction::GitHistory => self.git_editor_history(index),
                EditorAction::GitBlame => self.git_editor_blame(index),
                EditorAction::GitMark { line } => self.git_mark_clicked(index, line),
                EditorAction::ApplyCodeAction { action } => self.apply_code_action(index, action),
                EditorAction::PreviewCodeAction { action } => self.preview_code_action(index, action),
                EditorAction::ShowLocations { title, targets } => self.show_locations(title, targets),
                EditorAction::ToggleBreakpoint { line } => {
                    if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
                        self.toggle_breakpoint(&path, line);
                    }
                }
                EditorAction::Debug(request) => self.debug_request(index, request),
                EditorAction::Rename { at } => {
                    if let Some(doc) = self.docs.get(index) {
                        let word = doc.buffer.word_range(at);
                        let kind = ServerKind::for_file(doc.language, &doc.path);
                        if !word.is_empty() && kind.map(|k| self.server_ready(k)).unwrap_or(false) {
                            // A field at the symbol, as in Rider and VS Code.
                            self.start_inline_rename(index, word);
                        } else if let Some(kind) = kind {
                            self.toast(trf("Rename needs the {0} language server (still loading or not installed).", &[kind.language_label()]), None);
                        }
                    }
                }
                EditorAction::Complete { .. } if !self.server_completes(index) => self.local_completion(index),
                EditorAction::Hover { at, pinned } => self.hover_at(index, at, pinned),
                EditorAction::ExplainHover => self.explain_hover(index),
                EditorAction::GotoDefinition { at } => {
                    // Markdown: Ctrl+click follows the link. XAML: x:Class and event handlers
                    // lead to the code-behind.
                    if self.markdown_go_to(index, at) {
                    } else if !self.xaml_go_to(index, at) {
                        self.go_to_definition(index, at);
                    }
                }
                EditorAction::GotoTypeDefinition { at, name } => self.go_to_type(index, at, name),
                EditorAction::Zoom { step } => {
                    // Ctrl + mouse wheel: the code a point larger or smaller per notch, kept.
                    let size = (self.th.editor_font_size.round() + step as f32).clamp(8.0, 40.0);
                    if (size - self.th.editor_font_size).abs() > 0.01 {
                        self.th.editor_font_size = size;
                        self.db.set_setting(keys::EDITOR_FONT_SIZE, &format!("{size:.1}"));
                        self.toast(trf("Editor font size: {0} (Ctrl + mouse wheel)", &[&format!("{size:.1}")]), None);
                    }
                }
                // Markdown: completion of the paths and anchors of links, without a server.
                EditorAction::Complete { .. } if self.docs.get(index).is_some_and(|d| d.language == crate::core::syntax::Language::Markdown) => {
                    self.docs[index].md_complete();
                }
                EditorAction::OpenPreview => {
                    if let Some(path) = self.docs.get(index).map(|d| d.path.clone()) {
                        self.open_preview(&path);
                    }
                }
                EditorAction::OpenLocation { path, line } => {
                    if let Some(doc) = self.docs.get_mut(index) {
                        doc.hover = None;
                    }
                    self.open_at(&path, line, 0, 0);
                }
                other => {
                    let kind = self.server_kind(index);
                    let Some(kind) = kind.filter(|k| self.client(*k).is_some()) else {
                        if matches!(other, EditorAction::FindReferences { .. }) {
                            match kind.and_then(ServerKind::toolchain) {
                                Some(toolchain) => self.toast(trf("Navigation needs {0}: install it from Settings > SDKs > {1}.", &[tr(toolchain.server().label()), toolchain.short()]), None),
                                None => self.toast("Navigation needs a language server for this file type.", None),
                            }
                        }
                        continue;
                    };
                    self.sync_doc(index);
                    // Field by field, so that `self.usages` and `self.pending` stay assignable.
                    let client = match kind {
                        ServerKind::CSharp => self.lsp.as_ref(),
                        other => self.servers.get(&other).and_then(|s| s.client.as_ref()),
                    };
                    let (Some(lsp), Some(doc)) = (client, self.docs.get(index)) else { continue };
                    let path = doc.path.clone();
                    match other {
                        EditorAction::Complete { trigger } => {
                            let id = lsp.completion(&path, Self::lsp_position(doc, doc.sel.head), trigger);
                            self.pending.insert((kind, id), Pending::Completion { path, version: doc.buffer.version });
                        }
                        EditorAction::SignatureHelp => {
                            let id = lsp.signature_help(&path, Self::lsp_position(doc, doc.sel.head));
                            self.pending.insert((kind, id), Pending::Signature { path });
                        }
                        EditorAction::ResolveCompletion { id: list, items } => {
                            for (item, raw) in items {
                                let id = lsp.resolve_completion(&raw);
                                self.pending.insert((kind, id), Pending::ResolveCompletion { path: path.clone(), list, item });
                            }
                        }
                        EditorAction::CompletionOverloads { id: list, item, text, position } => {
                            // The server describes a call to the method on the text with the
                            // call written, then gets the real text back.
                            lsp.sync(&path, &text);
                            let id = lsp.signature_help(&path, position);
                            lsp.sync(&path, &doc.buffer.text());
                            self.pending.insert((kind, id), Pending::CompletionOverloads { path: path.clone(), list, item });
                        }
                        EditorAction::ResolveAccepted { item } => {
                            let id = lsp.resolve_completion(&item);
                            self.pending.insert((kind, id), Pending::AcceptedCompletion { path });
                        }
                        EditorAction::FindReferences { at } => {
                            self.usages.0 = doc.buffer.slice(doc.buffer.word_range(at));
                            let id = lsp.references(&path, Self::lsp_position(doc, at));
                            self.pending.insert((kind, id), Pending::References);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Completion comes from the language server once it has loaded the projects.
    /// (also while it loads the projects: what is loaded already is completed, and an empty
    /// answer falls back to the local completion).
    fn server_completes(&self, index: usize) -> bool {
        self.doc_server_usable(index)
    }

    /// Completion without the language server: declarations from the code index (SQLite),
    /// identifiers of the document and C# keywords. Available instantly, even before a .NET
    /// SDK or the language server is installed.
    pub(super) fn local_completion(&mut self, index: usize) {
        use crate::core::lsp::CompletionItem;
        use crate::core::syntax::SymbolKind;
        // C++: the standard library after `std::` and after `.` on a variable of a standard type.
        if self.cpp_scope_completion(index) {
            return;
        }
        let Some(doc) = self.docs.get(index) else { return };
        let (prefix, after_dot) = doc.completion_prefix();
        if prefix.is_empty() && !after_dot {
            return;
        }
        let is_csharp = doc.is_csharp();
        let mut seen = std::collections::HashSet::new();
        let mut items: Vec<CompletionItem> = Vec::new();
        // C and C++: the C library and the names of `std`, documented.
        let (cpp_items, cpp_docs) = if after_dot { Default::default() } else { super::cppdocs::word_items(doc, &mut seen) };
        items.extend(cpp_items);
        let mut push = |label: String, kind: u8, detail: String, rank: u8| {
            if label.len() < 2 || label == prefix || !seen.insert(label.clone()) {
                return;
            }
            items.push(CompletionItem {
                sort_text: format!("{rank}{label}"),
                filter_text: label.clone(),
                insert_text: label.clone(),
                label,
                kind,
                detail,
                range: None,
                preselect: false,
                raw: serde_json::Value::Null,
            });
        };

        if let (Some(solution), false) = (&self.solution, prefix.is_empty()) {
            for symbol in self.index.search_symbols(&solution.root, &prefix, 80) {
                // After a `.` only members make sense; elsewhere types come first.
                if after_dot && symbol.kind.is_type() {
                    continue;
                }
                let kind = match symbol.kind {
                    SymbolKind::Class | SymbolKind::Record => 7,
                    SymbolKind::Struct => 22,
                    SymbolKind::Interface => 8,
                    SymbolKind::Enum => 13,
                    SymbolKind::Delegate => 7,
                    SymbolKind::Method => 2,
                    SymbolKind::Constructor => 4,
                    SymbolKind::Property => 10,
                    SymbolKind::Field => 5,
                    SymbolKind::Event => 23,
                    SymbolKind::EnumMember => 20,
                    SymbolKind::Function => 3,
                    SymbolKind::Module => 9,
                    SymbolKind::Constant => 21,
                    SymbolKind::TypeAlias => 7,
                    SymbolKind::Heading => 1,
                };
                let container = symbol.container.rsplit('.').next().unwrap_or("").to_string();
                push(symbol.name, kind, container, if symbol.kind.is_type() { 1 } else { 2 });
            }
        }

        let text = doc.buffer.text();
        let mut count = 0;
        for word in text.split(|c: char| !Buffer::is_word_char(c)) {
            if word.chars().next().map(|c| c.is_alphabetic() || c == '_').unwrap_or(false) && word.len() > 2 {
                push(word.to_string(), 6, String::new(), 3);
                count += 1;
                if count > 4000 {
                    break;
                }
            }
        }

        if is_csharp && !after_dot {
            for keyword in CSHARP_KEYWORDS {
                push(keyword.to_string(), 14, "keyword".into(), 0);
            }
        }

        // Why the language server does not complete here, under the list.
        let note = match self.server_kind(index) {
            Some(kind) => match self.server_state(kind).0 {
                LspState::Ready => None,
                LspState::Loading | LspState::Starting => Some(trf("Basic completion: {0} is still loading the projects", &[tr(kind.label())])),
                LspState::Off(_) => Some(trf("Basic completion: {0} is not running (Settings > SDKs)", &[tr(kind.label())])),
            },
            None => None,
        };
        self.apply_completion(index, items);
        if let Some(doc) = self.docs.get_mut(index) {
            super::cppdocs::fill_completion_docs(doc, cpp_docs);
        }
        if let Some(completion) = self.docs.get_mut(index).and_then(|d| d.completion.as_mut()) {
            completion.note = note;
        }
    }

    pub(super) fn format_doc(&mut self, index: usize, save: bool) {
        self.sync_doc(index);
        let kind = self.server_kind(index).filter(|k| self.server_ready(*k));
        let (Some(kind), Some(doc)) = (kind, self.docs.get(index)) else {
            // Markdown: its tables aligned.
            if self.docs.get(index).is_some_and(|d| d.language == crate::core::syntax::Language::Markdown) && !save {
                self.docs[index].md_format_tables();
            }
            // JSON is formatted natively; other files are saved as they are.
            if self.docs.get(index).map(|d| d.language == crate::core::syntax::Language::Json).unwrap_or(false) {
                let doc = &mut self.docs[index];
                if let Err(error) = doc.format_json() {
                    if !save {
                        self.toast(error, Some(Severity::Warning));
                    }
                }
            }
            if save {
                self.write_doc(index);
            }
            return;
        };
        let Some(lsp) = self.client(kind) else { return };
        let size = if doc.indent == "\t" { doc.config.tab_width() } else { doc.indent.len() };
        let id = lsp.formatting(&doc.path, size, doc.indent != "\t", doc.config.trim_trailing_whitespace == Some(true), doc.config.insert_final_newline == Some(true));
        self.pending.insert((kind, id), Pending::Format { path: doc.path.clone(), version: doc.buffer.version, save });
    }

    pub(super) fn rename_symbol(&mut self, path: &Path, at: usize, new_name: &str, preview: bool) {
        self.analysis_symbol_renamed(path, at, new_name);
        let Some(index) = self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, path)) else { return };
        self.sync_doc(index);
        let Some(kind) = self.server_kind(index) else { return };
        let (Some(lsp), Some(doc)) = (self.client(kind), self.docs.get(index)) else { return };
        let old = doc.buffer.slice(doc.buffer.word_range(at));
        let id = lsp.rename(path, Self::lsp_position(doc, at), new_name);
        self.pending.insert((kind, id), Pending::Rename { old, new: new_name.to_string(), force: preview });
    }

    /// Inlay hints of the files on screen (the active tab of each group), once typing pauses.
    fn pump_inlay_hints(&mut self, now: f64) {
        if super::editor::INLAY_HINTS.load(std::sync::atomic::Ordering::Relaxed) & 1 == 0 {
            return;
        }
        let shown: Vec<PathBuf> = self.editors.groups.iter().filter_map(|g| g.active.clone()).collect();
        for path in shown {
            let Some(index) = self.doc_index(&path) else { continue };
            let doc = &self.docs[index];
            let version = doc.buffer.version;
            if doc.media.is_some() || doc.inlay_requested == Some(version) {
                continue;
            }
            if now - doc.last_edit_time < 0.5 {
                self.ctx.request_repaint_after_secs(0.3);
                continue;
            }
            // Asked while the projects still load too (what is loaded already gets its hints);
            // asked again once they are.
            let Some(kind) = self.server_kind(index).filter(|_| self.doc_server_usable(index)) else { continue };
            self.sync_doc(index);
            let (Some(client), Some(doc)) = (self.client(kind), self.docs.get(index)) else { continue };
            let id = client.inlay_hints(&doc.path, doc.buffer.to_lsp(doc.buffer.len_chars()));
            self.pending.insert((kind, id), Pending::InlayHints { path: doc.path.clone(), version });
            self.docs[index].inlay_requested = Some(version);
        }
    }

    /// Problems of the whole solution, asked again while the Problems window shows more than
    /// the current file: after a change (save, build, projects loaded), and every 30 seconds.
    /// Hidden, only changes ask for them (for the counts), at most every 15 seconds.
    fn pump_workspace_diagnostics(&mut self, now: f64) {
        use super::panels::ProblemsScope;
        let shown = now - self.problems_shown_at < 1.0 && self.problems_scope != ProblemsScope::File;
        let due = if shown { self.workspace_outdated && now - self.workspace_pulled_at > 2.0 || now - self.workspace_pulled_at > 30.0 } else { self.workspace_outdated && now - self.workspace_pulled_at > 15.0 };
        if !due {
            return;
        }
        let ready: Vec<ServerKind> = self.all_clients().into_iter().map(|(k, _)| k).filter(|k| self.server_ready(*k)).collect();
        if ready.is_empty() {
            return;
        }
        for kind in ready {
            if let Some(client) = self.client(kind) {
                client.pull_workspace_diagnostics();
            }
        }
        self.workspace_pulled_at = now;
        self.workspace_outdated = false;
    }

    /// Fixes and refactorings at `at` (the problems of its line go with the request).
    pub(super) fn request_code_actions(&mut self, index: usize, at: usize) {
        self.sync_doc(index);
        let client = self.server_kind(index).filter(|k| self.client(*k).is_some());
        let Some(kind) = client else {
            // No server to ask: nothing to offer (the Alt+Enter list says so).
            let own = self.own_code_actions(index, at);
            if let Some(actions) = self.docs.get_mut(index).and_then(|d| d.code_actions.as_mut()) {
                actions.items = Some(own);
            }
            return;
        };
        let (Some(lsp), Some(doc)) = (self.client(kind), self.docs.get(index)) else { return };
        let position = Self::lsp_position(doc, at);
        let (line, _) = doc.buffer.line_col(at);
        let diagnostics: Vec<lsp::LspDiagnostic> = doc.diagnostic_sources.values().flatten().filter(|d| d.range.start.line <= line && line <= d.range.end.line).cloned().collect();
        // The range of the problem under the caret, else the caret itself (or the selection).
        let range = if !doc.sel.is_empty() {
            let (start, end) = (Self::lsp_position(doc, doc.sel.range().start), Self::lsp_position(doc, doc.sel.range().end));
            lsp::LspRange { start, end }
        } else {
            // A problem of the line, as in Rider: its fixes are offered from anywhere on the line.
            diagnostics
                .iter()
                .find(|d| (d.range.start.line, d.range.start.character) <= (position.line, position.character) && (position.line, position.character) <= (d.range.end.line, d.range.end.character))
                .or_else(|| diagnostics.iter().min_by_key(|d| d.severity))
                .map(|d| d.range)
                .unwrap_or(lsp::LspRange { start: position, end: position })
        };
        let id = lsp.code_actions(&doc.path, range, &diagnostics);
        self.pending.insert((kind, id), Pending::CodeActions { path: doc.path.clone(), version: doc.buffer.version, at });
    }

    pub(super) fn doc_index(&self, path: &Path) -> Option<usize> {
        self.docs.iter().position(|d| crate::core::paths::same_path(&d.path, path))
    }

    fn handle_lsp_events(&mut self) {
        let mut events: Vec<(ServerKind, LspEvent)> = self.lsp.iter().flat_map(|c| c.events.try_iter().map(|e| (ServerKind::CSharp, e)).collect::<Vec<_>>()).collect();
        for (kind, server) in &self.servers {
            if let Some(client) = &server.client {
                events.extend(client.events.try_iter().map(|e| (*kind, e)));
            }
        }
        for (kind, event) in events {
            if kind != ServerKind::CSharp && self.handle_server_event(kind, &event) {
                continue;
            }
            match event {
                LspEvent::Initialized => {
                    self.lsp_state = LspState::Loading;
                    self.lsp_status = "Loading projects…".into();
                }
                LspEvent::ProjectsLoaded => {
                    self.lsp_state = LspState::Ready;
                    self.lsp_status.clear();
                    self.workspace_outdated = true;
                    for doc in &mut self.docs {
                        doc.diagnostics_pulled_version = None;
                        // Hints asked while the projects were loading may have come back empty.
                        doc.inlay_requested = None;
                    }
                }
                LspEvent::RefreshDiagnostics => {
                    self.workspace_outdated = true;
                    for doc in &mut self.docs {
                        if ServerKind::for_file(doc.language, &doc.path) == Some(kind) {
                            doc.diagnostics_pulled_version = None;
                        }
                    }
                }
                LspEvent::Status(status) => {
                    if self.lsp_state != LspState::Ready || status.is_empty() {
                        if !status.is_empty() || self.lsp_state == LspState::Ready {
                            self.lsp_status = status;
                        }
                    }
                }
                LspEvent::Log(line) => {
                    if line.contains("[Error") || line.to_ascii_lowercase().contains("exception") {
                        self.tools_log.push((line, OutputKind::Error));
                    }
                }
                LspEvent::ApplyEdit(edit) => {
                    self.apply_workspace_edit(&edit, tr("Refactoring"));
                }
                LspEvent::RefreshInlayHints => {
                    for doc in self.docs.iter_mut().filter(|d| ServerKind::for_file(d.language, &d.path) == Some(kind)) {
                        doc.inlay_requested = None;
                    }
                }
                LspEvent::Exited => {
                    self.workspace_diagnostics.retain(|(k, _), _| *k != ServerKind::CSharp);
                    self.workspace_generation += 1;
                    self.lsp = None;
                    self.lsp_state = LspState::Off("The C# language server stopped. Restart it from the SDK panel.".into());
                    self.pending.retain(|(k, _), _| *k != ServerKind::CSharp);
                    self.stopped_servers.push(ServerKind::CSharp);
                }
                LspEvent::WorkspaceDiagnostics { source, files } => {
                    self.workspace_diagnostics.insert((kind, source), files.into_iter().collect());
                    self.workspace_generation += 1;
                }
                LspEvent::Diagnostics { path, source, items } => {
                    // Pushed problems also cover files that are not open (rust-analyzer, gopls):
                    // kept for the Problems window, and for a file after it is closed.
                    if source == "push" {
                        self.workspace_generation += 1;
                        let files = self.workspace_diagnostics.entry((kind, source.clone())).or_default();
                        if items.is_empty() {
                            files.remove(&path);
                        } else {
                            files.insert(path.clone(), items.clone());
                        }
                    }
                    if let Some(index) = self.doc_index(&path) {
                        let doc = &mut self.docs[index];
                        doc.diagnostic_sources.insert(source, items);
                        doc.resolve_diagnostics();
                    }
                }
                LspEvent::Response { id, result } => {
                    let Some(pending) = self.pending.remove(&(kind, id)) else { continue };
                    if let Pending::Then(callback) = pending {
                        callback(self, result);
                        continue;
                    }
                    let value = match result {
                        Ok(value) => value,
                        Err(error) => {
                            if matches!(pending, Pending::Rename { .. } | Pending::Format { .. }) {
                                self.error(error.clone());
                            }
                            // Overloads not described: the list shows the first one.
                            if let Pending::CompletionOverloads { path, list, item } = &pending {
                                if let Some(completion) = self.doc_index(path).and_then(|i| self.docs[i].completion.as_mut()).filter(|c| c.id == *list) {
                                    completion.overloads.insert(*item, Vec::new());
                                }
                            }
                            if let Pending::CodeActions { path, .. } = &pending {
                                if let Some(actions) = self.doc_index(path).and_then(|i| self.docs[i].code_actions.as_mut()) {
                                    actions.items.get_or_insert_with(Vec::new);
                                }
                            }
                            // Inlay hints refused (project still loading…): asked again later.
                            if let Pending::InlayHints { path, .. } = &pending {
                                self.tools_log.push((format!("Inlay hints of {}: {error}", path.display()), OutputKind::Warning));
                                if let Some(index) = self.doc_index(path) {
                                    self.docs[index].inlay_requested = None;
                                    self.docs[index].last_edit_time = self.ctx.input(|i| i.time) + 2.0;
                                }
                            }
                            continue;
                        }
                    };
                    self.handle_response(pending, value);
                }
            }
        }
        self.restart_stopped_servers();
    }

    fn handle_response(&mut self, pending: Pending, value: serde_json::Value) {
        match pending {
            Pending::Completion { path, version } => {
                if let Some(index) = self.doc_index(&path) {
                    // Typing continued while the server was answering: the list is still valid
                    // as long as the caret stayed in the same word; the filter narrows it.
                    let _ = version;
                    let items = lsp::parse_completion(&value);
                    if items.is_empty() {
                        // Nothing from the server (e.g. a word it does not know yet): offer what
                        // the code index and the document contain instead.
                        self.local_completion(index);
                    } else {
                        self.apply_completion(index, items);
                        // C/C++: standard names documented by the built-in reference meanwhile.
                        super::cppdocs::document_server_items(&mut self.docs[index]);
                    }
                }
            }
            Pending::ResolveCompletion { path, list, item } => {
                if let Some(completion) = self.doc_index(&path).and_then(|i| self.docs[i].completion.as_mut()).filter(|c| c.id == list) {
                    let resolved = super::cppdocs::keep_reference_docs(completion.resolved.get(&item), lsp::parse_resolved_completion(&value));
                    completion.resolved.insert(item, resolved);
                }
            }
            Pending::CompletionOverloads { path, list, item } => {
                let signatures = lsp::parse_signature_help(&value).map(|h| h.signatures).unwrap_or_default();
                if let Some(completion) = self.doc_index(&path).and_then(|i| self.docs[i].completion.as_mut()).filter(|c| c.id == list) {
                    completion.overloads.insert(item, signatures);
                }
            }
            Pending::AcceptedCompletion { path } => {
                let edits = lsp::parse_resolved_completion(&value).additional_edits;
                if let Some(index) = self.doc_index(&path) {
                    self.docs[index].apply_other_edits(&edits);
                }
            }
            Pending::Hover { kind, path, at, pinned } => self.merge_server_hover(kind, &path, at, pinned, &value),
            Pending::Signature { path } => {
                if let Some(doc) = self.doc_index(&path).map(|i| &mut self.docs[i]) {
                    // The overload chosen with Up / Down stays chosen while the call is filled.
                    let chosen = doc.signature.as_ref().and_then(|h| h.chosen.map(|c| (c, h.signatures.len())));
                    doc.signature = lsp::parse_signature_help(&value);
                    // The overload chosen in the completion list, for the call it opened.
                    if let (Some(preferred), Some(help)) = (doc.preferred_overload.take(), doc.signature.as_mut()) {
                        if preferred < help.signatures.len() {
                            help.active_signature = preferred;
                            help.chosen = Some(preferred);
                        }
                    }
                    if let (Some(help), Some((chosen, count))) = (doc.signature.as_mut(), chosen) {
                        if chosen < help.signatures.len() && help.signatures.len() == count {
                            help.active_signature = chosen;
                            help.chosen = Some(chosen);
                        }
                    }
                }
            }
            Pending::Definition { path, at } => {
                let locations = lsp::parse_locations(&value);
                match locations.as_slice() {
                    // The server does not know: what the code itself declares.
                    [] => self.local_definition(&path, at),
                    [single] => {
                        let single = single.clone();
                        self.open_location(&single);
                    }
                    many => {
                        let items = self.to_usages(many);
                        let word = self.doc_index(&path).map(|i| { let d = &self.docs[i]; d.buffer.slice(d.buffer.word_range(at)) }).unwrap_or_default();
                        self.show_usages(trf("{0} — {1} definitions", &[&word, &items.len().to_string()]), items, None);
                    }
                }
            }
            Pending::TypeDefinition { name } => {
                let locations = lsp::parse_locations(&value);
                match locations.first() {
                    Some(location) => {
                        let location = location.clone();
                        self.open_location(&location);
                    }
                    None => self.type_by_name(&name),
                }
            }
            Pending::References => {
                let locations = lsp::parse_locations(&value);
                let items = self.to_usages(&locations);
                let word = self.usages.0.clone();
                let title = format!("{word} — {}", match items.len() { 1 => tr("1 usage").to_string(), n => trf("{0} usages", &[&n.to_string()]) });
                self.show_usages(title, items, None);
            }
            Pending::Format { path, version, save } => {
                if let Some(index) = self.doc_index(&path) {
                    let doc = &mut self.docs[index];
                    let edits = lsp::parse_text_edits(&value);
                    if doc.buffer.version == version && !edits.is_empty() {
                        let before = doc.sel;
                        let (line, column) = doc.buffer.line_col(before.head);
                        doc.buffer.begin(before);
                        lsp::apply_text_edits(&mut doc.buffer, &edits);
                        let caret = doc.buffer.char_at(line, column);
                        doc.buffer.commit(crate::core::buffer::Selection::caret(caret), false);
                        doc.sel = crate::core::buffer::Selection::caret(caret);
                    }
                    if save {
                        self.write_doc(index);
                    }
                }
            }
            Pending::Rename { old, new, force } => self.rename_answered(&value, old, new, force),
            Pending::CodeActions { path, version, at } => {
                if let Some(index) = self.doc_index(&path) {
                    let own = self.own_code_actions(index, at);
                    let doc = &mut self.docs[index];
                    if doc.code_actions.as_ref().is_some_and(|c| c.at == at && c.version == version) {
                        let mut items = lsp::parse_code_actions(&value);
                        items.extend(own);
                        doc.code_actions = Some(super::editor::CodeActions { at, version, items: Some(items), previews: HashMap::new() });
                    }
                }
            }
            Pending::ResolveCodeAction { kind, title } => self.run_code_action(kind, &value, &title),
            Pending::PreviewCodeAction { path, title } => self.store_code_preview(&path, &title, &value),
            Pending::InlayHints { path, version } => {
                if let Some(index) = self.doc_index(&path) {
                    let doc = &mut self.docs[index];
                    if doc.buffer.version == version {
                        let mut hints: Vec<super::editor::Inlay> = lsp::parse_inlay_hints(&value).into_iter().map(|h| inlay_from_lsp(&doc.buffer, h)).collect();
                        hints.sort_by_key(|h| h.at);
                        doc.inlay_hints = hints;
                        doc.inlay_version = Some(version);
                    }
                }
            }
            Pending::DocumentHighlight { path, version, at } => self.apply_document_highlights(&path, version, at, &value),
            Pending::SemanticTokens { path, version } => self.apply_semantic_tokens(path, version, value),
            Pending::Command | Pending::Then(_) => {}
        }
    }

    /// A type hint clicked: where its type is declared, as the server says.
    fn go_to_type(&mut self, index: usize, at: usize, name: String) {
        if let Some(kind) = self.server_kind(index).filter(|_| self.doc_server_usable(index)) {
            self.sync_doc(index);
            if let (Some(client), Some(doc)) = (self.client(kind), self.docs.get(index)) {
                let id = client.type_definition(&doc.path, Self::lsp_position(doc, at));
                self.pending.insert((kind, id), Pending::TypeDefinition { name });
                return;
            }
        }
        self.type_by_name(&name);
    }

    /// A type declared in the solution, found by its name (`List<int>?` → `List`).
    fn type_by_name(&mut self, label: &str) {
        let name: String = label.trim_start_matches(':').trim().chars().take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.').collect();
        let name = name.rsplit('.').next().unwrap_or(&name).to_string();
        let root = self.solution.as_ref().map(|s| s.root.clone());
        let hit = root.and_then(|root| self.index.search_symbols(&root, &name, 40).into_iter().find(|h| h.name == name && h.kind.is_type()));
        match hit {
            Some(hit) => {
                let length = hit.name.chars().count();
                self.open_at(&hit.path, hit.line, hit.column.saturating_sub(1), length);
            }
            None => self.toast(trf("{0} has no source in the solution.", &[label.trim_start_matches(':').trim()]), None),
        }
    }

    /// Applies a `WorkspaceEdit` to the open documents and to the files that are not open, as
    /// one refactoring: Ctrl+Z undoes it in every file. Returns (edits, files).
    pub(super) fn apply_workspace_edit(&mut self, value: &serde_json::Value, title: &str) -> (usize, usize) {
        let plan = crate::core::refactorplan::Plan::from_edits(lsp::parse_workspace_edit(value), &|p| self.text_of(p));
        let written = self.write_plan(&plan, title);
        for problem in written.problems {
            self.tools_log.push((problem, OutputKind::Warning));
        }
        (written.count, written.files)
    }

    /// A fix hovered in the context menu: its edit (resolved first when the server sends it
    /// later), turned into the changed lines shown beside the menu.
    pub(super) fn preview_code_action(&mut self, index: usize, action: lsp::CodeAction) {
        if let Some(preview) = Self::own_action_preview(&action) {
            if let Some(actions) = self.docs.get_mut(index).and_then(|d| d.code_actions.as_mut()) {
                actions.previews.insert(action.title.clone(), preview);
            }
            return;
        }
        let Some(kind) = self.server_kind(index) else { return };
        let Some(doc) = self.docs.get_mut(index) else { return };
        let Some(actions) = doc.code_actions.as_mut() else { return };
        if actions.previews.contains_key(&action.title) {
            return;
        }
        actions.previews.insert(action.title.clone(), super::editor::CodePreview::Loading);
        let path = doc.path.clone();
        if action.raw.get("edit").is_none() && action.raw.get("data").is_some() {
            if let Some(client) = self.client(kind) {
                let id = client.resolve_code_action(&action.raw);
                self.pending.insert((kind, id), Pending::PreviewCodeAction { path, title: action.title.clone() });
            }
        } else {
            self.store_code_preview(&path, &action.title, &action.raw);
        }
    }

    pub(super) fn store_code_preview(&mut self, path: &Path, title: &str, resolved: &serde_json::Value) {
        let Some(index) = self.doc_index(path) else { return };
        let preview = match resolved.get("edit") {
            Some(edit) => {
                let files = lsp::parse_workspace_edit(edit);
                let doc = &self.docs[index];
                let mut lines = Vec::new();
                let mut others = Vec::new();
                for (file, edits) in &files {
                    if crate::core::paths::same_path(file, &doc.path) {
                        let old = doc.buffer.text();
                        let mut buffer = crate::core::buffer::Buffer::from_text(&old);
                        lsp::apply_text_edits(&mut buffer, edits);
                        lines = lsp::preview_lines(&old, &buffer.text(), 2, 24);
                    } else {
                        others.push((file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), edits.len()));
                    }
                }
                super::editor::CodePreview::Ready { lines, others, resolved: resolved.clone() }
            }
            None => super::editor::CodePreview::Unavailable,
        };
        if let Some(actions) = self.docs[index].code_actions.as_mut() {
            actions.previews.insert(title.to_string(), preview);
        }
    }

    /// A code action chosen in the context menu: its edit, else resolved first (Roslyn), and
    /// its command if it has one.
    pub(super) fn apply_code_action(&mut self, index: usize, action: lsp::CodeAction) {
        if self.apply_own_action(index, &action) {
            return;
        }
        let Some(kind) = self.server_kind(index) else { return };
        // Already resolved for its preview: applied as is.
        let resolved = self.docs.get(index).and_then(|d| d.code_actions.as_ref()).and_then(|c| match c.previews.get(&action.title) {
            Some(super::editor::CodePreview::Ready { resolved, .. }) => Some(resolved.clone()),
            _ => None,
        });
        if let Some(resolved) = resolved {
            self.run_code_action(kind, &resolved, &action.title);
            return;
        }
        let raw = &action.raw;
        if raw.get("edit").is_none() && raw.get("data").is_some() {
            if let Some(client) = self.client(kind) {
                let id = client.resolve_code_action(raw);
                self.pending.insert((kind, id), Pending::ResolveCodeAction { kind, title: action.title.clone() });
            }
            return;
        }
        let raw = raw.clone();
        self.run_code_action(kind, &raw, &action.title);
    }

    pub(super) fn run_code_action(&mut self, kind: ServerKind, action: &serde_json::Value, title: &str) {
        let mut applied = 0;
        // A bare Command, or a CodeAction with a command: the server applies the change itself.
        let command = if action.get("command").is_some_and(|c| c.is_string()) { Some(action.clone()) } else { action.get("command").cloned() };
        if let Some(edit) = action.get("edit") {
            // Several files changed: shown first (the command runs once it is applied).
            if self.preview_code_action_edit(kind, title, edit, command.clone()) {
                return;
            }
            applied = self.apply_workspace_edit(edit, title).0;
        }
        if let Some(command) = command {
            if let Some(client) = self.client(kind) {
                let id = client.execute_command(&command);
                self.pending.insert((kind, id), Pending::Command);
            }
        } else if applied == 0 {
            self.toast(trf("“{0}” changed nothing.", &[&title]), None);
        }
    }

    fn open_location(&mut self, location: &lsp::Location) {
        if !self.open_file(&location.path) {
            return;
        }
        let in_solution = self.solution.as_ref().map(|s| location.path.starts_with(&s.root)).unwrap_or(false);
        if let Some(doc) = self.active_doc() {
            if !in_solution {
                doc.read_only = true; // decompiled / metadata source
            }
            let start = doc.buffer.from_lsp(location.range.start.line, location.range.start.character);
            let end = doc.buffer.from_lsp(location.range.end.line, location.range.end.character);
            doc.goto_char_range(start..end.max(start));
        }
    }

    fn to_usages(&self, locations: &[lsp::Location]) -> Vec<Usage> {
        let mut cache: HashMap<PathBuf, Vec<String>> = HashMap::new();
        let mut usages: Vec<Usage> = locations
            .iter()
            .map(|location| {
                let lines = cache.entry(location.path.clone()).or_insert_with(|| match self.docs.iter().find(|d| crate::core::paths::same_path(&d.path, &location.path)) {
                    Some(doc) => doc.buffer.text().lines().map(str::to_string).collect(),
                    None => std::fs::read_to_string(&location.path).map(|t| t.lines().map(str::to_string).collect()).unwrap_or_default(),
                });
                let text = lines.get(location.range.start.line).cloned().unwrap_or_default();
                // UTF-16 columns equal char columns except for astral characters; good enough for display.
                let column = location.range.start.character.min(text.chars().count());
                let length = if location.range.end.line == location.range.start.line { location.range.end.character.saturating_sub(location.range.start.character) } else { 0 };
                Usage { path: location.path.clone(), line: location.range.start.line + 1, column, length, text }
            })
            .collect();
        usages.sort_by(|a, b| a.path.cmp(&b.path).then(a.line.cmp(&b.line)).then(a.column.cmp(&b.column)));
        usages
    }

    // ----------------------------------------------------------- build and run

    pub(super) fn build(&mut self, action: BuildAction) {
        let Some(solution) = self.solution.clone() else { return };
        if self.build_cancel.is_some() {
            return;
        }
        // One project (its context menu), or all of them.
        let scope: Vec<crate::core::project::Project> = match &self.build_scope {
            Some(only) => solution.projects.iter().filter(|p| &p.path == only).cloned().collect(),
            None => solution.projects.clone(),
        };
        let dotnet = scope.iter().any(|p| p.is_dotnet());
        let native: Vec<crate::core::project::Project> = scope.iter().filter(|p| !p.is_dotnet()).cloned().collect();
        if !dotnet && native.is_empty() {
            self.toast("Nothing to build: no project was found in this folder.", None);
            return;
        }
        if dotnet && self.env.active().is_none() {
            self.error(sdk::NO_SDK);
            self.open_settings(super::dialogs::SettingsTab::Sdk);
            return;
        }
        self.save_all();
        self.build_log.clear();
        self.build_diagnostics.clear();
        self.show_tool(Tool::Build);
        let cancel = CancelToken::new();
        self.build_cancel = Some(cancel.clone());
        let env = self.env.clone();
        let paths = self.paths.clone();
        let configuration = self.configuration.clone();
        let options = self.build_options;
        let target = match (&self.build_scope, scope.first()) {
            (Some(_), Some(project)) if project.is_dotnet() => project.path.clone(),
            _ => solution.build_target().to_path_buf(),
        };
        self.spawn_or(|e| Msg::BuildFinished(Err(e)), move |tx, ctx| {
            let output = {
                let (tx, ctx) = (tx.clone(), ctx.clone());
                move |line: String, kind: OutputKind| {
                    let _ = tx.send(Msg::Output(Log::Build, line, kind));
                    ctx.request_repaint();
                }
            };
            // .NET first (one MSBuild run for the whole solution), then every other project.
            let mut combined = BuildResult { action, success: true, cancelled: false, seconds: 0.0, diagnostics: vec![] };
            let merge = |result: Result<BuildResult, String>, combined: &mut BuildResult| match result {
                Ok(result) => {
                    combined.success &= result.success;
                    combined.cancelled |= result.cancelled;
                    combined.seconds += result.seconds;
                    combined.diagnostics.extend(result.diagnostics);
                }
                Err(error) => {
                    output(error, OutputKind::Error);
                    combined.success = false;
                }
            };
            if dotnet {
                let result = build::run_build(&env, action, &target, &configuration, options, &cancel, output.clone());
                merge(result, &mut combined);
            }
            for project in &native {
                if combined.cancelled {
                    break;
                }
                let result = build::run_native_build(&paths, project, action, &configuration, &cancel, output.clone());
                merge(result, &mut combined);
            }
            let _ = tx.send(Msg::BuildFinished(Ok(combined)));
        });
    }

    // ------------------------------------------------------- run configurations

    /// The run configurations of the open solution: the saved ones, or one per runnable project
    /// and launch profile. The selected one gives the startup project.
    pub(super) fn load_run_configs(&mut self) {
        let Some(solution) = self.solution.clone() else {
            self.run_configs = Default::default();
            self.run_configs_saved = false;
            return;
        };
        let path = solution.path.to_string_lossy().to_string();
        let saved = self.db.setting(&format!("{}{path}", keys::RUN_CONFIGS_PREFIX)).map(|text| crate::core::runconfig::RunConfigs::from_json(&text)).filter(|c| !c.configs.is_empty());
        self.run_configs_saved = saved.is_some();
        let mut configs = saved.unwrap_or_else(|| crate::core::runconfig::RunConfigs { configs: crate::core::runconfig::defaults(&solution.projects), selected: String::new() });
        configs.selected = self.db.setting(&format!("{}{path}", keys::RUN_SELECTED_PREFIX)).unwrap_or_default();
        self.run_configs = configs;
        self.sync_startup_project();
    }

    fn sync_startup_project(&mut self) {
        let runnable = self.solution.as_ref().and_then(|s| s.projects.iter().find(|p| p.is_runnable()).map(|p| p.path.clone()));
        self.startup_project = self.run_configs.selected().map(|c| c.project.clone()).or(runnable);
    }

    /// The run configuration Run and Debug start.
    pub(super) fn run_config(&self) -> Option<crate::core::runconfig::RunConfig> {
        self.run_configs.selected().cloned()
    }

    pub(super) fn select_run_config(&mut self, name: &str) {
        self.run_configs.selected = name.to_string();
        if let Some(solution) = &self.solution {
            self.db.set_setting(&format!("{}{}", keys::RUN_SELECTED_PREFIX, solution.path.to_string_lossy()), name);
        }
        self.sync_startup_project();
    }

    /// Edited in the run configurations dialog: saved for the solution.
    pub(super) fn save_run_configs(&mut self, configs: crate::core::runconfig::RunConfigs) {
        let Some(solution) = self.solution.clone() else { return };
        let path = solution.path.to_string_lossy().to_string();
        self.db.set_setting(&format!("{}{path}", keys::RUN_CONFIGS_PREFIX), &configs.to_json());
        self.run_configs_saved = true;
        let selected = configs.selected.clone();
        self.run_configs = configs;
        self.select_run_config(&selected);
    }

    /// "Set as startup project": its first run configuration, made if it has none.
    pub(super) fn set_startup_project(&mut self, project: PathBuf) {
        if let Some(name) = self.run_configs.configs.iter().find(|c| c.project == project).map(|c| c.name.clone()) {
            self.select_run_config(&name);
            return;
        }
        let mut configs = self.run_configs.clone();
        let base = project.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "Project".into());
        let name = configs.unique_name(&base);
        configs.configs.push(crate::core::runconfig::RunConfig { name: name.clone(), project, ..Default::default() });
        configs.selected = name;
        self.save_run_configs(configs);
    }

    pub(super) fn edit_run_configs(&mut self) {
        let Some(solution) = &self.solution else { return };
        self.dialog = Some(super::dialogs::Dialog::run_configs(&self.run_configs, solution));
    }

    pub(super) fn run(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        if self.run_cancel.is_some() {
            return;
        }
        let Some(config) = self.run_config() else {
            self.toast("No runnable project in this solution.", None);
            return;
        };
        if self.run_special(&config) {
            return;
        }
        let Some(project) = solution.projects.iter().find(|x| x.path == config.project).cloned() else {
            self.toast(trf("The project of the run configuration \"{0}\" is not in the solution.", &[&config.name]), None);
            return;
        };
        if project.is_dotnet() && self.env.active().is_none() {
            self.error(sdk::NO_SDK);
            return;
        }
        self.save_all();
        self.run_log.clear();
        self.show_tool(Tool::Run);
        let cancel = CancelToken::new();
        self.run_cancel = Some(cancel.clone());
        let env = self.env.clone();
        let paths = self.paths.clone();
        let configuration = self.configuration.clone();
        let launch = config.resolve();
        self.run_log.push((format!("Run configuration: {}", config.name), OutputKind::Info));
        let packaged = crate::core::winapp::packaged_framework(&project, launch.framework.as_deref());
        self.spawn_or(|e| Msg::RunFinished(Err(e)), move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let output = move |line, kind| {
                let _ = line_tx.send(Msg::Output(Log::Run, line, kind));
                line_ctx.request_repaint();
            };
            let result = if let Some(framework) = packaged {
                // MAUI / WinUI 3 packaged as MSIX: registered and started by its id, as Visual
                // Studio does (its .exe alone stops at once with 0xC000027B).
                build::run_packaged_windows(&env, &project, &configuration, &framework, launch.build, &cancel, output, |_| {})
            } else if project.is_dotnet() {
                build::run_project(&env, &project, &configuration, &launch, &cancel, output)
            } else {
                build::run_native_project(&paths, &project, &configuration, &launch, &cancel, output)
            };
            let _ = tx.send(Msg::RunFinished(result));
        });
    }

    pub(super) fn stop(&mut self) {
        self.stop_debugging();
        if let Some(cancel) = &self.run_cancel {
            cancel.cancel();
        }
        if let Some(cancel) = &self.build_cancel {
            cancel.cancel();
        }
    }

    // ---------------------------------------------------------------- resources

    pub(super) fn load_channels(&mut self) {
        if self.sdk.loading {
            return;
        }
        self.sdk.loading = true;
        self.spawn(|tx, _| {
            let _ = tx.send(Msg::Channels(sdk::fetch_channels()));
        });
    }

    pub(super) fn refresh_workloads(&mut self) {
        let env = self.env.clone();
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::Workloads(sdk::installed_workloads(&env)));
        });
    }

    pub(super) fn refresh_storage(&mut self) {
        let sections: Vec<(String, String, PathBuf)> = self.paths.storage_sections().into_iter().map(|(title, folder, path)| (title.to_string(), folder.to_string(), path.to_path_buf())).collect();
        self.spawn(move |tx, _| {
            let sizes = sections.into_iter().map(|(title, folder, path)| (title, folder, crate::core::paths::directory_size(&path))).collect();
            let _ = tx.send(Msg::StorageSizes(sizes));
        });
    }

    /// Downloads an SDK or runtime of a channel ("9.0") into the workspace.
    pub(super) fn install_component(&mut self, channel: &str, component: Component) {
        let key = format!("{} {}", component.title(), channel);
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        self.sdk.installs.insert(key.clone(), InstallProgress::Downloading { done: 0, total: 0 });
        let paths = self.paths.clone();
        let channel = channel.to_string();
        let known = self.sdk.channels.as_ref().and_then(|c| c.as_ref().ok()).and_then(|list| list.iter().find(|c| c.version == channel).cloned());
        self.spawn_or({ let key = key.clone(); move |e| Msg::InstallDone(key, Err(e)) }, move |tx, ctx| {
            let result = (|| {
                // Prefer the release metadata (exact version and checksum); if it cannot be
                // reached, fall back to Microsoft's permanent "latest of the channel" link.
                let resolved = match known {
                    Some(known) => sdk::resolve_download(&known, component),
                    None => sdk::fetch_channels().and_then(|list| {
                        let found = list.into_iter().find(|c| c.version == channel).ok_or_else(|| trf(".NET {0} is not published in the release feed.", &[&channel]))?;
                        sdk::resolve_download(&found, component)
                    }),
                };
                let download = resolved.unwrap_or_else(|_| sdk::fallback_download(&channel, component));
                let (progress_tx, progress_ctx, progress_key) = (tx.clone(), ctx.clone(), key.clone());
                sdk::install(&paths, &download, &CancelToken::new(), &move |progress| {
                    let _ = progress_tx.send(Msg::InstallProgress(progress_key.clone(), progress));
                    progress_ctx.request_repaint();
                })
            })();
            let _ = tx.send(Msg::InstallDone(key, result));
        });
    }

    /// Runs a dotnet-based tool job (language server install, workload install, NuGet add…).
    pub(super) fn run_tool(&mut self, title: &str, reload_solution: bool, job: impl FnOnce(&DotnetEnv, Box<dyn Fn(&str, bool) + Send + Sync>) -> Result<(), String> + Send + 'static) {
        if self.sdk.busy_tool.is_some() {
            self.toast("Another installation is still running.", None);
            return;
        }
        self.sdk.busy_tool = Some(title.to_string());
        self.tools_log.push((format!("— {title} —"), OutputKind::Command));
        let env = self.env.clone();
        let title = title.to_string();
        self.spawn(move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let sink = Box::new(move |line: &str, is_error: bool| {
                let _ = line_tx.send(Msg::Output(Log::Tools, line.to_string(), if is_error { OutputKind::Error } else { OutputKind::Standard }));
                line_ctx.request_repaint();
            });
            let result = job(&env, sink);
            let _ = tx.send(Msg::ToolDone { title, result, reload_solution });
        });
    }

    pub(super) fn install_language_server(&mut self) {
        let key = LANGUAGE_SERVER_KEY.to_string();
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        // A running server keeps its files open (and locked on Windows).
        self.lsp = None;
        self.sdk.installs.insert(key.clone(), InstallProgress::Downloading { done: 0, total: 0 });
        let paths = self.paths.clone();
        self.spawn_or({ let key = key.clone(); move |e| Msg::InstallDone(key, Err(e)) }, move |tx, ctx| {
            let (progress_tx, progress_ctx, progress_key) = (tx.clone(), ctx.clone(), key.clone());
            let result = sdk::install_language_server(&paths, &CancelToken::new(), &move |progress| {
                let _ = progress_tx.send(Msg::InstallProgress(progress_key.clone(), progress));
                progress_ctx.request_repaint();
            });
            let _ = tx.send(Msg::InstallDone(key, result.map(|_| ())));
        });
    }

    pub(super) fn install_workload(&mut self, id: &str) {
        let id = id.to_string();
        self.run_tool(&trf("Install workload {0}", &[&id]), false, move |env, sink| {
            let spec = env.dotnet(&["workload", "install", &id], None)?;
            match crate::core::process::run(&spec, &CancelToken::new(), sink)? {
                Some(0) => Ok(()),
                Some(code) => Err(trf("dotnet workload install exited with code {0}.", &[&code.to_string()])),
                None => Err("Cancelled.".into()),
            }
        });
    }

    /// Downloads everything that was ticked in the "resources needed" dialog.
    pub(super) fn install_resources(&mut self, resources: &[MissingResource]) {
        for resource in resources {
            match resource.kind {
                ResourceKind::Sdk => self.install_component(&resource.id, Component::Sdk),
                ResourceKind::Runtime => self.install_component(&resource.id, Component::Runtime),
                ResourceKind::AspNetCoreRuntime => self.install_component(&resource.id, Component::AspNetCoreRuntime),
                ResourceKind::Workload => self.install_workload(&resource.id),
                ResourceKind::LanguageServer => self.install_language_server(),
                ResourceKind::Debugger => self.install_debugger(),
                ResourceKind::Grpcurl => self.install_grpcurl(),
            }
        }
        // Stay in the editor: progress is shown in the status bar (and in Settings › SDKs & tools).
        let count = resources.len();
        self.toast(trf("Downloading {0} component(s) into the workspace — progress is shown in the status bar.", &[&count.to_string()]), None);
    }

    pub(super) fn install_grpcurl(&mut self) {
        let key = "grpcurl".to_string();
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        self.sdk.installs.insert(key.clone(), InstallProgress::Downloading { done: 0, total: 0 });
        let paths = self.paths.clone();
        self.spawn_or({ let key = key.clone(); move |e| Msg::InstallDone(key, Err(e)) }, move |tx, ctx| {
            let (progress_tx, progress_ctx, progress_key) = (tx.clone(), ctx.clone(), key.clone());
            let result = crate::core::toolchain::install_grpcurl(&paths, &CancelToken::new(), &move |progress| {
                let _ = progress_tx.send(Msg::InstallProgress(progress_key.clone(), progress));
                progress_ctx.request_repaint();
            });
            let _ = tx.send(Msg::InstallDone(key, result.map(|_| ())));
        });
    }

    pub(super) fn install_debugger(&mut self) {
        let key = ".NET debugger".to_string();
        if self.sdk.installs.contains_key(&key) {
            return;
        }
        self.sdk.installs.insert(key.clone(), InstallProgress::Downloading { done: 0, total: 0 });
        let paths = self.paths.clone();
        self.spawn_or({ let key = key.clone(); move |e| Msg::InstallDone(key, Err(e)) }, move |tx, ctx| {
            let (progress_tx, progress_ctx, progress_key) = (tx.clone(), ctx.clone(), key.clone());
            let result = sdk::install_debugger(&paths, &CancelToken::new(), &move |progress| {
                let _ = progress_tx.send(Msg::InstallProgress(progress_key.clone(), progress));
                progress_ctx.request_repaint();
            });
            let _ = tx.send(Msg::InstallDone(key, result));
        });
    }

    // ------------------------------------------------------------------ updates

    /// Looks for a newer release on GitHub. Automatic checks run at most every six hours.
    pub(super) fn check_for_updates(&mut self, manual: bool) {
        if matches!(self.update, UpdateState::Checking | UpdateState::Downloading(..) | UpdateState::Ready(_)) {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        // Automatic checks: at start and every hour (Settings > Updates can turn them off).
        self.update_checked_at = Some(self.ctx.input(|i| i.time));
        if !manual {
            let enabled = self.db.setting_bool(keys::UPDATE_AUTO_CHECK, true) && self.startup.screenshot.is_none();
            if !enabled {
                return;
            }
        }
        self.db.set_setting(keys::UPDATE_LAST_CHECK, &now.to_string());
        self.update = UpdateState::Checking;
        let skipped = self.db.setting(keys::UPDATE_SKIP).filter(|v| !v.is_empty());
        self.spawn_or(move |e| Msg::UpdateChecked { result: Err(e), manual }, move |tx, _| {
            let _ = tx.send(Msg::UpdateChecked { result: update::check(skipped.as_deref()), manual });
        });
    }

    pub(super) fn install_update(&mut self, release: Release) {
        let Ok(executable) = std::env::current_exe() else {
            self.error("Cannot locate the running executable.");
            return;
        };
        // Back to an earlier version: the one left is not offered again (a later one is).
        self.db.set_setting(keys::UPDATE_SKIP, &update::skipped_after_switch(update::CURRENT_VERSION, &release.version).unwrap_or_default());
        self.update = UpdateState::Downloading(release.clone(), 0.0);
        self.spawn_or(|e| Msg::UpdateInstalled(Err(e)), move |tx, ctx| {
            let (progress_tx, progress_ctx) = (tx.clone(), ctx.clone());
            let result = update::install(&release, &executable, &CancelToken::new(), &move |progress| {
                let _ = progress_tx.send(Msg::UpdateProgress(progress));
                progress_ctx.request_repaint();
            });
            let _ = tx.send(Msg::UpdateInstalled(result));
        });
    }

    /// Starts the freshly installed version and closes this one.
    pub(super) fn restart_into_update(&mut self) {
        // The other windows and the NextIDE waiting in the background save and quit first: the
        // new version must not hand itself over to one of them, still the old one.
        crate::core::instance::quit_others(&self.paths.root, std::time::Duration::from_secs(10));
        self.relaunch(|executable| update::restart(executable, &[]));
    }

    pub(super) fn add_package(&mut self, project: PathBuf, id: String, version: Option<String>) {
        let title = trf("Add {0} to {1}", &[&id, project.file_stem().and_then(|s| s.to_str()).unwrap_or("project")]);
        self.run_tool(&title, true, move |env, sink| match nuget::add_package(env, &project, &id, version.as_deref(), &CancelToken::new(), sink)? {
            Some(0) => Ok(()),
            Some(code) => Err(trf("dotnet add package exited with code {0}.", &[&code.to_string()])),
            None => Err("Cancelled.".into()),
        });
    }

    pub(super) fn remove_package(&mut self, project: PathBuf, id: String) {
        let title = trf("Remove {0}", &[&id]);
        self.run_tool(&title, true, move |env, sink| match nuget::remove_package(env, &project, &id, &CancelToken::new(), sink)? {
            Some(0) => Ok(()),
            Some(code) => Err(trf("dotnet remove package exited with code {0}.", &[&code.to_string()])),
            None => Err("Cancelled.".into()),
        });
    }

    /// Looks for newer versions of every package referenced by the solution.
    pub(super) fn check_nuget_updates(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        if self.nuget.updates_busy {
            return;
        }
        self.nuget.updates_busy = true;
        self.spawn(move |tx, _| {
            let all: Vec<(String, String)> = solution.projects.iter().flat_map(|p| p.packages.iter().filter_map(|r| Some((r.id.clone(), r.version.clone()?)))).collect();
            let found = nuget::check_updates(&all);
            let mut per_project: HashMap<PathBuf, Vec<nuget::PackageUpdate>> = HashMap::new();
            for project in &solution.projects {
                let list: Vec<nuget::PackageUpdate> = project
                    .packages
                    .iter()
                    .filter_map(|r| found.iter().find(|u| u.id.eq_ignore_ascii_case(&r.id) && Some(&u.current) == r.version.as_ref()).cloned())
                    .collect();
                if !list.is_empty() {
                    per_project.insert(project.path.clone(), list);
                }
            }
            let _ = tx.send(Msg::NuGetUpdates(per_project));
        });
    }

    pub(super) fn update_packages(&mut self, project: PathBuf, packages: Vec<(String, String)>) {
        let title = if packages.len() == 1 { trf("Update {0} to {1}", &[&packages[0].0, &packages[0].1]) } else { trf("Update {0} packages", &[&packages.len().to_string()]) };
        self.run_tool(&title, true, move |env, sink| {
            let sink: std::sync::Arc<dyn Fn(&str, bool) + Send + Sync> = std::sync::Arc::from(sink);
            for (id, version) in &packages {
                let line_sink = sink.clone();
                match nuget::add_package(env, &project, id, Some(version), &CancelToken::new(), move |line, error| line_sink(line, error))? {
                    Some(0) => {}
                    Some(code) => return Err(trf("dotnet add package {0} exited with code {1}.", &[&id, &code.to_string()])),
                    None => return Err("Cancelled.".into()),
                }
            }
            Ok(())
        });
    }

    pub(super) fn search_nuget(&mut self) {
        self.nuget.generation += 1;
        self.nuget.busy = true;
        self.nuget.searched = self.nuget.query.clone();
        let (generation, query, prerelease) = (self.nuget.generation, self.nuget.query.clone(), self.nuget.prerelease);
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::NuGetResults(generation, nuget::search(&query, prerelease, 30)));
        });
    }

    pub(super) fn search_in_files(&mut self) {
        let Some(solution) = self.solution.clone() else { return };
        self.search.generation += 1;
        self.search.busy = true;
        self.search.searched = self.search.query.clone();
        self.search.replace.options = self.search.options;
        let (generation, query, options, index) = (self.search.generation, self.search.query.clone(), self.search.options, self.index.clone());
        self.spawn(move |tx, _| {
            let _ = tx.send(Msg::SearchResults(generation, index.search_text(&solution.root, &query, options, 2000)));
        });
    }

    pub(super) fn create_project(&mut self, request: NewProject) {
        if self.env.active().is_none() {
            self.error(sdk::NO_SDK);
            return;
        }
        self.tools_log.push((format!("— New project {} —", request.name), OutputKind::Command));
        self.show_tool(Tool::Tools);
        let env = self.env.clone();
        self.spawn(move |tx, ctx| {
            let (line_tx, line_ctx) = (tx.clone(), ctx.clone());
            let result = templates::create(&env, &request, &CancelToken::new(), move |line| {
                let _ = line_tx.send(Msg::Output(Log::Tools, line, OutputKind::Standard));
                line_ctx.request_repaint();
            });
            let _ = tx.send(Msg::ProjectCreated(result));
        });
    }

    // ----------------------------------------------------------------- messages

    fn handle_messages(&mut self) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Msg::Output(log, line, kind) => {
                    let list = self.log(log);
                    list.push((line, kind));
                    if list.len() > 20_000 {
                        list.drain(..5_000);
                    }
                }
                Msg::BuildFinished(result) => {
                    self.build_cancel = None;
                    match result {
                        Ok(result) => {
                            let (errors, warnings) = (result.errors(), result.warnings());
                            let action = result.action;
                            self.build_diagnostics = result.diagnostics;
                            // Packages may have come: check them again, and tell the language
                            // server that the restore files changed (it reloads the projects).
                            if matches!(action, BuildAction::Restore | BuildAction::Build | BuildAction::Rebuild) && !result.cancelled {
                                self.check_restores(false);
                                if let Some(solution) = &self.solution {
                                    let assets: Vec<PathBuf> = solution.projects.iter().filter(|p| p.is_dotnet()).map(|p| p.dir().join("obj").join("project.assets.json")).collect();
                                    if let Some(lsp) = &self.lsp {
                                        lsp.files_changed(&assets);
                                    }
                                }
                            }
                            if result.cancelled {
                                self.toast("Build cancelled.", None);
                            } else if result.success {
                                self.toast(trf("{0} succeeded in {1}s", &[tr(result.action.label()), &format!("{:.1}", result.seconds)]), Some(Severity::Info));
                                if warnings == 0 && self.layout.visible(Tool::Build) && self.startup.screenshot.is_none() {
                                    // Leave the log visible; nothing to fix.
                                }
                            } else {
                                self.toast(trf("{0} failed: {1} error(s), {2} warning(s)", &[tr(result.action.label()), &errors.to_string(), &warnings.to_string()]), Some(Severity::Error));
                                self.show_tool(Tool::Problems);
                            }
                            self.explorer.refresh();
                        }
                        Err(error) => self.error(error),
                    }
                }
                Msg::RunFinished(result) => {
                    self.run_cancel = None;
                    if let Err(error) = result {
                        self.error(error);
                    }
                }
                Msg::IndexProgress(done, total) => self.index_progress = Some((done, total)),
                Msg::IndexDone(result) => {
                    self.index_progress = None;
                    match result {
                        Ok(stats) => self.index_stats = Some(stats),
                        Err(error) if error != "Cancelled." => self.error(trf("Indexing failed: {0}", &[&error])),
                        Err(_) => {}
                    }
                }
                Msg::SearchResults(generation, results) => {
                    if generation == self.search.generation {
                        self.search.results = self.with_open_documents(results);
                        self.search.busy = false;
                    }
                }
                Msg::ReplacedInFiles { results, in_buffers, buffer_files } => self.replaced_in_files(results, in_buffers, buffer_files),
                Msg::Channels(result) => {
                    self.sdk.loading = false;
                    self.sdk.channels = Some(result);
                }
                Msg::InstallProgress(key, progress) => {
                    self.sdk.installs.insert(key, progress);
                }
                Msg::Toolchains(statuses) => self.on_toolchains(statuses),
                Msg::DbSchema(path, result) => self.on_database_schema(path, result),
                Msg::DbPage(generation, result) => self.on_database_page(generation, result),
                Msg::DbScript { generation, path, changed, result } => self.on_database_script(generation, path, changed, result),
                Msg::DbFound(found) => self.database.found = Some(found),
                Msg::Git(apply) => apply(self),
                Msg::Analysis(apply) => apply(self),
                Msg::ToolchainInstalled(component, result) => self.on_component_installed(component, result),
                Msg::InstallDone(key, result) => {
                    self.sdk.installs.remove(&key);
                    match result {
                        Ok(()) if key == ".NET debugger" => {
                            self.toast("Debugger installed. Press the debug button to start.", Some(Severity::Info));
                            self.refresh_storage();
                        }
                        Ok(()) if key == "grpcurl" => {
                            self.toast("grpcurl installed in the workspace. Send the gRPC request again.", Some(Severity::Info));
                            self.refresh_storage();
                        }
                        Ok(()) => {
                            self.toast(trf("{0} installed in the workspace.", &[tr(&key)]), Some(Severity::Info));
                            self.refresh_resources(false);
                            self.refresh_storage();
                            self.prepare_language_server();
                        }
                        Err(error) => self.error(trf("{0}: {1}", &[tr(&key), tr(&error)])),
                    }
                }
                Msg::Workloads(list) => {
                    self.sdk.workloads = Some(list);
                    self.refresh_resources(false);
                }
                Msg::NuGetResults(generation, result) => {
                    if generation == self.nuget.generation {
                        self.nuget.results = Some(result);
                        self.nuget.busy = false;
                    }
                }
                Msg::ToolDone { title, result, reload_solution } => {
                    self.sdk.busy_tool = None;
                    match result {
                        Ok(()) => {
                            self.toast(trf("{0}: done.", &[&title]), Some(Severity::Info));
                            self.refresh_workloads();
                            self.refresh_storage();
                            if reload_solution {
                                self.reload_solution();
                                self.check_nuget_updates();
                                self.explorer.refresh();
                                if let Some(lsp) = &self.lsp {
                                    let projects: Vec<PathBuf> = self.solution.iter().flat_map(|s| s.projects.iter().map(|p| p.path.clone())).collect();
                                    lsp.files_changed(&projects);
                                }
                            } else {
                                self.refresh_resources(false);
                                self.prepare_language_server();
                            }
                        }
                        Err(error) => {
                            self.error(trf("{0}: {1}", &[&title, tr(&error)]));
                            self.show_tool(Tool::Tools);
                        }
                    }
                }
                Msg::ProjectCreated(result) => match result {
                    Ok(path) => {
                        let reopen = self.solution.as_ref().map(|s| s.path == path).unwrap_or(false);
                        if reopen {
                            self.reload_solution();
                            self.explorer.refresh();
                            self.restart_language_server();
                        } else {
                            self.request_open_solution(&path);
                        }
                        self.toast("Project created.", Some(Severity::Info));
                    }
                    Err(error) => self.error(error),
                },
                Msg::Restored(result) => {
                    self.restoring = false;
                    if let Err(error) = result {
                        self.tools_log.push((error, OutputKind::Error));
                    }
                    self.explorer.refresh();
                    self.start_language_server();
                }
                Msg::StorageSizes(sizes) => self.sdk.sizes = sizes,
                Msg::QuickText(generation, hits) => self.quick_text = Some((generation, hits)),
                Msg::AiSuggestion { generation, path, version, at, result } => self.handle_ai_suggestion(generation, path, version, at, result),
                Msg::AiModels(result) => self.handle_ai_models(result),
                Msg::AiTest(result) => self.handle_ai_test(result),
                Msg::NetworkTested(results) => self.handle_network_test(results),
                Msg::HoverExplained { path, start, result } => self.on_hover_explained(path, start, result),
                Msg::TestsDiscovered(project, cases) => self.on_tests_discovered(project, cases),
                Msg::TestEvent(event) => self.on_test_event(event),
                Msg::TestOutput(line, is_error) => {
                    // Bounded: a chatty suite must not grow the window without limit.
                    if self.tests.output.len() >= 20_000 {
                        self.tests.output.drain(..5_000);
                    }
                    self.tests.output.push((line, is_error));
                }
                Msg::TestsFinished { cancelled, error } => self.on_tests_finished(cancelled, error),
                Msg::SecurityInventory { dependencies, notes, rules } => self.on_security_inventory(dependencies, notes, rules),
                Msg::SecurityProgress(done, total) => self.security.progress = Some((done, total)),
                Msg::SecurityChecked(result) => self.on_security_checked(result),
                Msg::SecurityReview { findings, done, total, last } => self.on_security_review(findings, done, total, last),
                Msg::ChatDelta { generation, text } => self.on_chat_delta(generation, text),
                Msg::Instance(request) => self.on_instance_request(request),
                Msg::Quit => self.quit(),
                Msg::ChatReasoning { generation, text } => self.on_chat_reasoning(generation, text),
                Msg::ChatDone { generation, error } => self.on_chat_done(generation, error),
                Msg::CodeVision { path, version, lenses } => self.on_code_vision(path, version, lenses),
                Msg::LocalAiStarted(result) => self.handle_local_started(result),
                Msg::GpuDetected(gpu, ram) => self.on_gpu_detected(gpu, ram),
                Msg::NuGetUpdates(updates) => {
                    self.nuget.updates_busy = false;
                    self.nuget.updates = updates;
                }
                Msg::RestoreChecked(checks, install) => {
                    self.nuget.checking = false;
                    self.nuget.checks = checks;
                    if install {
                        self.install_dependencies_once();
                    }
                }
                Msg::FontsScanned(fonts) => {
                    self.fonts_scanning = false;
                    self.system_fonts = Some(fonts);
                }
                Msg::PluginsLoaded(root, list) => self.on_plugins_loaded(root, list),
                Msg::ExternalToolDone(name, result) => self.on_external_tool_done(name, result),
                Msg::Remote(apply) => apply(self),
                Msg::Http(apply) => apply(self),
                Msg::WorkerPanicked(text) => self.error(trf("An internal error stopped a background task: {0} (details in logs/crash.log)", &[&text])),
                Msg::DebugReady(result) => match result {
                    Ok((program, launch)) => self.launch_debugger(program, launch),
                    Err(error) => self.error(error),
                },
                Msg::Debug(msg) => self.on_debug_msg(msg),
                Msg::UpdateChecked { result, manual } => {
                    self.update = UpdateState::Idle;
                    match result {
                        Ok(Some(release)) => {
                            self.update = UpdateState::Available(release.clone());
                            // Asked from the settings: the dialog; found by the automatic check:
                            // a notification in the top right corner, as Discord does.
                            if manual && self.dialog.is_none() {
                                self.dialog = Some(Dialog::Update);
                            }
                        }
                        Ok(None) if manual => self.toast(trf("NextIDE {0} is up to date.", &[update::CURRENT_VERSION]), Some(Severity::Info)),
                        Err(error) if manual => self.error(trf("Could not check for updates: {0}", &[&error.to_string()])),
                        _ => {}
                    }
                }
                Msg::UpdateProgress(progress) => {
                    if let (UpdateState::Downloading(_, fraction), InstallProgress::Downloading { done, total }) = (&mut self.update, &progress) {
                        *fraction = if *total > 0 { *done as f32 / *total as f32 } else { 0.0 };
                    }
                }
                Msg::UpdateInstalled(result) => {
                    let release = match std::mem::take(&mut self.update) {
                        UpdateState::Downloading(release, _) => Some(release),
                        _ => None,
                    };
                    match (result, release) {
                        (Ok(()), Some(release)) => {
                            self.update = UpdateState::Ready(release);
                        }
                        (Err(error), release) => {
                            self.update = release.map(UpdateState::Available).unwrap_or_default();
                            self.error(trf("Update failed: {0}", &[&error.to_string()]));
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Per-frame housekeeping before painting.
    pub(super) fn tick(&mut self) {
        let now = self.ctx.input(|i| i.time);
        self.handle_messages();
        self.handle_lsp_events();
        self.handle_debug_events();
        self.pump_documents(now);
        self.pump_disk(now);
        self.sync_instance_title();
        self.pump_ai(now);
        self.pump_code_vision(now);
        self.pump_inlay_hints(now);
        self.pump_usage_highlights(now);
        self.pump_semantic_tokens(now);
        self.pump_workspace_diagnostics(now);
        self.pump_preview(now);
        self.pump_git(now);
        self.pump_analysis(now);
        if self.snackbar.as_ref().map(|s| now > s.until).unwrap_or(false) {
            self.snackbar = None;
        }
    }

    /// Errors and warnings of the whole solution, as the Problems window lists them.
    pub(super) fn problem_counts(&self) -> (usize, usize) {
        self.problems();
        self.problems_cache.borrow().as_ref().map(|c| (c.errors, c.warnings)).unwrap_or((0, 0))
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.save_session();
        self.stop();
        self.lsp = None;
        self.servers.clear();
        self.db.optimize();
    }
}

/// A hint of the server as the editor draws it, as in Rider: a type given before a name
/// (Roslyn's `var int total`) goes after it (`var total :int`), and a type hint can be clicked
/// to go to its type.
fn inlay_from_lsp(buffer: &Buffer, hint: lsp::InlayHint) -> super::editor::Inlay {
    let at = buffer.from_lsp(hint.position.line, hint.position.character);
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let starts_name = buffer.char(at).is_some_and(|c| is_name(c) || c == '@');
    if hint.kind == 1 && starts_name {
        let mut end = at + 1;
        while buffer.char(end).is_some_and(is_name) {
            end += 1;
        }
        let label = if hint.label.starts_with(':') { hint.label } else { format!(":{}", hint.label) };
        return super::editor::Inlay { at: end, text: label, caret_after: false, pad_left: true, pad_right: false, target: Some(at) };
    }
    super::editor::Inlay {
        at,
        text: hint.label,
        caret_after: hint.kind == 2 || hint.padding_right,
        pad_left: hint.padding_left,
        pad_right: hint.padding_right,
        // `new()` → `new Customer()`: the type of what `new` creates.
        target: (hint.kind == 1).then(|| at.saturating_sub(1)),
    }
}

/// Runs a background job; when it panics, tells it and sends the message that ends it.
fn guarded<M: Into<Option<Msg>>>(tx: &Sender<Msg>, ctx: &egui::Context, fallback: impl FnOnce(String) -> M, work: impl FnOnce(&Sender<Msg>, &egui::Context)) {
    if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(tx, ctx))) {
        let text = panic_text(payload.as_ref());
        let _ = tx.send(Msg::WorkerPanicked(text.clone()));
        if let Some(message) = fallback(text).into() {
            let _ = tx.send(message);
        }
    }
    ctx.request_repaint();
    crate::core::memory::release_soon();
}

/// The message of a panic.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| payload.downcast_ref::<String>().cloned()).unwrap_or_else(|| "unknown error".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_in_a_background_job_ends_it_with_an_error() {
        let (tx, rx) = crossbeam_channel::unbounded();
        let ctx = egui::Context::default();
        // A run whose worker panics: the interface gets the error and the end of the run.
        guarded(&tx, &ctx, |e| Msg::RunFinished(Err(e)), |_, _| panic!("index out of bounds"));
        assert!(matches!(rx.try_recv(), Ok(Msg::WorkerPanicked(text)) if text == "index out of bounds"));
        assert!(matches!(rx.try_recv(), Ok(Msg::RunFinished(Err(text))) if text == "index out of bounds"));
        // A job that ends well sends what it sends, nothing else.
        guarded(&tx, &ctx, |_| None, |tx, _| {
            let _ = tx.send(Msg::IndexProgress(1, 2));
        });
        assert!(matches!(rx.try_recv(), Ok(Msg::IndexProgress(1, 2))));
        assert!(rx.try_recv().is_err());
    }
}
