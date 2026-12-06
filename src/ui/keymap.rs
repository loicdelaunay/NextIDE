//! Keyboard presets. Every shortcut of the IDE goes through a [`Keymap`], so the whole set
//! can be switched between the conventions of Visual Studio Code, Visual Studio and Rider
//! (IntelliJ keymap), including two-stroke chords such as `Ctrl+K Ctrl+D`.

use egui::{Event, Key, Modifiers};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Command {
    // Application
    Save,
    SaveAll,
    SearchEverywhere,
    RecentFiles,
    FindInFiles,
    ReplaceInFiles,
    GoToLine,
    Build,
    Run,
    Stop,
    CloseTab,
    NextTab,
    PreviousTab,
    NavigateBack,
    NavigateForward,
    NextBookmark,
    PreviousBookmark,
    ShowBookmarks,
    NewProject,
    OpenFolder,
    Settings,
    ToggleExplorer,
    ToggleToolWindows,
    Debug,
    StepOver,
    StepInto,
    StepOut,
    Evaluate,
    ToggleChat,
    ToggleTerminal,
    /// The Git window, its commit message focused.
    GitCommit,
    /// The TODO tool window.
    ShowTodo,
    /// The code cleanup dialog (current file, a project or the solution).
    CodeCleanup,
    // Editor
    Undo,
    Redo,
    SelectAll,
    ExtendSelection,
    ShrinkSelection,
    /// Multiple carets: above / below, next occurrence (skip it, remove the last added), all
    /// occurrences; column selection by a line or a column, and its mode.
    AddCaretAbove,
    AddCaretBelow,
    AddNextOccurrence,
    SkipOccurrence,
    RemoveLastCaret,
    SelectAllOccurrences,
    ColumnSelectUp,
    ColumnSelectDown,
    ColumnSelectLeft,
    ColumnSelectRight,
    ColumnSelectionMode,
    /// Code folding at the caret, everywhere; soft word wrap of the editor.
    FoldAtCaret,
    UnfoldAtCaret,
    ToggleFold,
    FoldAll,
    UnfoldAll,
    ToggleWordWrap,
    DuplicateLine,
    DeleteLine,
    ToggleComment,
    MoveLineUp,
    MoveLineDown,
    Find,
    Replace,
    FindNext,
    FindPrevious,
    Complete,
    ParameterInfo,
    QuickDocumentation,
    Format,
    GoToDefinition,
    FindUsages,
    Rename,
    ToggleBreakpoint,
    ToggleBookmark,
    RunToCursor,
    ShowActions,
    /// Rider's "Refactor This": the refactorings available at the caret.
    RefactorThis,
    /// Rider's "Generate": constructors, members, overrides… for the type at the caret.
    Generate,
    TypeHierarchy,
    CallHierarchy,
}

impl Command {
    pub const ALL: [Command; 79] = [
        Command::Save, Command::SaveAll, Command::SearchEverywhere, Command::RecentFiles, Command::FindInFiles, Command::ReplaceInFiles, Command::GoToLine, Command::Build, Command::Run,
        Command::Stop, Command::CloseTab, Command::NextTab, Command::PreviousTab, Command::NavigateBack, Command::NavigateForward, Command::NextBookmark, Command::PreviousBookmark, Command::ShowBookmarks, Command::NewProject, Command::OpenFolder, Command::Settings,
        Command::ToggleExplorer, Command::ToggleToolWindows, Command::Debug, Command::StepOver, Command::StepInto, Command::StepOut, Command::Evaluate, Command::ToggleChat, Command::ToggleTerminal, Command::GitCommit, Command::ShowTodo, Command::CodeCleanup, Command::Undo, Command::Redo, Command::SelectAll, Command::ExtendSelection, Command::ShrinkSelection,
        Command::AddCaretAbove, Command::AddCaretBelow, Command::AddNextOccurrence, Command::SkipOccurrence, Command::RemoveLastCaret, Command::SelectAllOccurrences,
        Command::ColumnSelectUp, Command::ColumnSelectDown, Command::ColumnSelectLeft, Command::ColumnSelectRight, Command::ColumnSelectionMode,
        Command::FoldAtCaret, Command::UnfoldAtCaret, Command::ToggleFold, Command::FoldAll, Command::UnfoldAll, Command::ToggleWordWrap, Command::DuplicateLine,
        Command::DeleteLine, Command::ToggleComment, Command::MoveLineUp, Command::MoveLineDown, Command::Find, Command::Replace, Command::FindNext,
        Command::FindPrevious, Command::Complete, Command::ParameterInfo, Command::QuickDocumentation, Command::Format, Command::GoToDefinition, Command::FindUsages,
        Command::Rename, Command::ToggleBreakpoint, Command::RunToCursor, Command::ToggleBookmark, Command::ShowActions,
        Command::RefactorThis, Command::Generate, Command::TypeHierarchy, Command::CallHierarchy,
    ];

    /// Editor commands only fire while the code editor has keyboard focus, so that text
    /// fields keep their own undo, select-all, etc.
    pub fn is_editor(self) -> bool {
        (self as u8) >= (Command::Undo as u8)
    }

