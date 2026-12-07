//! Built-in reference of the C and C++ standard libraries, so that "smart documentation" works
//! without a language server: `std::tolower`, `std::vector`, `std::chrono::steady_clock`,
//! `printf`… with their header, signatures, a short description and their cppreference page.
//! Shown on hover in C and C++ files (alone, or added to clangd's answer when it has no text)
//! and offered by completion after `std::` (and the other standard namespaces), after a `.` on
//! a variable of a standard type, and among the words of C/C++ files when no server answers.
//!
//! The data is in `assets/cppdocs/*.txt`, parsed once (format described in `parse`).

use super::docs::{self, Block, CardKind, Code, DocCard, Style};
use super::lsp::{CompletionItem, ResolvedCompletion};
use super::syntax::{Language, SymbolKind};
use std::collections::HashMap;
use std::sync::LazyLock;

const SOURCES: [&str; 5] = [
    include_str!("../../assets/cppdocs/c.txt"),
    include_str!("../../assets/cppdocs/strings_io.txt"),
    include_str!("../../assets/cppdocs/containers.txt"),
    include_str!("../../assets/cppdocs/algorithms.txt"),
    include_str!("../../assets/cppdocs/utilities.txt"),
];

const BASE_URL: &str = "https://en.cppreference.com/w/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Function,
    Class,
    Object,
    Constant,
    Type,
    Macro,
    Namespace,
    Enum,
    Concept,
    Variable,
}

impl Kind {
    fn parse(token: &str) -> Option<Kind> {
        Some(match token {
            "fn" => Kind::Function,
            "class" => Kind::Class,
            "obj" => Kind::Object,
            "const" => Kind::Constant,
            "type" => Kind::Type,
            "macro" => Kind::Macro,
            "ns" => Kind::Namespace,
            "enum" => Kind::Enum,
            "concept" => Kind::Concept,
            "var" => Kind::Variable,
            _ => return None,
        })
    }

    fn is_type(self) -> bool {
        matches!(self, Kind::Class | Kind::Type | Kind::Enum)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// "std::tolower", "std::vector::push_back", "EOF".
    pub name: String,
    pub kind: Kind,
    /// "<cctype>".
    pub header: String,
    pub signatures: Vec<String>,
    /// Markdown (inline code in backquotes).
    pub description: String,
    pub link: String,
    /// Part of the C library: also known by its plain name (`tolower`, `size_t`).
    pub c: bool,
    /// A member of a class (`std::vector::push_back`).
    pub member: bool,
}

impl Entry {
    pub fn simple_name(&self) -> &str {
        self.name.rsplit("::").next().unwrap_or(&self.name)
    }

    pub fn parent(&self) -> &str {
        self.name.rsplit_once("::").map(|(parent, _)| parent).unwrap_or("")
    }

    /// The kind as the card's subtitle says it (translated where it is drawn).
    pub fn kind_label(&self) -> &'static str {
        match self.kind {
            Kind::Function if self.member => "member function",
            Kind::Function => "function",
            Kind::Class => "class",
            Kind::Object => "object",
            Kind::Constant => "constant",
            Kind::Type => "type",
            Kind::Macro => "macro",
            Kind::Namespace => "namespace",
            Kind::Enum => "enum",
            Kind::Concept => "concept",
            Kind::Variable => "variable template",
        }
    }

    /// LSP CompletionItemKind.
    pub fn lsp_kind(&self) -> u8 {
        match self.kind {
            Kind::Function if self.member => 2,
            Kind::Function => 3,
            Kind::Class | Kind::Type => 7,
            Kind::Object | Kind::Variable => 6,
            Kind::Constant | Kind::Macro => 21,
            Kind::Namespace => 9,
            Kind::Enum => 13,
            Kind::Concept => 8,
        }
    }

    fn symbol_kind(&self) -> SymbolKind {
        match self.kind {
            Kind::Function if self.member => SymbolKind::Method,
            Kind::Function => SymbolKind::Function,
            Kind::Class => SymbolKind::Class,
            Kind::Object | Kind::Variable => SymbolKind::Field,
            Kind::Constant | Kind::Macro => SymbolKind::Constant,
            Kind::Type => SymbolKind::TypeAlias,
            Kind::Namespace => SymbolKind::Module,
            Kind::Enum => SymbolKind::Enum,
            Kind::Concept => SymbolKind::Interface,
        }
    }

    /// The name shown in a file of `language`: C has no `std::`.
    pub fn shown_name(&self, language: Language) -> &str {
        if language == Language::C && self.c { self.simple_name() } else { &self.name }
    }

    /// The header to include in a file of `language` (`<ctype.h>` in C for `<cctype>`).
    pub fn header_for(&self, language: Language) -> String {
        if language == Language::C { c_header(&self.header) } else { self.header.clone() }
    }

    pub fn link_for(&self, language: Language) -> String {
        if language == Language::C && self.c { c_link(&self.link) } else { self.link.clone() }
    }

    /// The signatures shown in a file of `language` (C has no overloads: the first one).
    /// The signatures shown in a file of `language` (C: the first one, without `std::`, as C
    /// has neither overloads nor namespaces).
    pub fn signatures_for(&self, language: Language) -> Vec<String> {
        if language == Language::C { self.signatures.iter().take(1).map(|s| s.replace("std::", "")).collect() } else { self.signatures.clone() }
    }

    /// What the completion list shows at the right of the entry: the return type of a
    /// function, the type of an object, else its header.
    pub fn short_type(&self, language: Language) -> String {
        let typed = matches!(self.kind, Kind::Function | Kind::Object | Kind::Constant | Kind::Variable);
        let found = self.signatures_for(language).first().filter(|_| typed).and_then(|s| result_type(s, self.simple_name()));
        match found {
            Some(text) => text,
            None if self.kind == Kind::Namespace => String::new(),
            None => self.header_for(language),
        }
    }

    /// The documentation card of the entry.
    pub fn card(&self, language: Language) -> DocCard {
        let header = self.header_for(language);
        let parent = if self.member { self.parent() } else { "" };
        let subtitle = [self.kind_label(), parent, header.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        let mut card = DocCard::new(CardKind::Symbol(self.symbol_kind()), self.shown_name(language), subtitle, source_label(language));
        let signatures = self.signatures_for(language);
        if !signatures.is_empty() {
            card.signature = Some(Code::new(&signatures.join("\n"), language));
        }
        card.body = docs::parse_markdown(&self.description, language);
        card.link = Some(self.link_for(language));
        card
    }

    /// A completion item for the entry, inserting `insert` (shown as `label`), and what the
    /// documentation popup of the list shows for it.
    pub fn completion_item(&self, label: &str, insert: &str, language: Language) -> (CompletionItem, ResolvedCompletion) {
        let header = self.header_for(language);
        let item = CompletionItem {
            label: label.to_string(),
            kind: self.lsp_kind(),
            detail: self.short_type(language),
            sort_text: format!("2{}", label.to_lowercase()),
            filter_text: self.simple_name().to_string(),
            insert_text: insert.to_string(),
            range: None,
            preselect: false,
            raw: serde_json::Value::Null,
        };
        let signatures = self.signatures_for(language);
        let mut documentation = plain_text(&self.description);
        if signatures.len() > 1 {
            documentation.push_str("\n\n");
            documentation.push_str(&signatures[1..].join("\n"));
        }
        if !header.is_empty() && self.kind != Kind::Namespace {
            documentation.push_str(&format!("\n\n#include {header}"));
        }
        let signature = signatures.first().map(|s| without_template_clause(s)).unwrap_or_default();
        (item, ResolvedCompletion { signature, documentation, additional_edits: Vec::new(), overloads: 1 })
    }
}

/// The badge of the cards: where the information comes from.
pub fn source_label(language: Language) -> &'static str {
    if language == Language::C { "C standard library" } else { "C++ standard library" }
}

