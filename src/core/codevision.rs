//! Code Vision, as in Rider: above each type and member of a file, how many times it is used,
//! its implementations or overrides, its inheritors and, for a C# type, the extension methods
//! written for it. Computed from the source files of the solution without a language server:
//! identifiers matched outside comments and strings, base lists read from the declarations,
//! members found in the syntax trees. Files are re-read and re-parsed only when they change.

use super::syntax::{Language, Symbol, SymbolKind, extract_symbols};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

/// A place in a file: 1-based line, 0-based char column.
#[derive(Debug, Clone, PartialEq)]
pub struct Location {
    pub path: PathBuf,
    pub line: usize,
    pub column: usize,
    pub length: usize,
    /// The line, trimmed.
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensKind {
    Usages,
    Implementations,
    Overrides,
    Inheritors,
    ExtensionMethods,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LensItem {
    pub kind: LensKind,
    pub targets: Arc<Vec<Location>>,
}

impl LensItem {
    pub fn label(&self) -> String {
        let n = self.targets.len();
        let (one, many) = match self.kind {
            LensKind::Usages => ("usage", "usages"),
            LensKind::Implementations => ("implementation", "implementations"),
            LensKind::Overrides => ("override", "overrides"),
            LensKind::Inheritors => ("inheritor", "inheritors"),
            LensKind::ExtensionMethods => ("extension method", "extension methods"),
        };
        match n {
            0 if self.kind == LensKind::Usages => "no usages".into(),
            1 => format!("1 {one}"),
            _ => format!("{n} {many}"),
        }
    }
}

/// The hints shown above a declaration.
#[derive(Debug, Clone, PartialEq)]
pub struct Lens {
    /// 1-based line of the declaration.
    pub line: usize,
    /// Indentation of that line (0-based chars), where the hints start.
    pub column: usize,
    pub name: String,
    pub items: Vec<LensItem>,
}

/// Languages whose files see each other (TypeScript uses JavaScript, C++ uses C).
fn family(language: Language) -> u8 {
    match language {
        Language::CSharp => 1,
        Language::Rust => 2,
        Language::Go => 3,
        Language::JavaScript | Language::TypeScript | Language::Tsx => 4,
        Language::C | Language::Cpp => 5,
        Language::Python => 6,
        _ => 0,
    }
}

pub fn supported(language: Language) -> bool {
    family(language) != 0
}

/// A source file with what Code Vision needs of it.
pub struct SourceFile {
    pub path: PathBuf,
    pub language: Language,
    pub text: String,
    pub symbols: Vec<Symbol>,
    /// Types declared with a base list: (type, its bases, 1-based line, column).
    pub bases: Vec<(String, Vec<String>, usize, usize)>,
    /// C# extension methods: (extended type, method, 1-based line, column).
    pub extensions: Vec<(String, String, usize, usize)>,
}

impl SourceFile {
    pub fn new(path: PathBuf, language: Language, text: String) -> Self {
        let symbols = extract_symbols(language, &text);
        let lines = line_starts(&text);
        let bases = bases_of(language, &text, &lines);
        let extensions = if language == Language::CSharp { extensions_of(&text, &lines) } else { vec![] };
        Self { path, language, text, symbols, bases, extensions }
    }

    fn location(&self, line: usize, column: usize, length: usize) -> Location {
        // The line as it is (its indentation counts in `column`; the list trims it itself).
        let text = self.text.lines().nth(line.saturating_sub(1)).unwrap_or("").trim_end();
        Location { path: self.path.clone(), line, column, length, text: text.chars().take(400).collect() }
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).collect()
}

/// 1-based line and 0-based char column of a byte offset.
fn position(text: &str, lines: &[usize], offset: usize) -> (usize, usize) {
    let line = lines.partition_point(|&start| start <= offset).max(1);
    let start = lines[line - 1];
    (line, text.get(start..offset).map(|s| s.chars().count()).unwrap_or(0))
}

/// The last segment of a type name, without generic arguments: `System.Collections.IList<T>` → `IList`.
fn simple_name(name: &str) -> String {
    let name = name.split(['<', '(', '[']).next().unwrap_or(name).trim();
    let name = name.trim_start_matches('&').trim_start_matches("dyn ").trim();
    name.rsplit(['.', ':']).next().unwrap_or(name).trim().to_string()
}

/// Splits a base list at top-level commas.
fn split_bases(list: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut current = String::new();
    for c in list.chars() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    parts.push(current);
    parts
        .into_iter()
        .map(|p| {
            let p = p.split_whitespace().filter(|w| !matches!(*w, "public" | "private" | "protected" | "virtual" | "extends" | "implements")).collect::<Vec<_>>().join(" ");
            simple_name(&p)
        })
        .filter(|p| !p.is_empty() && p.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_'))
        .collect()
}

static CSHARP_BASES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:class|struct|record|interface)\s+(?:class\s+|struct\s+)?(?:final\s+)?(\w+)\s*(?:<[^>{;]*>)?\s*(?:\([^)]*\))?\s*:\s*([^{;]+)").unwrap());
static SCRIPT_BASES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(?:class|interface)\s+(\w+)\s*(?:<[^{]*?>)?\s+((?:extends|implements)\s[^{]+)\{").unwrap());
static RUST_IMPL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bimpl\s*(?:<[^>{]*>)?\s*([\w:]+)\s*(?:<[^>{]*>)?\s+for\s+([\w:&]+)").unwrap());
static PYTHON_BASES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*class[ \t]+(\w+)[ \t]*\(([^)]*)\)[ \t]*:").unwrap());
static EXTENSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bstatic\s+[^(=;{}]*?\b(\w+)\s*(?:<[^>()]*>)?\s*\(\s*this\s+(?:(?:ref|in|scoped|readonly)\s+)*([\w.]+)").unwrap());

fn bases_of(language: Language, text: &str, lines: &[usize]) -> Vec<(String, Vec<String>, usize, usize)> {
    let mut found = Vec::new();
    match family(language) {
        1 | 5 => {
            for captures in CSHARP_BASES.captures_iter(text) {
                let name = captures.get(1).unwrap();
                let list = captures.get(2).unwrap().as_str();
                let list = list.split(" where ").next().unwrap_or(list).split("\nwhere").next().unwrap_or(list);
                let list = list.split_whitespace().collect::<Vec<_>>().join(" ");
                let list = list.split(" where ").next().unwrap_or(&list);
                let (line, column) = position(text, lines, name.start());
                found.push((name.as_str().to_string(), split_bases(list), line, column));
            }
        }
        4 => {
            for captures in SCRIPT_BASES.captures_iter(text) {
                let name = captures.get(1).unwrap();
                let list = captures.get(2).unwrap().as_str().replace("extends", ",").replace("implements", ",");
                let (line, column) = position(text, lines, name.start());
                found.push((name.as_str().to_string(), split_bases(&list), line, column));
            }
        }
        6 => {
            for captures in PYTHON_BASES.captures_iter(text) {
                let name = captures.get(1).unwrap();
                // `metaclass=ABCMeta` and `object` are not base classes worth listing.
                let list: Vec<&str> = captures.get(2).unwrap().as_str().split(',').map(str::trim).filter(|b| !b.is_empty() && !b.contains('=') && *b != "object").collect();
                let (line, column) = position(text, lines, name.start());
                found.push((name.as_str().to_string(), split_bases(&list.join(",")), line, column));
            }
        }
        2 => {
            for captures in RUST_IMPL.captures_iter(text) {
                let target = captures.get(2).unwrap();
                let (line, column) = position(text, lines, target.start());
                found.push((simple_name(target.as_str()), vec![simple_name(captures.get(1).unwrap().as_str())], line, column));
            }
        }
        _ => {}
    }
    found
}

fn extensions_of(text: &str, lines: &[usize]) -> Vec<(String, String, usize, usize)> {
    EXTENSION
        .captures_iter(text)
        .map(|captures| {
            let method = captures.get(1).unwrap();
            let (line, column) = position(text, lines, method.start());
            (simple_name(captures.get(2).unwrap().as_str()), method.as_str().to_string(), line, column)
        })
        .collect()
}

/// Identifiers of the code (outside comments and strings, but inside the holes of
/// interpolated strings): (name, byte offset).
fn identifiers(text: &str) -> Vec<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    fn word<'a>(text: &'a str, i: &mut usize, found: &mut Vec<(&'a str, usize)>) {
        let bytes = text.as_bytes();
        let start = *i;
        while *i < bytes.len() && (bytes[*i].is_ascii_alphanumeric() || bytes[*i] == b'_' || bytes[*i] >= 0x80) {
            *i += 1;
        }
        if let Some(w) = text.get(start..*i) {
            found.push((w, start));
        }
    }
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else if b == b'"' {
            let prefix = &bytes[i.saturating_sub(2)..i];
            let interpolated = prefix.ends_with(b"$") || prefix == b"$@" || prefix == b"@$";
            let verbatim = prefix.ends_with(b"@") || prefix == b"@$";
            i += 1;
            while i < bytes.len() {
                match bytes[i] {
                    b'\\' if !verbatim => i += 2,
                    b'"' if verbatim && bytes.get(i + 1) == Some(&b'"') => i += 2,
                    b'"' => break,
                    b'\n' if !verbatim => break,
                    b'{' if interpolated && bytes.get(i + 1) == Some(&b'{') => i += 2,
                    b'{' if interpolated => {
                        // A hole: code up to the matching brace.
                        i += 1;
                        let mut depth = 0;
                        while i < bytes.len() && !(bytes[i] == b'}' && depth == 0) && bytes[i] != b'"' {
                            match bytes[i] {
                                b'{' => depth += 1,
                                b'}' => depth -= 1,
                                _ => {}
                            }
                            if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
                                word(text, &mut i, &mut found);
                            } else {
                                i += 1;
                            }
                        }
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            i += 1;
        } else if b == b'\'' && (bytes.get(i + 2) == Some(&b'\'') || bytes.get(i + 1) == Some(&b'\\') && bytes.get(i + 3) == Some(&b'\'')) {
            i += if bytes.get(i + 1) == Some(&b'\\') { 4 } else { 3 };
        } else if b.is_ascii_alphabetic() || b == b'_' || b >= 0x80 {
            word(text, &mut i, &mut found);
        } else if b.is_ascii_digit() {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.') {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    found
}

fn worth_a_lens(kind: SymbolKind) -> bool {
    !matches!(kind, SymbolKind::EnumMember | SymbolKind::Module | SymbolKind::Constructor)
}

/// The Code Vision of `file`, against every file of its language in `corpus` (which may
/// include `file` itself; it is used instead of its copy).
pub fn compute(file: &SourceFile, corpus: &[Arc<SourceFile>]) -> Vec<Lens> {
    let files: Vec<&SourceFile> = std::iter::once(file).chain(corpus.iter().map(|f| f.as_ref()).filter(|f| f.path != file.path && family(f.language) == family(file.language))).collect();
    let wanted: Vec<&Symbol> = file.symbols.iter().filter(|s| worth_a_lens(s.kind) && s.name.chars().count() >= 2).collect();
    if wanted.is_empty() {
        return vec![];
    }

    // Declarations: their lines are not usages (overrides and implementations included).
    let mut declared: HashSet<(usize, usize, &str)> = HashSet::new();
    for (index, f) in files.iter().enumerate() {
        for symbol in &f.symbols {
            declared.insert((index, symbol.line, symbol.name.as_str()));
        }
    }

    // Usages: every identifier of the code named like a symbol of the file.
    let names: HashSet<&str> = wanted.iter().map(|s| s.name.as_str()).collect();
    let mut usages: HashMap<&str, Vec<Location>> = HashMap::new();
    for (index, f) in files.iter().enumerate() {
        let lines = line_starts(&f.text);
        for (word, offset) in identifiers(&f.text) {
            if !names.contains(word) {
                continue;
            }
            let (line, column) = position(&f.text, &lines, offset);
            if declared.contains(&(index, line, word)) {
                continue;
            }
            let list = usages.entry(word).or_default();
            if list.len() < 2000 {
                list.push(f.location(line, column, word.chars().count()));
            }
        }
    }

    // Inheritance: base name → derived types, then members of the derived types.
    let mut derived: HashMap<&str, Vec<(usize, &str, usize, usize)>> = HashMap::new();
    for (index, f) in files.iter().enumerate() {
        for (name, bases, line, column) in &f.bases {
            for base in bases {
                if base != name {
                    derived.entry(base.as_str()).or_default().push((index, name.as_str(), *line, *column));
                }
            }
        }
    }
    let descendants = |name: &str| -> Vec<(usize, &str, usize, usize)> {
        let mut all = Vec::new();
        let mut seen: HashSet<&str> = HashSet::from([name]);
        let mut pending = vec![name];
        while let Some(current) = pending.pop() {
            for entry in derived.get(current).into_iter().flatten() {
                if seen.insert(entry.1) {
                    all.push(*entry);
                    pending.push(entry.1);
                }
            }
        }
        all
    };
    let mut extensions: HashMap<&str, Vec<Location>> = HashMap::new();
    for f in &files {
        for (target, method, line, column) in &f.extensions {
            extensions.entry(target.as_str()).or_default().push(f.location(*line, *column, method.chars().count()));
        }
    }
    let kinds: HashMap<&str, SymbolKind> = files.iter().flat_map(|f| f.symbols.iter()).filter(|s| s.kind.is_type()).map(|s| (s.name.as_str(), s.kind)).collect();

    let source_lines: Vec<&str> = file.text.lines().collect();
    let mut lenses = Vec::new();
    for symbol in wanted {
        let mut items = Vec::new();
        let used = usages.get(symbol.name.as_str()).cloned().unwrap_or_default();
        // Interface members and overridable members are used through their implementations.
        items.push(LensItem { kind: LensKind::Usages, targets: Arc::new(used.clone()) });
        if symbol.kind.is_type() {
            let heirs: Vec<Location> = descendants(&symbol.name).into_iter().map(|(index, name, line, column)| files[index].location(line, column, name.chars().count())).collect();
            if !heirs.is_empty() {
                let kind = if symbol.kind == SymbolKind::Interface { LensKind::Implementations } else { LensKind::Inheritors };
                items.push(LensItem { kind, targets: Arc::new(heirs) });
            }
            if let Some(list) = extensions.get(symbol.name.as_str()) {
                items.push(LensItem { kind: LensKind::ExtensionMethods, targets: Arc::new(list.clone()) });
            }
        } else if matches!(symbol.kind, SymbolKind::Method | SymbolKind::Property | SymbolKind::Event | SymbolKind::Function) && !symbol.container.is_empty() {
            let owner = simple_name(symbol.container.rsplit('.').next().unwrap_or(&symbol.container));
            let interface = kinds.get(owner.as_str()) == Some(&SymbolKind::Interface);
            let mut found = Vec::new();
            for (index, heir, _, _) in descendants(&owner) {
                let f = files[index];
                for member in f.symbols.iter().filter(|m| m.name == symbol.name && simple_name(m.container.rsplit('.').next().unwrap_or("")) == heir) {
                    let line = f.text.lines().nth(member.line - 1).unwrap_or("");
                    // A class member is overridden explicitly in C# and C++; Rust and TypeScript implement.
                    if interface || !matches!(f.language, Language::CSharp) || line.contains("override") {
                        let column = line.find(&member.name).map(|b| line[..b].chars().count()).unwrap_or(0);
                        found.push(f.location(member.line, column, member.name.chars().count()));
                    }
                }
            }
            if !found.is_empty() {
                items.push(LensItem { kind: if interface { LensKind::Implementations } else { LensKind::Overrides }, targets: Arc::new(found) });
            }
        }
        let line_text = source_lines.get(symbol.line.saturating_sub(1)).copied().unwrap_or("");
        let column = line_text.chars().take_while(|c| c.is_whitespace()).count();
        lenses.push(Lens { line: symbol.line, column, name: symbol.name.clone(), items });
    }
    lenses.sort_by_key(|l| l.line);
    lenses.dedup_by_key(|l| l.line);
    lenses
}

struct Cached {
    modified: Option<SystemTime>,
    size: u64,
    file: Arc<SourceFile>,
}

static CACHE: LazyLock<Mutex<HashMap<PathBuf, Cached>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// The files of `root` in the family of `language`, parsed (from the cache when unchanged).
/// `open` are the texts of open, possibly unsaved, documents.
pub fn corpus(root: &Path, language: Language, open: &[(PathBuf, String)]) -> Vec<Arc<SourceFile>> {
    let wanted = family(language);
    let paths: Vec<PathBuf> = super::index::source_files(root).into_iter().filter(|p| family(Language::from_path(p)) == wanted).take(20_000).collect();
    let mut cache = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    let mut files = Vec::with_capacity(paths.len());
    for path in paths {
        if let Some((_, text)) = open.iter().find(|(p, _)| *p == path) {
            files.push(Arc::new(SourceFile::new(path.clone(), Language::from_path(&path), text.clone())));
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else { continue };
        if meta.len() > 2_000_000 {
            continue;
        }
        let modified = meta.modified().ok();
        if let Some(cached) = cache.get(&path).filter(|c| c.modified == modified && c.size == meta.len()) {
            files.push(cached.file.clone());
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        let file = Arc::new(SourceFile::new(path.clone(), Language::from_path(&path), text));
        cache.insert(path, Cached { modified, size: meta.len(), file: file.clone() });
        files.push(file);
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, text: &str) -> Arc<SourceFile> {
        Arc::new(SourceFile::new(PathBuf::from(name), Language::from_path(Path::new(name)), text.to_string()))
    }

    fn items(lenses: &[Lens], name: &str) -> Vec<String> {
        lenses.iter().find(|l| l.name == name).map(|l| l.items.iter().map(LensItem::label).collect()).unwrap_or_default()
    }

    #[test]
    fn csharp_usages_implementations_overrides_and_extensions() {
        let shapes = file(
            "Shapes.cs",
            "namespace Geo;\n\npublic interface IShape\n{\n    double Area();\n}\n\npublic abstract class Shape : IShape\n{\n    public abstract double Area();\n    public virtual string Name => \"shape\";\n}\n\npublic class Circle : Shape, IComparable<Circle>\n{\n    public override double Area() => 3.14;\n    public override string Name => \"circle\";\n}\n\npublic sealed class Square : Shape\n{\n    public override double Area() => 1; // Area of a unit square\n}\n",
        );
        let program = file(
            "Program.cs",
            "using Geo;\n\nIShape shape = new Circle();\nConsole.WriteLine(shape.Area());\nConsole.WriteLine(\"Area\");\nvar square = new Square();\nConsole.WriteLine(square.Describe());\n\nstatic class ShapeExtensions\n{\n    public static string Describe(this Shape shape) => shape.Name;\n    public static bool IsRound(this IShape shape) => shape is Circle;\n}\n",
        );
        let corpus = vec![shapes.clone(), program.clone()];
        let lenses = compute(&shapes, &corpus);
        assert_eq!(items(&lenses, "IShape"), ["3 usages", "3 implementations", "1 extension method"]);
        assert_eq!(items(&lenses, "Shape"), ["3 usages", "2 inheritors", "1 extension method"]);
        assert_eq!(items(&lenses, "Circle"), ["2 usages"]);
        // The string "Area" and the comment are not usages; the declarations neither.
        assert_eq!(lenses.iter().find(|l| l.name == "Area" && l.line == 5).map(|l| l.items.iter().map(LensItem::label).collect::<Vec<_>>()).unwrap(), ["1 usage", "3 implementations"]);
        assert_eq!(lenses.iter().find(|l| l.name == "Area" && l.line == 10).map(|l| l.items.iter().map(LensItem::label).collect::<Vec<_>>()).unwrap(), ["1 usage", "2 overrides"]);
        assert_eq!(items(&lenses, "Name"), ["1 usage", "1 override"]);
        let square = lenses.iter().find(|l| l.name == "Square").unwrap();
        assert_eq!((square.line, square.column), (20, 0));
        let usage = &lenses.iter().find(|l| l.name == "Circle").unwrap().items[0].targets[0];
        assert_eq!((usage.path.to_str(), usage.line, usage.column, usage.text.as_str()), (Some("Program.cs"), 3, 19, "IShape shape = new Circle();"));
    }

    #[test]
    fn rust_traits_and_typescript_classes() {
        let shapes = file("shapes.rs", "pub trait Shape {\n    fn area(&self) -> f64;\n}\n\npub struct Circle;\n\nimpl Shape for Circle {\n    fn area(&self) -> f64 { 3.14 }\n}\n\nimpl std::fmt::Display for Circle {\n    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { write!(f, \"circle\") }\n}\n");
        let main = file("main.rs", "use shapes::{Circle, Shape};\nfn main() {\n    let c = Circle;\n    println!(\"{}\", c.area());\n}\n");
        let lenses = compute(&shapes, &[shapes.clone(), main]);
        assert_eq!(items(&lenses, "Shape"), ["2 usages", "1 implementation"]);
        assert_eq!(items(&lenses, "area"), ["1 usage", "1 implementation"]);

        let animals = file("animals.ts", "export interface Animal { speak(): string; }\nexport class Dog implements Animal {\n  speak() { return 'woof'; }\n}\nexport class Puppy extends Dog {}\n");
        let lenses = compute(&animals, std::slice::from_ref(&animals));
        assert_eq!(items(&lenses, "Animal"), ["1 usage", "2 implementations"]);
        assert_eq!(items(&lenses, "Dog"), ["1 usage", "1 inheritor"]);
    }

    #[test]
    fn identifiers_skip_comments_and_strings_but_not_interpolations() {
        let text = "var a = b; // c\n/* d */ var s = \"e\\\"f\" + $\"x{g:N2}y{{z}}\" + @\"h\"\"i\" + $@\"{k}\" + 'j';";
        let words: Vec<&str> = identifiers(text).into_iter().map(|w| w.0).collect();
        assert_eq!(words, ["var", "a", "b", "var", "s", "g", "N2", "k"]);
        assert_eq!(split_bases("Base<T>, IList<int>, System.IDisposable"), ["Base", "IList", "IDisposable"]);
    }
}