    /// Icon shown next to the command in menus and in "search everywhere".
    pub fn icon(self) -> &'static str {
        use super::icons::*;
        match self {
            Command::Save | Command::SaveAll => SAVE,
            Command::SearchEverywhere => SEARCH,
            Command::RecentFiles => HISTORY,
            Command::FindInFiles => MANAGE_SEARCH,
            Command::ReplaceInFiles => FIND_REPLACE,
            Command::GoToLine => FORMAT_ALIGN_LEFT,
            Command::Build => CONSTRUCTION,
            Command::Run => PLAY_ARROW,
            Command::Debug => BUG_REPORT,
            Command::StepOver => ARROW_FORWARD,
            Command::StepInto => ARROW_DOWNWARD,
            Command::StepOut => ARROW_UPWARD,
            Command::Evaluate => FUNCTION,
            Command::Stop => STOP,
            Command::CloseTab => TAB_CLOSE,
            Command::NextTab => KEYBOARD_ARROW_RIGHT,
            Command::PreviousTab => KEYBOARD_ARROW_LEFT,
            Command::NavigateBack => ARROW_BACK,
            Command::NavigateForward => ARROW_FORWARD,
            Command::ToggleBookmark => LABEL,
            Command::NextBookmark => KEYBOARD_ARROW_DOWN,
            Command::PreviousBookmark => KEYBOARD_ARROW_UP,
            Command::ShowBookmarks => LIST,
            Command::NewProject => ADD,
            Command::OpenFolder => FOLDER_OPEN,
            Command::Settings => SETTINGS,
            Command::ToggleExplorer => VIEW_SIDEBAR,
            Command::ToggleToolWindows => DOCK_TO_BOTTOM,
            Command::ToggleChat => SMART_TOY,
            Command::ToggleTerminal => TERMINAL,
            Command::GitCommit => ACCOUNT_TREE,
            Command::ShowTodo => CHECKLIST,
            Command::CodeCleanup => CLEANING_SERVICES,
            Command::Undo => UNDO,
            Command::Redo => REDO,
            Command::SelectAll => SELECT_ALL,
            Command::ExtendSelection => UNFOLD_MORE,
            Command::ShrinkSelection => UNFOLD_LESS,
            Command::AddCaretAbove => ARROW_UPWARD,
            Command::AddCaretBelow => ARROW_DOWNWARD,
            Command::AddNextOccurrence | Command::SelectAllOccurrences => SELECT_ALL,
            Command::SkipOccurrence => KEYBOARD_ARROW_RIGHT,
            Command::RemoveLastCaret => UNDO,
            Command::ColumnSelectUp => KEYBOARD_ARROW_UP,
            Command::ColumnSelectDown => KEYBOARD_ARROW_DOWN,
            Command::ColumnSelectLeft => KEYBOARD_ARROW_LEFT,
            Command::ColumnSelectRight => KEYBOARD_ARROW_RIGHT,
            Command::ColumnSelectionMode => TABLE,
            Command::FoldAtCaret | Command::FoldAll => UNFOLD_LESS,
            Command::UnfoldAtCaret | Command::UnfoldAll => UNFOLD_MORE,
            Command::ToggleFold => CHEVRON_RIGHT,
            Command::ToggleWordWrap => WRAP_TEXT,
            Command::DuplicateLine => CONTENT_COPY,
            Command::DeleteLine => DELETE,
            Command::ToggleComment => COMMENT,
            Command::MoveLineUp => ARROW_UPWARD,
            Command::MoveLineDown => ARROW_DOWNWARD,
            Command::Find => FIND_IN_PAGE,
            Command::Replace => FIND_REPLACE,
            Command::FindNext => ARROW_DOWNWARD,
            Command::FindPrevious => ARROW_UPWARD,
            Command::Complete => AUTO_AWESOME,
            Command::ParameterInfo => INFO,
            Command::QuickDocumentation => ARTICLE,
            Command::Format => FORMAT_PAINT,
            Command::GoToDefinition => OPEN_IN_NEW,
            Command::FindUsages => MANAGE_SEARCH,
            Command::Rename => EDIT_NOTE,
            Command::ToggleBreakpoint => FIBER_MANUAL_RECORD,
            Command::RunToCursor => REDO,
            Command::ShowActions => LIGHTBULB,
            Command::RefactorThis => AUTO_FIX_HIGH,
            Command::Generate => NOTE_ADD,
            Command::TypeHierarchy | Command::CallHierarchy => SCHEMA,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Command::Save => "Save",
            Command::SaveAll => "Save all",
            Command::SearchEverywhere => "Search everywhere",
            Command::RecentFiles => "Recent files",
            Command::FindInFiles => "Find in files",
            Command::ReplaceInFiles => "Replace in files",
            Command::GoToLine => "Go to line",
            Command::Build => "Build solution",
            Command::Run => "Run without debugging",
            Command::Debug => "Debug / continue",
            Command::StepOver => "Step over",
            Command::StepInto => "Step into",
            Command::StepOut => "Step out",
            Command::ToggleBreakpoint => "Toggle breakpoint",
            Command::Evaluate => "Evaluate expression",
            Command::RunToCursor => "Run to cursor",
            Command::Stop => "Stop",
            Command::CloseTab => "Close tab",
            Command::NextTab => "Next tab",
            Command::PreviousTab => "Previous tab",
            Command::NavigateBack => "Navigate back",
            Command::NavigateForward => "Navigate forward",
            Command::ToggleBookmark => "Toggle bookmark",
            Command::NextBookmark => "Next bookmark",
            Command::PreviousBookmark => "Previous bookmark",
            Command::ShowBookmarks => "Show bookmarks",
            Command::NewProject => "New project",
            Command::OpenFolder => "Open folder",
            Command::Settings => "Settings",
            Command::ToggleExplorer => "Show / hide the explorer",
            Command::ToggleToolWindows => "Show / hide the tool windows",
            Command::ToggleChat => "Show / hide the AI chat",
            Command::ToggleTerminal => "Show / hide the terminal",
            Command::GitCommit => "Git: commit",
            Command::ShowTodo => "TODO comments",
            Command::CodeCleanup => "Code cleanup…",
            Command::Undo => "Undo",
            Command::Redo => "Redo",
            Command::SelectAll => "Select all",
            Command::ExtendSelection => "Extend selection",
            Command::ShrinkSelection => "Shrink selection",
            Command::AddCaretAbove => "Add caret above",
            Command::AddCaretBelow => "Add caret below",
            Command::AddNextOccurrence => "Add next occurrence",
            Command::SkipOccurrence => "Skip occurrence (move the last caret to the next one)",
            Command::RemoveLastCaret => "Remove the last caret added",
            Command::SelectAllOccurrences => "Select all occurrences",
            Command::ColumnSelectUp => "Column selection: line up",
            Command::ColumnSelectDown => "Column selection: line down",
            Command::ColumnSelectLeft => "Column selection: column left",
            Command::ColumnSelectRight => "Column selection: column right",
            Command::ColumnSelectionMode => "Column selection mode",
            Command::FoldAtCaret => "Fold",
            Command::UnfoldAtCaret => "Unfold",
            Command::ToggleFold => "Toggle fold",
            Command::FoldAll => "Fold all (to definitions)",
            Command::UnfoldAll => "Unfold all",
            Command::ToggleWordWrap => "Word wrap",
            Command::DuplicateLine => "Duplicate line",
            Command::DeleteLine => "Delete line",
            Command::ToggleComment => "Toggle line comment",
            Command::MoveLineUp => "Move line up",
            Command::MoveLineDown => "Move line down",
            Command::Find => "Find in file",
            Command::Replace => "Replace in file",
            Command::FindNext => "Find next",
            Command::FindPrevious => "Find previous",
            Command::Complete => "Code completion",
            Command::ParameterInfo => "Parameter info",
            Command::QuickDocumentation => "Quick documentation",
            Command::Format => "Format document",
            Command::GoToDefinition => "Go to definition",
            Command::FindUsages => "Find usages",
            Command::Rename => "Rename symbol",
            Command::ShowActions => "Show context actions (fixes)",
            Command::RefactorThis => "Refactor this…",
            Command::Generate => "Generate…",
            Command::TypeHierarchy => "Type hierarchy",
            Command::CallHierarchy => "Call hierarchy",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    VsCode,
    VisualStudio,
    Rider,
}

impl Preset {
    pub const ALL: [Preset; 3] = [Preset::VsCode, Preset::VisualStudio, Preset::Rider];