/// `<cctype>` → `<ctype.h>`; other headers as they are.
fn c_header(header: &str) -> String {
    match header.strip_prefix("<c").and_then(|h| h.strip_suffix('>')) {
        Some(name) if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase()) => format!("<{name}.h>"),
        _ => header.to_string(),
    }
}

/// The C page of a C library function on cppreference (the C++ page otherwise).
fn c_link(link: &str) -> String {
    let Some(path) = link.strip_prefix(BASE_URL) else { return link.to_string() };
    let mapped = if path == "cpp/types/climits" {
        Some("c/types/limits".to_string())
    } else {
        [("cpp/string/byte/", "c/string/byte/"), ("cpp/numeric/math/", "c/numeric/math/"), ("cpp/io/c/", "c/io/"), ("cpp/memory/c/", "c/memory/"), ("cpp/utility/program/", "c/program/"), ("cpp/chrono/c/", "c/chrono/"), ("cpp/numeric/random/rand", "c/numeric/random/rand"), ("cpp/numeric/random/srand", "c/numeric/random/srand"), ("cpp/algorithm/qsort", "c/algorithm/qsort"), ("cpp/algorithm/bsearch", "c/algorithm/bsearch"), ("cpp/types/", "c/types/"), ("cpp/error/assert", "c/error/assert")]
            .iter()
            .find_map(|(from, to)| path.strip_prefix(from).map(|rest| format!("{to}{rest}")))
    };
    match mapped {
        Some(path) => format!("{BASE_URL}{path}"),
        None => link.to_string(),
    }
}

/// Markdown inline marks removed, for the plain text of the completion popup.
fn plain_text(markdown: &str) -> String {
    docs::parse_inline(markdown).into_iter().map(|(text, _)| text).collect()
}

/// What a declaration gives: the return type of a function, the type of an object (`int` for
/// `int tolower(int ch);`, `std::ostream` for `std::ostream cout;`). None for macros, aliases
/// and unspecified types.
fn result_type(signature: &str, name: &str) -> Option<String> {
    let text = without_template_clause(signature);
    let mut text = text.as_str();
    while let Some(rest) = text.strip_prefix("[[") {
        text = rest[rest.find("]]")? + 2..].trim_start();
    }
    let position = text.match_indices(name).map(|(p, _)| p).find(|&p| {
        let before = text[..p].chars().next_back();
        let after = text[p + name.len()..].chars().next();
        !before.is_some_and(|c| is_ident(c) || c == '.' || c == ':') && !after.is_some_and(is_ident)
    })?;
    let words: Vec<&str> = text[..position].split_whitespace().filter(|w| !matches!(*w, "constexpr" | "consteval" | "inline" | "static" | "virtual" | "explicit" | "extern" | "friend")).collect();
    let mut result = words.join(" ");
    if result == "auto" {
        // `auto f(…) -> T`: the trailing type, unless it is a `decltype` expression.
        if let Some(arrow) = text[position..].find("->") {
            let trailing = text[position + arrow + 2..].trim().trim_end_matches(';').trim();
            if !trailing.starts_with("decltype") {
                result = trailing.to_string();
            }
        }
    }
    let unusable = result.is_empty() || result.contains("/*") || result.starts_with('#') || matches!(result.as_str(), "typedef" | "using" | "class" | "struct" | "enum" | "namespace" | "concept");
    (!unusable).then_some(result)
}

/// "template<class T> void f(T x)" → "void f(T x)".
fn without_template_clause(signature: &str) -> String {
    let text = signature.trim();
    let Some(rest) = text.strip_prefix("template") else { return text.to_string() };
    let rest = rest.trim_start();
    if !rest.starts_with('<') {
        return text.to_string();
    }
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return rest[i + 1..].trim().to_string();
                }
            }
            _ => {}
        }
    }
    text.to_string()
}

// --------------------------------------------------------------------------- data

#[derive(Debug, Default)]
pub struct Library {
    pub entries: Vec<Entry>,
    by_name: HashMap<String, usize>,
    by_c_name: HashMap<String, usize>,
    children: HashMap<String, Vec<usize>>,
}

static LIBRARY: LazyLock<Library> = LazyLock::new(|| parse(&SOURCES).0);

/// The built-in reference (parsed on first use).
pub fn library() -> &'static Library {
    &LIBRARY
}

/// Parses the reference files. Format, line by line:
/// - `# …` a comment;
/// - `@ <header> base/path [=page] [C]` starts a section: the header of its entries, the
///   cppreference path their page is under (`base/path/<last part of the name>`) or the one
///   page they all share (`=page`), `C` when they belong to the C library;
/// - `name kind [<header>] [~path] [C|-C] [+v|+t]` starts an entry (kinds: fn class obj const
///   type macro ns enum concept var); `~path` is its page when the default does not fit; `+v` /
///   `+t` add the `name_v` / `name_t` helper of a type trait;
/// - `: signature` (one or more), `> description` (joined into one paragraph).
///
/// Returns the library and the problems found (none expected: a test checks it).
pub fn parse(sources: &[&str]) -> (Library, Vec<String>) {
    let mut entries: Vec<(Entry, Option<char>)> = Vec::new();
    let mut problems = Vec::new();
    for (file, source) in sources.iter().enumerate() {
        let (mut header, mut base, mut fixed, mut c) = (String::new(), String::new(), None::<String>, false);
        for (number, raw) in source.lines().enumerate() {
            let line = raw.trim_end();
            let at = || format!("file {} line {}", file + 1, number + 1);
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('@') {
                (header, base, fixed, c) = (String::new(), String::new(), None, false);
                for token in rest.split_whitespace() {
                    if let Some(page) = token.strip_prefix('=') {
                        fixed = Some(page.to_string());
                    } else if token.starts_with('<') {
                        header = token.to_string();
                    } else if token == "C" {
                        c = true;
                    } else if token.contains('/') {
                        base = token.to_string();
                    } else {
                        problems.push(format!("{}: unknown section token {token}", at()));
                    }
                }
                continue;
            }
            if let Some(signature) = line.strip_prefix(": ") {
                match entries.last_mut() {
                    Some((entry, _)) => entry.signatures.push(signature.trim().to_string()),
                    None => problems.push(format!("{}: signature outside an entry", at())),
                }
                continue;
            }
            if let Some(text) = line.strip_prefix("> ") {
                match entries.last_mut() {
                    Some((entry, _)) => {
                        if !entry.description.is_empty() {
                            entry.description.push(' ');
                        }
                        entry.description.push_str(text.trim());
                    }
                    None => problems.push(format!("{}: description outside an entry", at())),
                }
                continue;
            }
            let mut tokens = line.split_whitespace();
            let (Some(name), Some(kind)) = (tokens.next(), tokens.next()) else {
                problems.push(format!("{}: entry without a kind: {line}", at()));
                continue;
            };
            let Some(kind) = Kind::parse(kind) else {
                problems.push(format!("{}: unknown kind in {line}", at()));
                continue;
            };
            let mut entry = Entry { name: name.to_string(), kind, header: header.clone(), signatures: Vec::new(), description: String::new(), link: String::new(), c, member: false };
            let mut link = None;
            let mut helper = None;
            for token in tokens {
                match token {
                    "C" => entry.c = true,
                    "-C" => entry.c = false,
                    "+v" => helper = Some('v'),
                    "+t" => helper = Some('t'),
                    _ if token.starts_with('<') => entry.header = token.to_string(),
                    _ if token.starts_with('~') => link = Some(token[1..].to_string()),
                    _ => problems.push(format!("{}: unknown entry token {token}", at())),
                }
            }
            entry.link = match link.or_else(|| fixed.clone()) {
                Some(path) if path.starts_with("http") => path,
                Some(path) => format!("{BASE_URL}{path}"),
                None if !base.is_empty() => format!("{BASE_URL}{base}/{}", entry.simple_name()),
                None => {
                    problems.push(format!("{}: no page for {name}", at()));
                    String::new()
                }
            };
            entries.push((entry, helper));
        }
    }
    let mut library = Library::default();
    for (entry, helper) in entries {
        if entry.description.is_empty() {
            problems.push(format!("{}: no description", entry.name));
        }
        let helper_entry = helper.and_then(|kind| helper_of(&entry, kind));
        library.entries.push(entry);
        library.entries.extend(helper_entry);
    }
    // Members: entries whose parent is a type.
    let types: std::collections::HashSet<String> = library.entries.iter().filter(|e| e.kind.is_type()).map(|e| e.name.clone()).collect();
    for entry in &mut library.entries {
        entry.member = types.contains(entry.parent());
    }
    for (index, entry) in library.entries.iter().enumerate() {
        // One name for two things (`std::remove` of <algorithm> and of <cstdio>): the C++ one.
        match library.by_name.get(&entry.name) {
            Some(&other) if !(library.entries[other].c && !entry.c) => {}
            _ => {
                library.by_name.insert(entry.name.clone(), index);
            }
        }
        if entry.c || (!entry.name.contains("::") && entry.kind != Kind::Namespace) {
            library.by_c_name.entry(entry.simple_name().to_string()).or_insert(index);
        }
        library.children.entry(entry.parent().to_string()).or_default().push(index);
    }
    (library, problems)
}