    pub fn id(self) -> &'static str {
        match self {
            Preset::VsCode => "vscode",
            Preset::VisualStudio => "visualstudio",
            Preset::Rider => "rider",
        }
    }

    pub fn from_id(id: &str) -> Self {
        Self::ALL.into_iter().find(|p| p.id() == id).unwrap_or(Preset::VsCode)
    }

    pub fn title(self) -> &'static str {
        match self {
            Preset::VsCode => "VS Code",
            Preset::VisualStudio => "Visual Studio",
            Preset::Rider => "Rider",
        }
    }

    /// The bindings of the preset. Several shortcuts may trigger the same command; the
    /// first one listed is the one shown in menus.
    fn table(self) -> &'static [(&'static str, Command)] {
        use Command::*;
        match self {
            Preset::VsCode => &[
                ("Ctrl+S", Save), ("Ctrl+K S", SaveAll), ("Ctrl+P", SearchEverywhere), ("Ctrl+T", SearchEverywhere), ("Ctrl+E", RecentFiles),
                ("Ctrl+Shift+F", FindInFiles), ("Ctrl+Shift+H", ReplaceInFiles), ("Ctrl+G", GoToLine), ("Ctrl+Shift+B", Build), ("F5", Debug), ("Ctrl+F5", Run),
                ("F10", StepOver), ("F11", StepInto), ("Shift+F11", StepOut), ("F9", ToggleBreakpoint),
                ("Ctrl+F10", RunToCursor), ("Ctrl+Shift+Y", Evaluate),
                ("Shift+F5", Stop), ("Ctrl+W", CloseTab), ("Ctrl+F4", CloseTab), ("Ctrl+Tab", NextTab), ("Ctrl+PageDown", NextTab),
                ("Ctrl+Shift+Tab", PreviousTab), ("Ctrl+PageUp", PreviousTab), ("Alt+Left", NavigateBack), ("Alt+Right", NavigateForward),
                ("Ctrl+Shift+N", NewProject), ("Ctrl+K Ctrl+O", OpenFolder),
                ("Ctrl+,", Settings), ("Ctrl+B", ToggleExplorer), ("Ctrl+J", ToggleToolWindows), ("Ctrl+Alt+I", ToggleChat), ("Ctrl+`", ToggleTerminal), ("Ctrl+Shift+G", GitCommit),
                ("Ctrl+Z", Undo), ("Ctrl+Y", Redo), ("Ctrl+Shift+Z", Redo), ("Ctrl+A", SelectAll), ("Shift+Alt+Right", ExtendSelection), ("Shift+Alt+Left", ShrinkSelection), ("Shift+Alt+Down", DuplicateLine),
                ("Ctrl+Shift+K", DeleteLine), ("Ctrl+/", ToggleComment), ("Alt+Up", MoveLineUp), ("Alt+Down", MoveLineDown),
                ("Ctrl+F", Find), ("Ctrl+H", Replace), ("F3", FindNext), ("Shift+F3", FindPrevious), ("Ctrl+Space", Complete), ("Ctrl+Shift+Space", ParameterInfo),
                ("Ctrl+K Ctrl+I", QuickDocumentation), ("Shift+Alt+F", Format), ("F12", GoToDefinition), ("Shift+F12", FindUsages), ("F2", Rename),
                ("Ctrl+.", ShowActions), ("Alt+Enter", ShowActions),
                ("Ctrl+Shift+R", RefactorThis), ("Alt+Insert", Generate), ("Ctrl+K Ctrl+E", CodeCleanup), ("Ctrl+Alt+H", TypeHierarchy), ("Shift+Alt+H", CallHierarchy),
                ("Ctrl+Shift+Alt+T", ShowTodo),
                ("Ctrl+K Ctrl+K", ToggleBookmark), ("Ctrl+K Ctrl+N", NextBookmark), ("Ctrl+K Ctrl+P", PreviousBookmark), ("Ctrl+K Ctrl+W", ShowBookmarks),
                ("Ctrl+Alt+Up", AddCaretAbove), ("Ctrl+Alt+Down", AddCaretBelow), ("Ctrl+D", AddNextOccurrence), ("Ctrl+K Ctrl+D", SkipOccurrence), ("Ctrl+U", RemoveLastCaret),
                ("Ctrl+Shift+L", SelectAllOccurrences), ("Ctrl+Shift+Alt+Up", ColumnSelectUp), ("Ctrl+Shift+Alt+Down", ColumnSelectDown), ("Ctrl+Shift+Alt+Left", ColumnSelectLeft),
                ("Ctrl+Shift+Alt+Right", ColumnSelectRight), ("Shift+Alt+Insert", ColumnSelectionMode),
                ("Ctrl+Shift+[", FoldAtCaret), ("Ctrl+Shift+]", UnfoldAtCaret), ("Ctrl+K Ctrl+L", ToggleFold), ("Ctrl+K Ctrl+0", FoldAll), ("Ctrl+K Ctrl+J", UnfoldAll), ("Alt+Z", ToggleWordWrap),
            ],
            Preset::VisualStudio => &[
                ("Ctrl+S", Save), ("Ctrl+Shift+S", SaveAll), ("Ctrl+T", SearchEverywhere), ("Ctrl+,", SearchEverywhere), ("Ctrl+E", RecentFiles),
                ("Ctrl+Shift+F", FindInFiles), ("Ctrl+Shift+H", ReplaceInFiles), ("Ctrl+G", GoToLine), ("Ctrl+Shift+B", Build), ("F6", Build), ("F5", Debug), ("Ctrl+F5", Run),
                ("F10", StepOver), ("F11", StepInto), ("Shift+F11", StepOut), ("F9", ToggleBreakpoint),
                ("Ctrl+F10", RunToCursor), ("Shift+F9", Evaluate),
                ("Shift+F5", Stop), ("Ctrl+F4", CloseTab), ("Ctrl+Tab", NextTab), ("Ctrl+Shift+Tab", PreviousTab),
                ("Ctrl+-", NavigateBack), ("Ctrl+Shift+-", NavigateForward), ("Ctrl+Shift+N", NewProject), ("Ctrl+Shift+Alt+O", OpenFolder), ("Ctrl+Alt+S", Settings), ("Ctrl+Alt+L", ToggleExplorer),
                ("Ctrl+Alt+O", ToggleToolWindows), ("Ctrl+Alt+I", ToggleChat), ("Ctrl+`", ToggleTerminal), ("Ctrl+0 Ctrl+G", GitCommit),
                ("Ctrl+Z", Undo), ("Ctrl+Y", Redo), ("Ctrl+Shift+Z", Redo), ("Ctrl+A", SelectAll), ("Shift+Alt+Right", ExtendSelection), ("Shift+Alt+Left", ShrinkSelection), ("Ctrl+D", DuplicateLine),
                ("Ctrl+Shift+L", DeleteLine), ("Ctrl+K Ctrl+/", ToggleComment), ("Ctrl+K Ctrl+C", ToggleComment), ("Ctrl+/", ToggleComment),
                ("Alt+Up", MoveLineUp), ("Alt+Down", MoveLineDown), ("Ctrl+F", Find), ("Ctrl+H", Replace), ("F3", FindNext), ("Shift+F3", FindPrevious),
                ("Ctrl+Space", Complete), ("Ctrl+J", Complete), ("Ctrl+Shift+Space", ParameterInfo), ("Ctrl+K Ctrl+I", QuickDocumentation), ("Ctrl+K Ctrl+D", Format),
                ("F12", GoToDefinition), ("Shift+F12", FindUsages), ("Ctrl+R Ctrl+R", Rename), ("F2", Rename),
                ("Ctrl+.", ShowActions), ("Alt+Enter", ShowActions),
                ("Ctrl+Shift+R", RefactorThis), ("Alt+Insert", Generate), ("Ctrl+K Ctrl+E", CodeCleanup), ("Ctrl+Alt+H", TypeHierarchy), ("Ctrl+K Ctrl+T", CallHierarchy),
                ("Ctrl+Alt+K", ShowTodo),
                ("Ctrl+K Ctrl+K", ToggleBookmark), ("Ctrl+K Ctrl+N", NextBookmark), ("Ctrl+K Ctrl+P", PreviousBookmark), ("Ctrl+K Ctrl+W", ShowBookmarks),
                ("Ctrl+Alt+Up", AddCaretAbove), ("Ctrl+Alt+Down", AddCaretBelow), ("Shift+Alt+.", AddNextOccurrence), ("Shift+Alt+/", SkipOccurrence), ("Shift+Alt+,", RemoveLastCaret),
                ("Shift+Alt+;", SelectAllOccurrences), ("Shift+Alt+Up", ColumnSelectUp), ("Shift+Alt+Down", ColumnSelectDown), ("Ctrl+Shift+Alt+Up", ColumnSelectUp), ("Ctrl+Shift+Alt+Down", ColumnSelectDown),
                ("Ctrl+Shift+Alt+Left", ColumnSelectLeft), ("Ctrl+Shift+Alt+Right", ColumnSelectRight), ("Shift+Alt+Insert", ColumnSelectionMode),
                ("Ctrl+M Ctrl+M", ToggleFold), ("Ctrl+M Ctrl+O", FoldAll), ("Ctrl+M Ctrl+L", UnfoldAll), ("Ctrl+Shift+[", FoldAtCaret), ("Ctrl+Shift+]", UnfoldAtCaret), ("Alt+Z", ToggleWordWrap),
            ],
            Preset::Rider => &[
                ("Ctrl+S", SaveAll), ("Ctrl+Alt+Shift+S", Save), ("Shift Shift", SearchEverywhere), ("Ctrl+N", SearchEverywhere),
                ("Ctrl+Shift+N", SearchEverywhere), ("Ctrl+T", SearchEverywhere), ("Ctrl+E", RecentFiles), ("Ctrl+Shift+F", FindInFiles), ("Ctrl+Shift+R", ReplaceInFiles), ("Ctrl+G", GoToLine),
                ("Ctrl+F9", Build), ("Ctrl+Shift+B", Build), ("Shift+F10", Run), ("Ctrl+F5", Run), ("Shift+F9", Debug), ("F9", Debug),
                ("F8", StepOver), ("F10", StepOver), ("F7", StepInto), ("Shift+F8", StepOut),
                ("Ctrl+F8", ToggleBreakpoint), ("Alt+F9", RunToCursor), ("Alt+F8", Evaluate), ("Ctrl+F2", Stop), ("Shift+F5", Stop),
                ("Ctrl+F4", CloseTab), ("Alt+Right", NextTab), ("Alt+Left", PreviousTab), ("Ctrl+-", NavigateBack), ("Ctrl+Alt+Left", NavigateBack),
                ("Ctrl+Shift+-", NavigateForward), ("Ctrl+Alt+Right", NavigateForward), ("Ctrl+Alt+Insert", NewProject),
                ("Ctrl+Alt+S", Settings), ("Alt+1", ToggleExplorer), ("Alt+4", ToggleToolWindows), ("Alt+6", ShowTodo), ("Ctrl+Alt+I", ToggleChat), ("Alt+F12", ToggleTerminal), ("Ctrl+K", GitCommit), ("Alt+0", GitCommit),
                ("Ctrl+Z", Undo), ("Ctrl+Shift+Z", Redo), ("Ctrl+A", SelectAll), ("Ctrl+W", ExtendSelection), ("Ctrl+Shift+W", ShrinkSelection), ("Ctrl+D", DuplicateLine), ("Ctrl+Y", DeleteLine),
                ("Ctrl+/", ToggleComment), ("Alt+Shift+Up", MoveLineUp), ("Alt+Shift+Down", MoveLineDown), ("Ctrl+F", Find),
                ("Ctrl+R", Replace), ("F3", FindNext), ("Shift+F3", FindPrevious), ("Ctrl+Space", Complete), ("Ctrl+P", ParameterInfo), ("Ctrl+Q", QuickDocumentation), ("Ctrl+Alt+L", Format),
                ("Ctrl+B", GoToDefinition), ("F12", GoToDefinition), ("Alt+F7", FindUsages), ("Shift+F12", FindUsages), ("Shift+F6", Rename),
                ("F2", Rename), ("Alt+Enter", ShowActions),
                ("Ctrl+Alt+Shift+T", RefactorThis), ("Alt+Insert", Generate), ("Ctrl+Alt+F", CodeCleanup), ("Ctrl+H", TypeHierarchy), ("Ctrl+Alt+H", CallHierarchy),
                ("F11", ToggleBookmark), ("Shift+F11", ShowBookmarks), ("Alt+F11", NextBookmark), ("Alt+Shift+F11", PreviousBookmark),
                ("Ctrl+Alt+Up", AddCaretAbove), ("Ctrl+Alt+Down", AddCaretBelow), ("Alt+J", AddNextOccurrence), ("Alt+Shift+K", SkipOccurrence), ("Alt+Shift+J", RemoveLastCaret),
                ("Ctrl+Alt+Shift+J", SelectAllOccurrences), ("Ctrl+Shift+Alt+Up", ColumnSelectUp), ("Ctrl+Shift+Alt+Down", ColumnSelectDown), ("Ctrl+Shift+Alt+Left", ColumnSelectLeft),
                ("Ctrl+Shift+Alt+Right", ColumnSelectRight), ("Alt+Shift+Insert", ColumnSelectionMode),
                ("Ctrl+Alt+-", FoldAtCaret), ("Ctrl+Shift+[", FoldAtCaret), ("Ctrl+=", UnfoldAtCaret), ("Ctrl+Shift+]", UnfoldAtCaret), ("Ctrl+.", ToggleFold),
                ("Ctrl+Shift+Alt+-", FoldAll), ("Ctrl+Shift+=", UnfoldAll), ("Alt+Z", ToggleWordWrap),
            ],
        }
    }
}

/// Shift held without Ctrl, Alt or the command key.
fn shift_alone(m: Modifiers) -> bool {
    m.shift && !m.ctrl && !m.alt && !m.command && !m.mac_cmd
}

/// Shift, Ctrl, Alt and the Windows key. egui reports them as key presses of their own, which
/// would otherwise count as "another key" (breaking double Shift and `Ctrl+K Ctrl+I` chords)
/// or as typing (closing the documentation card when Ctrl is pressed for Ctrl+click).
pub fn is_modifier_key(key: Key) -> bool {
    matches!(key, Key::ShiftLeft | Key::ShiftRight | Key::ControlLeft | Key::ControlRight | Key::AltLeft | Key::AltRight | Key::SuperLeft | Key::SuperRight)
}

/// Removes the key events of modifier keys from this frame's input (see `is_modifier_key`).
pub fn strip_modifier_keys(ctx: &egui::Context) {
    ctx.input_mut(|i| i.events.retain(|e| !matches!(e, Event::Key { key, .. } if is_modifier_key(*key))));
}

/// One key press with its modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stroke {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: Key,
}

impl Stroke {
    fn from_event(key: Key, modifiers: Modifiers) -> Self {
        // Shift turns some keys into another character (`[` into `{`): the key pressed counts.
        let key = match key {
            Key::OpenCurlyBracket if modifiers.shift => Key::OpenBracket,
            Key::CloseCurlyBracket if modifiers.shift => Key::CloseBracket,
            Key::Colon if modifiers.shift => Key::Semicolon,
            Key::Plus if modifiers.shift => Key::Equals,
            Key::Questionmark if modifiers.shift => Key::Slash,
            key => key,
        };
        Self { ctrl: modifiers.command || modifiers.ctrl, shift: modifiers.shift, alt: modifiers.alt, key }
    }