/// The `is_same_v` / `decay_t` helper of a type trait, from its signature.
fn helper_of(entry: &Entry, kind: char) -> Option<Entry> {
    let signature = entry.signatures.first()?;
    let rest = signature.trim().strip_prefix("template")?.trim_start();
    let close = matching_angle(rest)?;
    let parameters = &rest[1..close];
    let names: Vec<String> = split_top_level(parameters)
        .iter()
        .map(|p| {
            let declaration = p.split('=').next().unwrap_or(p).trim();
            let pack = declaration.contains("...");
            let name: String = declaration.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty()).unwrap_or("").to_string();
            if pack { format!("{name}...") } else { name }
        })
        .collect();
    let simple = entry.simple_name();
    let arguments = names.join(", ");
    let template = format!("template<{}>", parameters.trim());
    let (name, kind, signature, description) = if kind == 'v' {
        (format!("{}_v", entry.name), Kind::Variable, format!("{template} inline constexpr bool {simple}_v = {simple}<{arguments}>::value;"), format!("Shorthand for `{}<{arguments}>::value`. {}", entry.name, entry.description))
    } else {
        (format!("{}_t", entry.name), Kind::Type, format!("{template} using {simple}_t = typename {simple}<{arguments}>::type;"), format!("Shorthand for `typename {}<{arguments}>::type`. {}", entry.name, entry.description))
    };
    Some(Entry { name, kind, header: entry.header.clone(), signatures: vec![signature], description, link: entry.link.clone(), c: false, member: false })
}