    fn parse(text: &str) -> Option<Self> {
        let mut stroke = Stroke { ctrl: false, shift: false, alt: false, key: Key::Escape };
        let mut key = None;
        for part in text.split('+') {
            match part {
                "Ctrl" => stroke.ctrl = true,
                "Shift" => stroke.shift = true,
                "Alt" => stroke.alt = true,
                "/" => key = Some(Key::Slash),
                "," => key = Some(Key::Comma),
                "Up" => key = Some(Key::ArrowUp),
                "Down" => key = Some(Key::ArrowDown),
                "Left" => key = Some(Key::ArrowLeft),
                "Right" => key = Some(Key::ArrowRight),
                digit if digit.len() == 1 && digit.as_bytes()[0].is_ascii_digit() => key = Key::from_name(&format!("{digit}")).or(Key::from_name(&format!("Num{digit}"))),
                name => key = Key::from_name(name),
            }
        }
        stroke.key = key?;
        Some(stroke)
    }

    fn label(&self) -> String {
        let key = match self.key {
            Key::Slash => "/".to_string(),
            Key::Comma => ",".to_string(),
            Key::Backtick => "`".to_string(),
            Key::Minus => "-".to_string(),
            Key::Equals => "=".to_string(),
            Key::Period => ".".to_string(),
            Key::Semicolon => ";".to_string(),
            Key::OpenBracket => "[".to_string(),
            Key::CloseBracket => "]".to_string(),
            Key::ArrowUp => "Up".to_string(),
            Key::ArrowDown => "Down".to_string(),
            Key::ArrowLeft => "Left".to_string(),
            Key::ArrowRight => "Right".to_string(),
            other => other.name().trim_start_matches("Num").to_string(),
        };
        let mut parts = Vec::new();
        if self.ctrl {
            parts.push("Ctrl".to_string());
        }
        if self.shift {
            parts.push("Shift".to_string());
        }
        if self.alt {
            parts.push("Alt".to_string());
        }
        parts.push(key);
        parts.join("+")
    }
}

#[derive(Debug, Clone, Copy)]
struct Binding {
    first: Stroke,
    second: Option<Stroke>,
    command: Command,
}

pub struct Keymap {
    pub preset: Preset,
    bindings: Vec<Binding>,
    double_shift: Option<Command>,
    /// First stroke of a chord waiting for its second stroke, with the time it was pressed.
    pending: Option<(Stroke, f64)>,
    shift_was_down: bool,
    shift_clean: bool,
    last_shift_tap: f64,
}

impl Keymap {
    pub fn new(preset: Preset) -> Self {
        let mut bindings = Vec::new();
        let mut double_shift = None;
        for (text, command) in preset.table() {
            if *text == "Shift Shift" {
                double_shift = Some(*command);
                continue;
            }
            let mut strokes = text.split(' ').map(Stroke::parse);
            if let Some(Some(first)) = strokes.next() {
                let second = strokes.next().flatten();
                bindings.push(Binding { first, second, command: *command });
            }
        }
        Self { preset, bindings, double_shift, pending: None, shift_was_down: false, shift_clean: false, last_shift_tap: -10.0 }
    }

    /// The primary shortcut of a command, for menus and tooltips ("Ctrl+K Ctrl+D").
    pub fn label(&self, command: Command) -> String {
        self.labels(command).into_iter().next().unwrap_or_default()
    }

    /// Every shortcut bound to a command.
    pub fn labels(&self, command: Command) -> Vec<String> {
        let mut labels: Vec<String> = Vec::new();
        if self.double_shift == Some(command) {
            labels.push("Shift Shift".to_string());
        }
        for binding in self.bindings.iter().filter(|b| b.command == command) {
            labels.push(match binding.second {
                Some(second) => format!("{} {}", binding.first.label(), second.label()),
                None => binding.first.label(),
            });
        }
        labels
    }

    /// The command a single key press is bound to (no chords), without side effects: used by
    /// the terminal to let a few shortcuts through.
    pub fn command_for(&self, key: Key, modifiers: Modifiers) -> Option<Command> {
        let stroke = Stroke::from_event(key, modifiers);
        self.bindings.iter().find(|b| b.first == stroke && b.second.is_none()).map(|b| b.command)
    }

    /// The first one-stroke shortcut of a command, as egui describes it (for widgets that
    /// handle a command's key themselves while a text field has the focus).
    pub fn shortcut(&self, command: Command) -> Option<egui::KeyboardShortcut> {
        let binding = self.bindings.iter().find(|b| b.command == command && b.second.is_none())?;
        let stroke = binding.first;
        let modifiers = Modifiers { alt: stroke.alt, shift: stroke.shift, command: stroke.ctrl, ctrl: false, mac_cmd: false };
        Some(egui::KeyboardShortcut::new(modifiers, stroke.key))
    }

    /// "Ctrl+K…" while a chord is half typed.
    pub fn pending_label(&self) -> Option<String> {
        self.pending.map(|(stroke, _)| format!("{}…", stroke.label()))
    }

    /// Resolves key presses into commands. Returns the commands and whether each key event
    /// was consumed (same order as `strokes`).
    pub fn resolve(&mut self, strokes: &[Stroke], now: f64, editor_focused: bool) -> (Vec<Command>, Vec<bool>) {
        let mut commands = Vec::new();
        let mut consumed = vec![false; strokes.len()];
        if self.pending.map(|(_, since)| now - since > 3.0).unwrap_or(false) {
            self.pending = None;
        }
        let allowed = |binding: &&Binding| editor_focused || !binding.command.is_editor();

        for (index, stroke) in strokes.iter().enumerate() {
            if let Some((first, _)) = self.pending.take() {
                consumed[index] = true; // the second stroke of a chord never types text
                // `Ctrl+K S` also accepts `Ctrl+K Ctrl+S`: holding Ctrl through a chord is natural.
                let found = self.bindings.iter().filter(allowed).find(|b| {
                    b.first == first && b.second.map(|s| s == *stroke || (s.key == stroke.key && s.shift == stroke.shift && s.alt == stroke.alt)).unwrap_or(false)
                });
                if let Some(binding) = found {
                    commands.push(binding.command);
                }
                continue;
            }
            if self.bindings.iter().filter(allowed).any(|b| b.first == *stroke && b.second.is_some()) {
                self.pending = Some((*stroke, now));
                consumed[index] = true;
                continue;
            }
            if let Some(binding) = self.bindings.iter().filter(allowed).find(|b| b.first == *stroke && b.second.is_none()) {
                commands.push(binding.command);
                consumed[index] = true;
            }
        }
        (commands, consumed)
    }

    /// Reads this frame's key events, removes the ones that are shortcuts and returns the
    /// commands they trigger.
    pub fn process(&mut self, ctx: &egui::Context, editor_focused: bool) -> Vec<Command> {
        let now = ctx.input(|i| i.time);
        let had_pending = self.pending.is_some();
        let (mut commands, strokes, consumed) = ctx.input_mut(|input| {
            let pressed: Vec<(usize, Stroke)> = input
                .events
                .iter()
                .enumerate()
                .filter_map(|(index, event)| match event {
                    Event::Key { key, pressed: true, modifiers, .. } => Some((index, Stroke::from_event(*key, *modifiers))),
                    _ => None,
                })
                .collect();
            let strokes: Vec<Stroke> = pressed.iter().map(|p| p.1).collect();
            let (commands, consumed) = self.resolve(&strokes, now, editor_focused);
            let remove: Vec<usize> = pressed.iter().zip(&consumed).filter(|(_, c)| **c).map(|(p, _)| p.0).collect();
            let chord_completed = had_pending && consumed.first().copied().unwrap_or(false);
            // An Alt+letter shortcut also comes as typed text on some systems: it is not typed.
            let alt_shortcut = strokes.iter().zip(&consumed).any(|(s, c)| *c && s.alt && !s.ctrl);
            let mut index = 0;
            input.events.retain(|event| {
                let keep = !remove.contains(&index) && !((chord_completed || alt_shortcut) && matches!(event, Event::Text(_)));
                index += 1;
                keep
            });
            (commands, strokes, consumed)
        });
        let _ = consumed;

        // Double Shift (Rider's "search everywhere"). The modifier changes of the frame are read
        // in order: a quick tap can press and release Shift within one frame.
        if let Some(command) = self.double_shift {
            let (states, other_activity) = ctx.input(|i| {
                let mut states: Vec<bool> = i.events.iter().filter_map(|e| match e { Event::ModifiersChanged(m) => Some(shift_alone(*m)), _ => None }).collect();
                if states.is_empty() {
                    states.push(shift_alone(i.modifiers));
                }
                (states, i.pointer.any_down() || i.events.iter().any(|e| matches!(e, Event::Text(_))))
            });
            if !strokes.is_empty() || other_activity {
                self.shift_clean = false;
                self.last_shift_tap = -10.0;
            }
            if self.double_shift_step(&states, now, !strokes.is_empty() || other_activity) {
                commands.push(command);
            }
        }
        commands
    }