/// Index of the `>` closing the `<` at the start of `text`.
fn matching_angle(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// "class T, class U = std::pair<A, B>" → ["class T", "class U = std::pair<A, B>"].
fn split_top_level(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0;
    let mut current = String::new();
    for c in text.chars() {
        match c {
            '<' | '(' => depth += 1,
            '>' | ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

/// Inline namespaces and namespace aliases of the standard library written in the code.
fn normalize(name: &str) -> String {
    let mut name = name.trim_start_matches("::").replace(' ', "");
    for inline in ["std::__1::", "std::__cxx11::", "std::__ndk1::", "std::_V2::"] {
        if let Some(rest) = name.strip_prefix(inline) {
            name = format!("std::{rest}");
        }
    }
    if let Some(rest) = name.strip_prefix("std::ranges::views::") {
        name = format!("std::views::{rest}");
    }
    name
}

/// Classes whose members are documented under another name.
const MEMBER_ALIASES: [(&str, &str); 7] = [
    ("std::wstring", "std::string"),
    ("std::u8string", "std::string"),
    ("std::u16string", "std::string"),
    ("std::u32string", "std::string"),
    ("std::basic_string", "std::string"),
    ("std::wstring_view", "std::string_view"),
    ("std::basic_string_view", "std::string_view"),
];

impl Library {
    /// The entry of a qualified name (`std::tolower`, `std::is_same_v`, `std::wstring::size`).
    pub fn get(&self, name: &str) -> Option<&Entry> {
        let name = normalize(name);
        if let Some(&index) = self.by_name.get(&name) {
            return Some(&self.entries[index]);
        }
        let (parent, member) = name.rsplit_once("::")?;
        let (_, alias) = MEMBER_ALIASES.iter().find(|(from, _)| *from == parent)?;
        self.by_name.get(&format!("{alias}::{member}")).map(|&index| &self.entries[index])
    }

    /// A name of the C library or a macro, used without `std::` (`tolower`, `EOF`).
    pub fn c_name(&self, name: &str) -> Option<&Entry> {
        self.by_c_name.get(name).map(|&index| &self.entries[index])
    }

    /// The names declared directly in `scope` ("std", "std::chrono", "std::vector").
    pub fn children(&self, scope: &str) -> Vec<&Entry> {
        self.children.get(scope).map(|list| list.iter().map(|&i| &self.entries[i]).collect()).unwrap_or_default()
    }

    /// A namespace or class of the library with that name ("std" included).
    fn is_scope(&self, name: &str) -> bool {
        name == "std" || self.get(name).is_some_and(|e| e.kind == Kind::Namespace || e.kind.is_type())
    }

    /// The qualified name a name written in the code stands for, through the using directives
    /// and declarations and the aliases of the file: `fs::path` → `std::filesystem::path`.
    fn candidates(&self, parts: &[String], scope: &Scope) -> Vec<String> {
        let mut parts: Vec<String> = parts.to_vec();
        if let Some(target) = parts.first().and_then(|first| scope.aliases.get(first)) {
            let target: Vec<String> = target.split("::").map(str::to_string).collect();
            parts.splice(0..1, target);
        }
        let written = parts.join("::");
        if parts.first().map(String::as_str) == Some("std") {
            return vec![written];
        }
        let mut out = Vec::new();
        if let Some(target) = scope.names.get(&parts[0]) {
            out.push(std::iter::once(target.clone()).chain(parts[1..].iter().cloned()).collect::<Vec<_>>().join("::"));
        }
        for namespace in &scope.namespaces {
            out.push(format!("{namespace}::{written}"));
        }
        out
    }

    /// What a name written in a file of `language` refers to in the library. `text` is the
    /// whole file and `until` the byte offset of the name (the declaration of the variable
    /// before a `.` is looked for before it).
    pub fn resolve(&self, written: &Written, scope: &Scope, language: Language, text: &str, until: usize) -> Option<Resolved<'_>> {
        let global = written.parts.first().is_some_and(|p| p.is_empty());
        let parts: Vec<String> = written.parts.iter().filter(|p| !p.is_empty()).cloned().collect();
        let last = parts.last()?;
        if let Access::Member { object, arrow } = &written.access {
            if language == Language::C || parts.len() > 1 {
                return None;
            }
            let class = self.class_of_variable(text, object.as_deref()?, *arrow, until, scope)?;
            let entry = self.get(&format!("{class}::{last}"))?;
            return Some(Resolved { entry, qualified: true });
        }
        if language == Language::C || (global && parts.len() == 1) {
            return (parts.len() == 1).then(|| self.c_name(last)).flatten().map(|entry| Resolved { entry, qualified: global });
        }
        if global {
            return self.get(&parts.join("::")).map(|entry| Resolved { entry, qualified: true });
        }
        for candidate in self.candidates(&parts, scope) {
            if let Some(entry) = self.get(&candidate) {
                return Some(Resolved { entry, qualified: parts.len() > 1 || scope.names.contains_key(&parts[0]) });
            }
        }
        (parts.len() == 1).then(|| self.c_name(last)).flatten().map(|entry| Resolved { entry, qualified: false })
    }

    /// The standard class a variable is declared with (`std::vector` for
    /// `std::vector<int> values;`), when it is one.
    fn class_of_variable(&self, text: &str, variable: &str, arrow: bool, until: usize, scope: &Scope) -> Option<String> {
        let (type_name, pointer) = declared_type(text, variable, until)?;
        if pointer != arrow {
            return None;
        }
        self.class_named(&type_name, scope)
    }

    /// The standard class or type a type name written in the code stands for.
    fn class_named(&self, type_name: &str, scope: &Scope) -> Option<String> {
        let parts: Vec<String> = type_name.split("::").filter(|p| !p.is_empty()).map(str::to_string).collect();
        if parts.is_empty() {
            return None;
        }
        self.candidates(&parts, scope).into_iter().find_map(|candidate| {
            let candidate = normalize(&candidate);
            let alias = MEMBER_ALIASES.iter().find(|(from, _)| *from == candidate).map(|(_, to)| to.to_string());
            let name = alias.unwrap_or(candidate);
            self.get(&name).filter(|e| e.kind.is_type()).map(|e| e.name.clone())
        })
    }

    /// The entries offered after `qualifier::` (`std::`, `std::chrono::`, `fs::`).
    pub fn scope_entries(&self, qualifier: &[String], scope: &Scope) -> Vec<&Entry> {
        let parts: Vec<String> = qualifier.iter().filter(|p| !p.is_empty()).cloned().collect();
        if parts.is_empty() {
            return Vec::new();
        }
        self.candidates(&parts, scope).into_iter().map(|c| normalize(&c)).find(|c| self.is_scope(c)).map(|c| self.children(&c)).unwrap_or_default()
    }

    /// The members offered after `variable.` (or `->` on a pointer) when the variable has a
    /// standard type; None when its type is not known.
    pub fn member_entries(&self, text: &str, variable: &str, arrow: bool, until: usize, scope: &Scope) -> Option<Vec<&Entry>> {
        let class = self.class_of_variable(text, variable, arrow, until, scope)?;
        let members: Vec<&Entry> = self.children(&class).into_iter().filter(|e| e.member).collect();
        (!members.is_empty()).then_some(members)
    }

    /// What the word completion of a C or C++ file offers: the C library, and in C++ the
    /// names of `std` (written `std::name` unless `using namespace std;` is there). Returns
    /// (label, inserted text, entry).
    pub fn word_entries(&self, language: Language, scope: &Scope) -> Vec<(String, String, &Entry)> {
        let mut out: Vec<(String, String, &Entry)> = Vec::new();
        let mut c_names: Vec<(&String, &usize)> = self.by_c_name.iter().collect();
        c_names.sort();
        for (name, &index) in c_names {
            out.push((name.clone(), name.clone(), &self.entries[index]));
        }
        if language == Language::Cpp {
            let using_std = scope.namespaces.iter().any(|n| n == "std");
            for entry in self.children("std") {
                if entry.c && !using_std {
                    continue; // offered by its C name
                }
                let name = entry.simple_name();
                let text = if using_std { name.to_string() } else { format!("std::{name}") };
                out.push((text.clone(), text, entry));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Resolved<'a> {
    pub entry: &'a Entry,
    /// Written with its namespace (or a member of a known variable): it wins over the
    /// declarations of the code with the same simple name.
    pub qualified: bool,
}

// --------------------------------------------------------------------- the code

/// The using directives and declarations and the aliases of a file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Scope {
    /// `using namespace std;` → "std".
    pub namespaces: Vec<String>,
    /// `using std::cout;` → cout → std::cout.
    pub names: HashMap<String, String>,
    /// `namespace fs = std::filesystem;`, `using Grid = std::vector<Row>;`,
    /// `typedef std::map<int, int> Counts;` → fs → std::filesystem, Grid → std::vector…
    pub aliases: HashMap<String, String>,
}

static USING_NAMESPACE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\busing\s+namespace\s+((?:::)?\s*[A-Za-z_]\w*(?:\s*::\s*[A-Za-z_]\w*)*)\s*;").expect("regex"));
static USING_NAME: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\busing\s+((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)+)\s*;").expect("regex"));
static NAMESPACE_ALIAS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\bnamespace\s+([A-Za-z_]\w*)\s*=\s*((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*;").expect("regex"));
static TYPE_ALIAS: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\busing\s+([A-Za-z_]\w*)\s*=\s*(?:typename\s+)?(?:const\s+)?((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)").expect("regex"));
static TYPEDEF: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"\btypedef\s+(?:const\s+)?((?:::)?[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*)\s*(?:<[^;]*>)?\s*([A-Za-z_]\w*)\s*;").expect("regex"));

pub fn scope_of(text: &str) -> Scope {
    let mut scope = Scope::default();
    let clean = |name: &str| name.replace(char::is_whitespace, "").trim_start_matches("::").to_string();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') || !(trimmed.contains("using") || trimmed.contains("namespace") || trimmed.contains("typedef")) {
            continue;
        }
        for captures in USING_NAMESPACE.captures_iter(line) {
            let name = clean(&captures[1]);
            if !scope.namespaces.contains(&name) {
                scope.namespaces.push(name);
            }
        }
        for captures in USING_NAME.captures_iter(line) {
            let target = clean(&captures[1]);
            if let Some((_, name)) = target.rsplit_once("::") {
                scope.names.insert(name.to_string(), target.clone());
            }
        }
        for captures in NAMESPACE_ALIAS.captures_iter(line) {
            scope.aliases.insert(captures[1].to_string(), clean(&captures[2]));
        }
        for captures in TYPE_ALIAS.captures_iter(line) {
            if &captures[1] != "namespace" {
                scope.aliases.insert(captures[1].to_string(), clean(&captures[2]));
            }
        }
        for captures in TYPEDEF.captures_iter(line) {
            scope.aliases.insert(captures[2].to_string(), clean(&captures[1]));
        }
    }
    // `using namespace chrono;` after `using namespace std;`.
    if scope.namespaces.iter().any(|n| n == "std") {
        let relative: Vec<String> = scope.namespaces.iter().filter(|n| *n != "std" && !n.starts_with("std::")).map(|n| format!("std::{n}")).collect();
        for name in relative {
            if !scope.namespaces.contains(&name) {
                scope.namespaces.push(name);
            }
        }
    }
    scope
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// A name on its own (`tolower`, `std::chrono::seconds`).
    Free,
    /// A member: after `object.` or `object->` (no object when it is an expression).
    Member { object: Option<String>, arrow: bool },
}

/// A name as written in the code: its parts (`["std", "chrono", "seconds"]`, a first empty
/// part for a leading `::`), and whether it follows a `.` or `->`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub parts: Vec<String>,
    pub access: Access,
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Where the template arguments ending at `end` (`chars[end - 1] == '>'`) start (`<`).
fn template_start(chars: &[char], end: usize) -> Option<usize> {
    let mut depth = 0;
    let mut i = end;
    while i > 0 {
        i -= 1;
        match chars[i] {
            '>' => depth += 1,
            '<' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            ';' | '{' | '}' => return None,
            _ => {}
        }
    }
    None
}

/// The qualified name ending at `end` (exclusive): identifiers joined by `::`, template
/// arguments skipped (`std::vector<int>::size_type`). Returns its parts and where it starts.
fn qualified_before(chars: &[char], end: usize) -> (Vec<String>, usize) {
    let mut parts = Vec::new();
    let mut end = end;
    loop {
        let mut start = end;
        while start > 0 && is_ident(chars[start - 1]) {
            start -= 1;
        }
        if start == end {
            break;
        }
        parts.push(chars[start..end].iter().collect::<String>());
        end = start;
        if !(end >= 2 && chars[end - 1] == ':' && chars[end - 2] == ':') {
            break;
        }
        let mut before = end - 2;
        if before > 0 && chars[before - 1] == '>' {
            match template_start(chars, before) {
                Some(open) => before = open,
                None => break,
            }
        }
        if before == 0 || !is_ident(chars[before - 1]) {
            parts.push(String::new()); // `::name`: the global namespace
            end -= 2;
            break;
        }
        end = before;
    }
    parts.reverse();
    (parts, end)
}

/// After the qualified name starting at `start`: is it a member (`.` or `->` before it)?
fn access_before(chars: &[char], start: usize) -> Access {
    let mut i = start;
    while i > 0 && chars[i - 1] == ' ' {
        i -= 1;
    }
    let arrow = i >= 2 && chars[i - 1] == '>' && chars[i - 2] == '-';
    if !(arrow || (i >= 1 && chars[i - 1] == '.')) {
        return Access::Free;
    }
    let mut end = if arrow { i - 2 } else { i - 1 };
    while end > 0 && chars[end - 1] == ' ' {
        end -= 1;
    }
    let mut begin = end;
    while begin > 0 && is_ident(chars[begin - 1]) {
        begin -= 1;
    }
    // A plain variable only: not `a.b.c`, `f().x`, `p->q.r` or a number.
    let chained = begin > 0 && matches!(chars[begin - 1], '.' | '>' | ':');
    let object = (begin < end && !chained && !chars[begin].is_ascii_digit()).then(|| chars[begin..end].iter().collect());
    Access::Member { object, arrow }
}

/// The name at char `column` of `line`, with what qualifies it before (not after) it.
pub fn written_at(line: &str, column: usize) -> Option<Written> {
    let chars: Vec<char> = line.chars().collect();
    let column = column.min(chars.len());
    let mut end = column;
    while end < chars.len() && is_ident(chars[end]) {
        end += 1;
    }
    if end == 0 || !is_ident(chars[end - 1]) {
        return None;
    }
    let (parts, start) = qualified_before(&chars, end);
    let last = parts.last()?;
    if last.is_empty() || last.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    Some(Written { access: access_before(&chars, start), parts })
}

/// What completion is asked for, from the text of the line before the caret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Context {
    /// After `qualifier::` (its parts).
    Scope(Vec<String>),
    /// After `object.` or `object->`.
    Member { object: Option<String>, arrow: bool },
    /// A word on its own.
    Word,
}

pub fn completion_context(before: &str) -> Context {
    let chars: Vec<char> = before.chars().collect();
    let mut end = chars.len();
    while end > 0 && is_ident(chars[end - 1]) {
        end -= 1;
    }
    if end >= 2 && chars[end - 1] == ':' && chars[end - 2] == ':' {
        let mut qualifier_end = end - 2;
        if qualifier_end > 0 && chars[qualifier_end - 1] == '>' {
            if let Some(open) = template_start(&chars, qualifier_end) {
                qualifier_end = open;
            }
        }
        let (parts, _) = qualified_before(&chars, qualifier_end);
        return if parts.is_empty() { Context::Word } else { Context::Scope(parts) };
    }
    match access_before(&chars, end) {
        Access::Member { object, arrow } => Context::Member { object, arrow },
        Access::Free => Context::Word,
    }
}

/// Words before a name that make it a use, not the type of a declaration (`return x;`).
const NOT_TYPES: [&str; 16] = ["return", "case", "else", "delete", "throw", "sizeof", "new", "co_return", "co_yield", "co_await", "not", "and", "or", "goto", "typeid", "decltype"];

/// The type `name` is declared with before byte `until` of `text`, as written (template
/// arguments removed: `std::vector`), and whether it is a pointer. `auto x = std::string(…)`
/// gives the type after `=`. The nearest declaration counts; None when it is not found or
/// its type cannot be read.
pub fn declared_type(text: &str, name: &str, until: usize) -> Option<(String, bool)> {
    let mut until = until.min(text.len());
    while !text.is_char_boundary(until) {
        until -= 1;
    }
    let head = &text[..until];
    for (position, _) in head.rmatch_indices(name) {
        let before = &text[..position];
        let after = &text[position + name.len()..];
        if before.chars().next_back().is_some_and(is_ident) || after.chars().next().is_some_and(is_ident) {
            continue;
        }
        let rest = after.trim_start();
        let declares = rest.starts_with([';', '=', '{', '(', ',', ')', '[', ':']) && !rest.starts_with("::") && !rest.starts_with("==");
        if !declares {
            continue;
        }
        // The type before the name: `const std::vector<int>&`, `std::string*`.
        let mut type_end = before.trim_end();
        let mut pointer = false;
        loop {
            if let Some(rest) = type_end.strip_suffix('*') {
                pointer = true;
                type_end = rest.trim_end();
            } else if let Some(rest) = type_end.strip_suffix('&') {
                type_end = rest.trim_end();
            } else if let Some(rest) = type_end.strip_suffix("const").filter(|r| !r.ends_with(is_ident)) {
                type_end = rest.trim_end();
            } else {
                break;
            }
        }
        let chars: Vec<char> = type_end.chars().collect();
        let mut end = chars.len();
        if end > 0 && chars[end - 1] == '>' {
            match template_start(&chars, end) {
                Some(open) => end = open,
                None => continue,
            }
        }
        let (parts, _) = qualified_before(&chars, end);
        let written: Vec<String> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        if written.is_empty() {
            continue; // `(x`, `= x`, `<< x`: a use
        }
        let type_name = written.join("::");
        if NOT_TYPES.contains(&type_name.as_str()) {
            continue;
        }
        if type_name == "auto" {
            // `auto x = std::string("…")`, `auto v = std::vector<int>{…}`.
            let value = rest.strip_prefix('=')?.trim_start();
            let chars: Vec<char> = value.chars().collect();
            let mut end = 0;
            while end < chars.len() && (is_ident(chars[end]) || chars[end] == ':') {
                end += 1;
            }
            let follows = chars.get(end).copied();
            if end == 0 || !matches!(follows, Some('<' | '(' | '{')) {
                return None;
            }
            return Some((chars[..end].iter().collect::<String>().trim_start_matches("::").to_string(), false));
        }
        return Some((type_name, pointer));
    }
    None
}

// -------------------------------------------------------------- clangd's answers

/// clangd's hover ("### function `sort`", "provided by `<algorithm>`", "→ `void`", the
/// parameters, then the declaration in a code block at the end) made a card like the others:
/// the name as title, its kind, the declaration as signature and its scope in the subtitle.
pub fn refine_clangd_card(card: &mut DocCard) {
    while matches!(card.body.last(), Some(Block::Rule)) {
        card.body.pop();
    }
    let mut scope = None;
    if card.signature.is_none() {
        if let Some(Block::Code(code)) = card.body.last().cloned() {
            card.body.pop();
            let mut text = code.text.as_str();
            if let Some(first) = text.lines().next().filter(|l| l.trim_start().starts_with("// In ")) {
                scope = Some(first.trim_start().trim_start_matches("// In ").trim_start_matches("namespace ").to_string());
                text = text[first.len()..].trim_start_matches(['\r', '\n']);
            }
            if !text.trim().is_empty() {
                card.signature = Some(Code::new(text, code.language));
            }
            while matches!(card.body.last(), Some(Block::Rule)) {
                card.body.pop();
            }
        }
    }
    if let Some(Block::Heading(heading)) = card.body.first().cloned() {
        if let Some((kind, rest)) = heading.split_once(' ') {
            let name = rest.trim().trim_matches('`');
            let symbol = match kind {
                "function" => Some(SymbolKind::Function),
                "instance-method" | "static-method" | "method" => Some(SymbolKind::Method),
                "constructor" => Some(SymbolKind::Constructor),
                "class" => Some(SymbolKind::Class),
                "struct" | "union" => Some(SymbolKind::Struct),
                "enum" => Some(SymbolKind::Enum),
                "enumerator" | "enum-constant" => Some(SymbolKind::EnumMember),
                "type-alias" | "typedef" | "type" => Some(SymbolKind::TypeAlias),
                "namespace" => Some(SymbolKind::Module),
                "variable" | "field" | "static-property" | "property" | "parameter" => Some(SymbolKind::Field),
                "macro" => Some(SymbolKind::Constant),
                "concept" => Some(SymbolKind::Interface),
                _ => None,
            };
            if let (Some(symbol), false) = (symbol, name.is_empty()) {
                card.body.remove(0);
                card.title = name.to_string();
                card.kind = CardKind::Symbol(symbol);
                let label = docs::kind_label(symbol);
                card.subtitle = match &scope {
                    Some(scope) if !scope.is_empty() => format!("{label} · {scope}"),
                    _ => label.to_string(),
                };
            }
        }
    }
    while matches!(card.body.first(), Some(Block::Rule)) {
        card.body.remove(0);
    }
    // "→ `int`" (an arrow the interface font lacks) as in doc comments: "**Returns** `int`".
    for block in &mut card.body {
        if let Block::Paragraph(inline) = block {
            if let Some(rest) = inline.first().and_then(|(text, _)| text.trim_start().strip_prefix('→')).map(|rest| rest.trim_start().to_string()) {
                inline[0].0 = rest;
                inline.retain(|(text, _)| !text.is_empty());
                inline.insert(0, ("Returns ".to_string(), Style::Strong));
            }
        }
    }
}

/// Whether the card says something beyond the declaration (clangd's "provided by", return
/// type, parameters and sizes are not documentation).
pub fn has_documentation(card: &DocCard) -> bool {
    const STRUCTURE: [&str; 11] = ["provided by", "→", "Parameters:", "Type:", "Value =", "Value:", "Size:", "Offset:", "Alignment:", "Passed ", "// In "];
    card.body.iter().any(|block| match block {
        Block::Paragraph(inline) if inline.first().is_some_and(|(text, style)| text == "Returns " && *style == Style::Strong) => false,
        Block::Paragraph(inline) => {
            let text: String = inline.iter().map(|(t, _)| t.as_str()).collect();
            let text = text.trim();
            !text.is_empty() && !STRUCTURE.iter().any(|s| text.starts_with(s))
        }
        _ => false,
    })
}

/// The server's card of a standard name with the reference added: the description when the
/// server has none, the qualified name, the page.
pub fn enrich_server_card(card: &mut DocCard, entry: &Entry, language: Language) {
    if !has_documentation(card) {
        let mut body = docs::parse_markdown(&entry.description, language);
        if !card.body.is_empty() {
            body.push(Block::Rule);
        }
        body.append(&mut card.body);
        card.body = body;
    }
    if !card.body.iter().any(|b| matches!(b, Block::Paragraph(inline) if inline.iter().any(|(t, s)| *s == Style::Code && t.starts_with('<') && t.ends_with('>')))) {
        // No "provided by `<header>`": the header in the subtitle.
        let header = entry.header_for(language);
        if !card.subtitle.contains(&header) {
            card.subtitle = if card.subtitle.is_empty() { format!("{} · {header}", entry.kind_label()) } else { format!("{} · {header}", card.subtitle) };
        }
    }
    card.title = entry.shown_name(language).to_string();
    if card.kind == CardKind::Info {
        card.kind = CardKind::Symbol(entry.symbol_kind());
    }
    card.link.get_or_insert_with(|| entry.link_for(language));
    card.source = format!("{} · {}", card.source, super::i18n::tr(source_label(language)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(line: &str, column: usize) -> Written {
        written_at(line, column).unwrap_or_else(|| panic!("nothing at {column} in {line}"))
    }

    fn parts(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_reference_parses_without_problems_and_is_complete() {
        let (library, problems) = parse(&SOURCES);
        assert!(problems.is_empty(), "{problems:#?}");
        assert!(library.entries.len() >= 300, "{} entries", library.entries.len());
        let mut names = std::collections::HashSet::new();
        for entry in &library.entries {
            assert!(entry.link.starts_with(BASE_URL), "{}", entry.name);
            assert!(!entry.header.is_empty() || entry.kind == Kind::Namespace, "header of {}", entry.name);
            assert!(!entry.signatures.is_empty(), "signature of {}", entry.name);
            assert!(entry.description.len() > 20, "description of {}", entry.name);
            // The scope of every qualified name is documented too (namespaces, classes).
            let parent = entry.parent();
            assert!(parent.is_empty() || library.is_scope(parent), "scope of {}", entry.name);
            // Duplicates only for overloads of one name in two headers (std::remove).
            if !names.insert(entry.name.clone()) {
                assert!(library.entries.iter().filter(|e| e.name == entry.name).any(|e| e.c), "duplicate {}", entry.name);
            }
        }
    }

    #[test]
    fn data_lines_become_entries() {
        let source = "# comment\n@ <cctype> cpp/string/byte C\nstd::tolower fn\n: int tolower(int ch);\n> Converts to\n> lowercase.\nstd::is_same class <type_traits> -C ~cpp/types/is_same +v\n: template<class T, class U> struct is_same;\n> Same types.\n";
        let (library, problems) = parse(&[source]);
        assert!(problems.is_empty(), "{problems:?}");
        let tolower = library.get("std::tolower").unwrap();
        assert_eq!((tolower.header.as_str(), tolower.c, tolower.description.as_str()), ("<cctype>", true, "Converts to lowercase."));
        assert_eq!(tolower.link, "https://en.cppreference.com/w/cpp/string/byte/tolower");
        assert_eq!(library.c_name("tolower").unwrap().name, "std::tolower");
        let helper = library.get("std::is_same_v").unwrap();
        assert_eq!(helper.signatures[0], "template<class T, class U> inline constexpr bool is_same_v = is_same<T, U>::value;");
        assert_eq!((helper.kind, helper.c, helper.link.as_str()), (Kind::Variable, false, "https://en.cppreference.com/w/cpp/types/is_same"));
        let (_, problems) = parse(&["@ <x>\nstd::x fn\n: void x();\n> X.\nstd::y oops\n: before\n"]);
        assert_eq!(problems.len(), 2, "{problems:?}"); // no page for std::x, unknown kind (then its signature is std::x's)
    }

    #[test]
    fn lookups_by_qualified_and_c_names() {
        let library = library();
        let tolower = library.get("std::tolower").unwrap();
        assert_eq!((tolower.header.as_str(), tolower.kind, tolower.c), ("<cctype>", Kind::Function, true));
        assert!(tolower.description.contains("unsigned char"));
        assert_eq!(tolower.link, "https://en.cppreference.com/w/cpp/string/byte/tolower");
        assert_eq!(library.c_name("tolower").unwrap().name, "std::tolower");
        assert_eq!(library.c_name("printf").unwrap().header, "<cstdio>");
        assert_eq!(library.c_name("size_t").unwrap().name, "std::size_t");
        assert_eq!(library.c_name("EOF").unwrap().kind, Kind::Macro);
        let clock = library.get("std::chrono::steady_clock").unwrap();
        assert_eq!((clock.header.as_str(), clock.kind), ("<chrono>", Kind::Class));
        assert!(library.get("::std::vector").is_some());
        assert_eq!(library.get("std::ranges::views::filter").unwrap().name, "std::views::filter");
        assert_eq!(library.get("std::is_same_v").unwrap().kind, Kind::Variable);
        assert_eq!(library.get("std::decay_t").unwrap().kind, Kind::Type);
        // Members, and members of std::wstring found under std::string.
        let push_back = library.get("std::vector::push_back").unwrap();
        assert!(push_back.member);
        assert_eq!(push_back.kind_label(), "member function");
        assert_eq!(library.get("std::wstring::substr").unwrap().name, "std::string::substr");
        // `std::remove` is the algorithm; `remove` alone is the C function of <cstdio>.
        assert_eq!(library.get("std::remove").unwrap().header, "<algorithm>");
        assert_eq!(library.c_name("remove").unwrap().header, "<cstdio>");
        assert!(library.get("std::nothing_like_this").is_none());
        assert!(library.c_name("vector").is_none());
    }

    #[test]
    fn cards_for_cpp_and_c() {
        let tolower = library().get("std::tolower").unwrap();
        let card = tolower.card(Language::Cpp);
        assert_eq!((card.title.as_str(), card.subtitle.as_str(), card.source.as_str()), ("std::tolower", "function · <cctype>", "C++ standard library"));
        assert_eq!(card.kind, CardKind::Symbol(SymbolKind::Function));
        assert!(card.signature.as_ref().unwrap().text.contains("int tolower(int ch)"));
        assert_eq!(card.link.as_deref(), Some("https://en.cppreference.com/w/cpp/string/byte/tolower"));
        assert!(!card.body.is_empty());
        let card = tolower.card(Language::C);
        assert_eq!((card.title.as_str(), card.subtitle.as_str()), ("tolower", "function · <ctype.h>"));
        assert_eq!(card.link.as_deref(), Some("https://en.cppreference.com/w/c/string/byte/tolower"));
        let card = library().get("std::vector::push_back").unwrap().card(Language::Cpp);
        assert_eq!(card.subtitle, "member function · std::vector · <vector>");
        assert_eq!(card.kind, CardKind::Symbol(SymbolKind::Method));
        assert_eq!(c_link("https://en.cppreference.com/w/cpp/io/c/fprintf"), "https://en.cppreference.com/w/c/io/fprintf");
        assert_eq!(c_header("<cstdio>"), "<stdio.h>");
        assert_eq!(c_header("<vector>"), "<vector>");
    }

    #[test]
    fn names_are_read_from_the_line_with_their_qualifiers() {
        let line = "    auto t = std::chrono::steady_clock::now();";
        assert_eq!(written(line, 30).parts, parts(&["std", "chrono", "steady_clock"]));
        assert_eq!(written(line, 20).parts, parts(&["std", "chrono"]));
        assert_eq!(written(line, 40).parts, parts(&["std", "chrono", "steady_clock", "now"]));
        let line = "c = std::tolower(static_cast<unsigned char>(c));";
        assert_eq!(written(line, 10), Written { parts: parts(&["std", "tolower"]), access: Access::Free });
        assert_eq!(written(line, 9).parts, parts(&["std", "tolower"])); // start of the word
        assert_eq!(written("x = ::tolower(c);", 7).parts, parts(&["", "tolower"]));
        assert_eq!(written("std::vector<int>::size_type n;", 20).parts, parts(&["std", "vector", "size_type"]));
        assert_eq!(written("std::numeric_limits<std::map<int, int>>::max()", 42).parts, parts(&["std", "numeric_limits", "max"]));
        assert_eq!(written("    values.push_back(4);", 12), Written { parts: parts(&["push_back"]), access: Access::Member { object: Some("values".into()), arrow: false } });
        assert_eq!(written("p->size()", 4).access, Access::Member { object: Some("p".into()), arrow: true });
        assert_eq!(written("a.b.size()", 5).access, Access::Member { object: None, arrow: false });
        assert!(written_at("x = 42;", 5).is_none());
        assert!(written_at("a + b", 2).is_none());
    }

    #[test]
    fn using_directives_and_aliases_are_read() {
        let text = "#include <filesystem>\nusing namespace std;\n// using namespace boost;\nusing std::cout;\nnamespace fs = std::filesystem;\nusing Grid = std::vector<std::vector<int>>;\ntypedef std::map<int, int> Counts;\nusing namespace chrono;\n";
        let scope = scope_of(text);
        assert_eq!(scope.namespaces, vec!["std".to_string(), "chrono".into(), "std::chrono".into()]);
        assert_eq!(scope.names.get("cout").map(String::as_str), Some("std::cout"));
        assert_eq!(scope.aliases.get("fs").map(String::as_str), Some("std::filesystem"));
        assert_eq!(scope.aliases.get("Grid").map(String::as_str), Some("std::vector"));
        assert_eq!(scope.aliases.get("Counts").map(String::as_str), Some("std::map"));
    }

    fn resolve(text: &str, line: &str, column: usize, language: Language) -> Option<(String, bool)> {
        let full = format!("{text}{line}\n");
        let until = text.len() + line.chars().take(column).map(char::len_utf8).sum::<usize>();
        let scope = scope_of(&full);
        library().resolve(&written(line, column), &scope, language, &full, until).map(|r| (r.entry.name.clone(), r.qualified))
    }

    #[test]
    fn written_names_resolve_to_the_library() {
        let cpp = Language::Cpp;
        assert_eq!(resolve("", "c = std::tolower(c);", 10, cpp), Some(("std::tolower".into(), true)));
        assert_eq!(resolve("", "c = tolower(c);", 6, cpp), Some(("std::tolower".into(), false)));
        assert_eq!(resolve("", "c = ::tolower(c);", 8, cpp), Some(("std::tolower".into(), true)));
        assert_eq!(resolve("", "std::chrono::seconds s{1};", 15, cpp), Some(("std::chrono::seconds".into(), true)));
        // `vector` alone is not std::vector without `using namespace std;`.
        assert_eq!(resolve("", "vector<int> v;", 2, cpp), None);
        assert_eq!(resolve("using namespace std;\n", "vector<int> v;", 2, cpp), Some(("std::vector".into(), false)));
        assert_eq!(resolve("using namespace std;\n", "auto s = chrono::seconds(1);", 18, cpp), Some(("std::chrono::seconds".into(), true)));
        assert_eq!(resolve("using std::cout;\n", "cout << 1;", 1, cpp), Some(("std::cout".into(), true)));
        assert_eq!(resolve("namespace fs = std::filesystem;\n", "fs::path p;", 5, cpp), Some(("std::filesystem::path".into(), true)));
        // Members of variables of a standard type.
        assert_eq!(resolve("std::vector<int> values{3, 1};\n", "values.push_back(4);", 9, cpp), Some(("std::vector::push_back".into(), true)));
        assert_eq!(resolve("void f(const std::string& text) {\n", "  auto n = text.size();", 17, cpp), Some(("std::string::size".into(), true)));
        assert_eq!(resolve("using namespace std;\nusing Row = vector<int>;\nRow row;\n", "row.clear();", 5, cpp), Some(("std::vector::clear".into(), true)));
        assert_eq!(resolve("Inventory items;\n", "items.size();", 7, cpp), None);
        assert_eq!(resolve("std::vector<int>* p;\n", "p->size();", 4, cpp), Some(("std::vector::size".into(), true)));
        assert_eq!(resolve("std::vector<int> v;\n", "v->size();", 4, cpp), None);
        // C: plain names only, the header and page of C.
        assert_eq!(resolve("", "int c = tolower('A');", 10, Language::C), Some(("std::tolower".into(), false)));
        assert_eq!(resolve("", "std::tolower(c);", 7, Language::C), None);
    }

    #[test]
    fn declarations_give_the_type_of_variables() {
        let text = "std::map<std::string, int> counts;\nconst std::vector<std::vector<int>>& grid = make();\nauto name = std::string(\"x\");\nfor (auto& c : counts) {}\nreturn counts;\nstd::cout << grid;\nstd::string* ptr = nullptr;\n";
        let end = text.len();
        assert_eq!(declared_type(text, "counts", end), Some(("std::map".into(), false)));
        assert_eq!(declared_type(text, "grid", end), Some(("std::vector".into(), false)));
        assert_eq!(declared_type(text, "name", end), Some(("std::string".into(), false)));
        assert_eq!(declared_type(text, "ptr", end), Some(("std::string".into(), true)));
        assert_eq!(declared_type(text, "c", end), None); // `auto&` in a range for: unknown
        assert_eq!(declared_type(text, "missing", end), None);
        // Only what is declared before counts.
        assert_eq!(declared_type(text, "name", 10), None);
    }

    #[test]
    fn completion_contexts_and_lists() {
        assert_eq!(completion_context("    std::"), Context::Scope(parts(&["std"])));
        assert_eq!(completion_context("    std::to"), Context::Scope(parts(&["std"])));
        assert_eq!(completion_context("auto t = std::chrono::"), Context::Scope(parts(&["std", "chrono"])));
        assert_eq!(completion_context("std::numeric_limits<int>::"), Context::Scope(parts(&["std", "numeric_limits"])));
        assert_eq!(completion_context("  values.pu"), Context::Member { object: Some("values".into()), arrow: false });
        assert_eq!(completion_context("  int x = tol"), Context::Word);
        assert_eq!(completion_context("  ::"), Context::Word);

        let library = library();
        let none = Scope::default();
        let std_names: Vec<&str> = library.scope_entries(&parts(&["std"]), &none).iter().map(|e| e.simple_name()).collect();
        for name in ["tolower", "vector", "cout", "sort", "chrono", "unique_ptr", "string", "to_string"] {
            assert!(std_names.contains(&name), "{name}");
        }
        assert!(!std_names.contains(&"push_back") && !std_names.contains(&"steady_clock"));
        let chrono: Vec<&str> = library.scope_entries(&parts(&["std", "chrono"]), &none).iter().map(|e| e.simple_name()).collect();
        assert!(chrono.contains(&"steady_clock") && chrono.contains(&"duration_cast") && !chrono.contains(&"vector"));
        for namespace in [&["std", "filesystem"][..], &["std", "this_thread"], &["std", "ranges"], &["std", "views"]] {
            assert!(!library.scope_entries(&parts(namespace), &none).is_empty(), "{namespace:?}");
        }
        let using = scope_of("using namespace std;\nnamespace fs = std::filesystem;\n");
        assert!(library.scope_entries(&parts(&["chrono"]), &using).iter().any(|e| e.name == "std::chrono::seconds"));
        assert!(library.scope_entries(&parts(&["fs"]), &using).iter().any(|e| e.name == "std::filesystem::exists"));
        assert!(library.scope_entries(&parts(&["std", "numeric_limits"]), &none).iter().any(|e| e.name == "std::numeric_limits::max"));
        // Members after `.` on a variable of a standard type.
        let text = "std::string text;\nstd::vector<int> values;\n";
        let members: Vec<&str> = library.member_entries(text, "values", false, text.len(), &none).unwrap().iter().map(|e| e.simple_name()).collect();
        assert!(members.contains(&"push_back") && members.contains(&"emplace_back") && members.contains(&"reserve"));
        let members: Vec<&str> = library.member_entries(text, "text", false, text.len(), &none).unwrap().iter().map(|e| e.simple_name()).collect();
        assert!(members.contains(&"c_str") && members.contains(&"substr") && members.contains(&"find"));
        assert!(library.member_entries(text, "unknown", false, text.len(), &none).is_none());
        // Word completion: C functions everywhere, std names in C++.
        let words = library.word_entries(Language::Cpp, &none);
        assert!(words.iter().any(|(label, insert, _)| label == "printf" && insert == "printf"));
        assert!(words.iter().any(|(label, insert, e)| label == "std::vector" && insert == "std::vector" && e.name == "std::vector"));
        assert!(!words.iter().any(|(label, _, _)| label == "std::tolower")); // offered as `tolower`
        let words = library.word_entries(Language::Cpp, &using);
        assert!(words.iter().any(|(label, _, _)| label == "vector"));
        let words = library.word_entries(Language::C, &none);
        assert!(words.iter().any(|(label, _, _)| label == "strlen") && !words.iter().any(|(label, _, _)| label.contains("vector")));
    }

    #[test]
    fn completion_items_carry_the_documentation() {
        let entry = library().get("std::sort").unwrap();
        let (item, resolved) = entry.completion_item("sort", "sort", Language::Cpp);
        assert_eq!((item.kind, item.detail.as_str(), item.filter_text.as_str()), (3, "void", "sort"));
        assert!(resolved.signature.starts_with("void sort("), "{}", resolved.signature);
        assert!(resolved.documentation.contains("#include <algorithm>") && !resolved.documentation.contains('`'));
        assert_eq!(crate::core::completion::signature_type(&resolved.signature, "sort", item.kind), "void");
        assert_eq!(without_template_clause("template<class T, class U = std::less<T>> bool f(T a)"), "bool f(T a)");
        // The type column: return types, object types, else the header.
        let short = |name: &str| library().get(name).unwrap().short_type(Language::Cpp);
        assert_eq!(short("std::tolower"), "int");
        assert_eq!(short("std::exit"), "void");
        assert_eq!(short("std::max"), "const T&");
        assert_eq!(short("std::chrono::duration_cast"), "ToDuration");
        assert_eq!(short("std::begin"), "auto");
        assert_eq!(short("std::cout"), "std::ostream");
        assert_eq!(short("std::numbers::pi"), "double");
        assert_eq!(short("std::vector"), "<vector>");
        assert_eq!(short("std::setw"), "<iomanip>");
        assert_eq!(short("std::chrono"), "");
        assert_eq!(library().get("EOF").unwrap().short_type(Language::C), "<stdio.h>");
        assert_eq!(library().get("std::strlen").unwrap().short_type(Language::C), "size_t");
        assert_eq!(library().get("std::strlen").unwrap().signatures_for(Language::C), vec!["size_t strlen(const char* str);".to_string()]);
    }

    #[test]
    fn clangd_answers_become_cards_with_the_reference() {
        let markdown = "### function `sort`\n\nprovided by `<algorithm>`\n\n---\n→ `void`\n\nParameters:\n\n- `int * __first`\n- `int * __last`\n\n---\n```cpp\n// In namespace std\ntemplate <>\ninline void sort<int *>(int *__first, int *__last)\n```";
        let mut card = docs::card_from_server(markdown, Language::Cpp, "clangd").unwrap();
        refine_clangd_card(&mut card);
        assert_eq!((card.title.as_str(), card.subtitle.as_str(), card.kind), ("sort", "function · std", CardKind::Symbol(SymbolKind::Function)));
        assert_eq!(card.signature.as_ref().unwrap().text, "template <>\ninline void sort<int *>(int *__first, int *__last)");
        assert!(!has_documentation(&card));
        assert!(card.body.iter().any(|b| matches!(b, Block::Paragraph(i) if i == &vec![("Returns ".to_string(), Style::Strong), ("void".to_string(), Style::Code)])));
        let entry = library().get("std::sort").unwrap();
        enrich_server_card(&mut card, entry, Language::Cpp);
        assert_eq!(card.title, "std::sort");
        assert_eq!(card.link.as_deref(), Some("https://en.cppreference.com/w/cpp/algorithm/sort"));
        assert_eq!(card.source, "clangd · C++ standard library");
        assert!(has_documentation(&card));
        // A server answer with its own text keeps it.
        let mut card = docs::card_from_server("### function `tolower`\n\nprovided by `<ctype.h>`\n\n---\n→ `int`\n\nReturn the lowercase version of C.\n\n---\n```cpp\nextern int tolower(int __c)\n```", Language::C, "clangd").unwrap();
        refine_clangd_card(&mut card);
        assert!(has_documentation(&card));
        let before = card.body.len();
        enrich_server_card(&mut card, library().get("std::tolower").unwrap(), Language::C);
        assert_eq!((card.body.len(), card.title.as_str()), (before, "tolower"));
    }
}