    /// Follows the Shift key through `states` (pressed alone or not, in order); true on the
    /// release of a second clean tap within 0.45 s of the first.
    fn double_shift_step(&mut self, states: &[bool], now: f64, other_activity: bool) -> bool {
        let mut fired = false;
        for &shift in states {
            if shift && !self.shift_was_down {
                self.shift_clean = !other_activity;
            }
            if !shift && self.shift_was_down && self.shift_clean {
                if now - self.last_shift_tap < 0.45 {
                    fired = true;
                    self.last_shift_tap = -10.0;
                } else {
                    self.last_shift_tap = now;
                }
            }
            self.shift_was_down = shift;
        }
        fired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_shift_fires_on_two_quick_clean_taps() {
        let mut keymap = Keymap::new(Preset::Rider);
        // Two taps in separate frames.
        assert!(!keymap.double_shift_step(&[true], 1.00, false));
        assert!(!keymap.double_shift_step(&[false], 1.05, false));
        assert!(!keymap.double_shift_step(&[true], 1.20, false));
        assert!(keymap.double_shift_step(&[false], 1.25, false));
        // Two taps within one frame.
        assert!(keymap.double_shift_step(&[true, false, true, false], 5.0, false));
        // Too slow, or Shift used to type: nothing.
        assert!(!keymap.double_shift_step(&[true, false], 9.0, false));
        assert!(!keymap.double_shift_step(&[true, false], 9.6, false));
        assert!(!keymap.double_shift_step(&[true], 20.0, true));
        assert!(!keymap.double_shift_step(&[false], 20.05, false));
        assert!(!keymap.double_shift_step(&[true, false], 20.1, false));
        assert!(is_modifier_key(Key::ShiftLeft) && is_modifier_key(Key::ControlRight) && !is_modifier_key(Key::Q));
    }

    fn stroke(text: &str) -> Stroke {
        Stroke::parse(text).unwrap_or_else(|| panic!("cannot parse {text}"))
    }

    #[test]
    fn every_preset_binds_every_essential_command_without_conflicts() {
        for preset in Preset::ALL {
            let keymap = Keymap::new(preset);
            assert_eq!(keymap.bindings.len() + usize::from(keymap.double_shift.is_some()), preset.table().len(), "{preset:?}: a shortcut failed to parse");
            for command in Command::ALL {
                let optional = matches!(command, Command::OpenFolder | Command::NewProject | Command::PreviousTab);
                assert!(optional || !keymap.label(command).is_empty(), "{preset:?}: {command:?} has no shortcut");
            }
            // The same shortcut must not trigger two different commands.
            for (i, a) in keymap.bindings.iter().enumerate() {
                for b in &keymap.bindings[i + 1..] {
                    assert!(!(a.first == b.first && a.second == b.second && a.command != b.command), "{preset:?}: {} is bound twice ({:?}, {:?})", a.first.label(), a.command, b.command);
                    // A single stroke cannot also be the prefix of a chord.
                    assert!(!(a.first == b.first && a.second.is_some() != b.second.is_some()), "{preset:?}: {} is both a shortcut and a chord prefix", a.first.label());
                }
            }
        }
    }

    #[test]
    fn presets_follow_their_editors() {
        let code = Keymap::new(Preset::VsCode);
        assert_eq!(code.label(Command::SearchEverywhere), "Ctrl+P");
        assert_eq!(code.label(Command::Format), "Shift+Alt+F");
        assert_eq!(code.label(Command::SaveAll), "Ctrl+K S");
        assert_eq!(code.label(Command::ToggleComment), "Ctrl+/");

        let vs = Keymap::new(Preset::VisualStudio);
        assert_eq!(vs.label(Command::Format), "Ctrl+K Ctrl+D");
        assert_eq!(vs.label(Command::Rename), "Ctrl+R Ctrl+R");
        assert_eq!(vs.label(Command::DuplicateLine), "Ctrl+D");
        assert!(vs.labels(Command::Build).contains(&"F6".to_string()));

        let rider = Keymap::new(Preset::Rider);
        assert_eq!(rider.label(Command::SearchEverywhere), "Shift Shift");
        assert_eq!(rider.label(Command::Format), "Ctrl+Alt+L");
        assert_eq!(rider.label(Command::Rename), "Shift+F6");
        assert_eq!(rider.label(Command::DeleteLine), "Ctrl+Y");
        assert_eq!(rider.label(Command::Run), "Shift+F10");
        assert_eq!((rider.label(Command::Debug), rider.label(Command::StepOver), rider.label(Command::ToggleBreakpoint)), ("Shift+F9".to_string(), "F8".to_string(), "Ctrl+F8".to_string()));
        assert_eq!((code.label(Command::Debug), code.label(Command::StepInto), vs.label(Command::ToggleBreakpoint)), ("F5".to_string(), "F11".to_string(), "F9".to_string()));
        assert_eq!(rider.label(Command::MoveLineUp), "Shift+Alt+Up");
        assert_eq!((code.label(Command::Replace), vs.label(Command::Replace), rider.label(Command::Replace)), ("Ctrl+H".to_string(), "Ctrl+H".to_string(), "Ctrl+R".to_string()));
        assert_eq!(rider.shortcut(Command::Replace), Some(egui::KeyboardShortcut::new(Modifiers::COMMAND, Key::R)));
        assert_eq!((rider.label(Command::NavigateBack), vs.label(Command::NavigateForward), code.label(Command::NavigateBack)), ("Ctrl+-".to_string(), "Ctrl+Shift+-".to_string(), "Alt+Left".to_string()));
        assert_eq!((rider.label(Command::ToggleBookmark), rider.label(Command::ShowBookmarks), vs.label(Command::ToggleBookmark)), ("F11".to_string(), "Shift+F11".to_string(), "Ctrl+K Ctrl+K".to_string()));
        // Debugger: evaluate (Rider Alt+F8, Visual Studio's QuickWatch Shift+F9), run to cursor.
        assert_eq!((rider.label(Command::Evaluate), vs.label(Command::Evaluate)), ("Alt+F8".to_string(), "Shift+F9".to_string()));
        assert_eq!((rider.label(Command::RunToCursor), vs.label(Command::RunToCursor), code.label(Command::RunToCursor)), ("Alt+F9".to_string(), "Ctrl+F10".to_string(), "Ctrl+F10".to_string()));
        assert!(!Command::Evaluate.is_editor() && Command::RunToCursor.is_editor());
        // The AI chat opens with VS Code's shortcut in every preset, even from the editor.
        for mut keymap in [Keymap::new(Preset::VsCode), Keymap::new(Preset::VisualStudio), Keymap::new(Preset::Rider)] {
            assert_eq!(keymap.label(Command::ToggleChat), "Ctrl+Alt+I");
            assert_eq!(keymap.resolve(&[stroke("Ctrl+Alt+I")], 0.0, true).0, [Command::ToggleChat]);
        }
        // The terminal: Ctrl+` (VS Code, Visual Studio), Alt+F12 (Rider).
        assert_eq!((code.label(Command::ToggleTerminal), vs.label(Command::ToggleTerminal), rider.label(Command::ToggleTerminal)), ("Ctrl+`".to_string(), "Ctrl+`".to_string(), "Alt+F12".to_string()));
        assert_eq!(code.command_for(Key::Backtick, Modifiers::CTRL), Some(Command::ToggleTerminal));
        assert_eq!(rider.command_for(Key::F12, Modifiers::ALT), Some(Command::ToggleTerminal));
        assert_eq!(code.command_for(Key::K, Modifiers::CTRL), None);
        assert_eq!(Preset::from_id("rider"), Preset::Rider);
        assert_eq!(Preset::from_id("unknown"), Preset::VsCode);
    }

    #[test]
    fn caret_folding_and_wrap_shortcuts_follow_their_editors() {
        let (code, vs, rider) = (Keymap::new(Preset::VsCode), Keymap::new(Preset::VisualStudio), Keymap::new(Preset::Rider));
        assert_eq!((code.label(Command::AddNextOccurrence), vs.label(Command::AddNextOccurrence), rider.label(Command::AddNextOccurrence)), ("Ctrl+D".into(), "Shift+Alt+.".into(), "Alt+J".into()));
        assert_eq!((code.label(Command::SelectAllOccurrences), vs.label(Command::SelectAllOccurrences), rider.label(Command::SelectAllOccurrences)), ("Ctrl+Shift+L".into(), "Shift+Alt+;".into(), "Ctrl+Shift+Alt+J".into()));
        assert_eq!((code.label(Command::FoldAll), vs.label(Command::FoldAll), vs.label(Command::ToggleFold)), ("Ctrl+K Ctrl+0".into(), "Ctrl+M Ctrl+O".into(), "Ctrl+M Ctrl+M".into()));
        assert_eq!((vs.label(Command::DuplicateLine), rider.label(Command::DuplicateLine), vs.label(Command::DeleteLine)), ("Ctrl+D".into(), "Ctrl+D".into(), "Ctrl+Shift+L".into()));
        // Shift turns `[` into `{` and `=` into `+`: the key pressed still matches.
        let mut code = code;
        let shifted = Stroke::from_event(Key::OpenCurlyBracket, Modifiers { ctrl: true, shift: true, command: true, ..Default::default() });
        assert_eq!(code.resolve(&[shifted], 0.0, true).0, [Command::FoldAtCaret]);
        let mut rider = rider;
        let plus = Stroke::from_event(Key::Plus, Modifiers { ctrl: true, shift: true, command: true, ..Default::default() });
        assert_eq!(rider.resolve(&[plus], 0.0, true).0, [Command::UnfoldAll]);
        assert_eq!(rider.resolve(&[stroke("Alt+J")], 0.0, true).0, [Command::AddNextOccurrence]);
    }

    #[test]
    fn chords_need_both_strokes_and_swallow_the_second() {
        let mut vs = Keymap::new(Preset::VisualStudio);
        let (commands, consumed) = vs.resolve(&[stroke("Ctrl+K")], 0.0, true);
        assert!(commands.is_empty() && consumed == [true]);
        assert_eq!(vs.pending_label().as_deref(), Some("Ctrl+K…"));
        let (commands, consumed) = vs.resolve(&[stroke("Ctrl+D")], 0.5, true);
        assert_eq!((commands, consumed), (vec![Command::Format], vec![true]));
        assert!(vs.pending_label().is_none());

        // Outside a chord, Ctrl+D is "duplicate line" in this preset.
        assert_eq!(vs.resolve(&[stroke("Ctrl+D")], 1.0, true).0, [Command::DuplicateLine]);

        // An unknown second stroke cancels the chord and is not typed.
        vs.resolve(&[stroke("Ctrl+K")], 2.0, true);
        assert_eq!(vs.resolve(&[stroke("X")], 2.2, true), (vec![], vec![true]));
        assert!(vs.pending_label().is_none());

        // A chord that is left hanging expires.
        vs.resolve(&[stroke("Ctrl+K")], 10.0, true);
        assert_eq!(vs.resolve(&[stroke("Ctrl+D")], 20.0, true).0, [Command::DuplicateLine]);

        // VS Code: Ctrl+K then S (with or without Ctrl still held) saves all.
        let mut code = Keymap::new(Preset::VsCode);
        code.resolve(&[stroke("Ctrl+K")], 0.0, false);
        assert_eq!(code.resolve(&[stroke("Ctrl+S")], 0.1, false).0, [Command::SaveAll]);
    }

    #[test]
    fn editor_commands_only_fire_when_the_editor_has_focus() {
        let mut code = Keymap::new(Preset::VsCode);
        // Ctrl+Z in a text field must reach the text field.
        assert_eq!(code.resolve(&[stroke("Ctrl+Z")], 0.0, false), (vec![], vec![false]));
        assert_eq!(code.resolve(&[stroke("Ctrl+Z")], 0.0, true), (vec![Command::Undo], vec![true]));
        // Application commands work everywhere.
        assert_eq!(code.resolve(&[stroke("Ctrl+Shift+B")], 0.0, false).0, [Command::Build]);
        // Plain typing is never consumed.
        assert_eq!(code.resolve(&[stroke("A"), stroke("Shift+B")], 0.0, true), (vec![], vec![false, false]));
    }
}
