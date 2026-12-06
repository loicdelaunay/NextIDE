//! F# (`.fs`, `.fsi`, `.fsx`) coloured by a lexer and outlined by indentation. (The
//! tree-sitter grammar for F# was not used: its generated parser is 75 MB of C, too slow to
//! build and too large for the executable.)

use super::syntax::{Symbol, SymbolKind, Token};
use std::ops::Range;

pub const KEYWORDS: &[&str] = &[
    "abstract", "and", "as", "assert", "base", "begin", "class", "default", "delegate", "do", "done", "downcast", "downto", "elif", "else", "end", "exception",
    "extern", "false", "finally", "fixed", "for", "fun", "function", "global", "if", "in", "inherit", "inline", "interface", "internal", "lazy", "let", "match",
    "member", "module", "mutable", "namespace", "new", "not", "null", "of", "open", "or", "override", "private", "public", "rec", "return", "select", "sig",
    "static", "struct", "then", "to", "true", "try", "type", "upcast", "use", "val", "void", "when", "while", "with", "yield", "async", "task", "seq", "query",
];

const TYPES: &[&str] = &[
    "int", "int64", "float", "float32", "decimal", "string", "char", "bool", "byte", "unit", "obj", "list", "array", "option", "seq", "Map", "Set", "Result",
    "Async", "Task", "exn", "bigint", "uint", "sbyte", "int16", "uint64", "nativeint",
];

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn word_end(bytes: &[u8], at: usize) -> usize {
    let mut end = at;
    while end < bytes.len() && is_ident(bytes[end]) {
        end += 1;
    }
    end
}

pub fn tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let mut previous = String::new();
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                let end = text[i..].find('\n').map(|e| i + e).unwrap_or(bytes.len());
                out.push((i..end, Token::Comment));
                i = end;
            }
            b'(' if bytes.get(i + 1) == Some(&b'*') && bytes.get(i + 2) != Some(&b')') => {
                // (* nested (* comments *) *)
                let mut depth = 0;
                let mut end = i;
                while end < bytes.len() {
                    if text[end..].starts_with("(*") {
                        depth += 1;
                        end += 2;
                    } else if text[end..].starts_with("*)") {
                        depth -= 1;
                        end += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        end += 1;
                    }
                }
                let end = end.min(bytes.len());
                out.push((i..end, Token::Comment));
                i = end;
            }
            b'"' => {
                let start = if i > 0 && matches!(bytes[i - 1], b'@' | b'$') { i - 1 } else { i };
                let verbatim = i > 0 && bytes[i - 1] == b'@';
                let end = if text[i..].starts_with("\"\"\"") {
                    text[i + 3..].find("\"\"\"").map(|e| i + 3 + e + 3).unwrap_or(bytes.len())
                } else {
                    let mut end = i + 1;
                    while end < bytes.len() {
                        match bytes[end] {
                            b'\\' if !verbatim => end += 2,
                            b'"' if verbatim && bytes.get(end + 1) == Some(&b'"') => end += 2,
                            b'"' => {
                                end += 1;
                                break;
                            }
                            _ => end += 1,
                        }
                    }
                    end.min(bytes.len())
                };
                out.push((start..end, Token::String));
                i = end;
            }
            b'\'' if bytes.get(i + 2) == Some(&b'\'') || (bytes.get(i + 1) == Some(&b'\\') && text.get(i + 2..).and_then(|rest| rest.find('\'')).is_some_and(|e| e < 6)) => {
                let end = text[i + 1..].find('\'').map(|e| i + 1 + e + 1).unwrap_or(i + 1);
                out.push((i..end, Token::String));
                i = end;
            }
            b'\'' if bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) => {
                // A type parameter: 'T.
                let end = word_end(bytes, i + 1);
                out.push((i..end, Token::TypeParameter));
                i = end;
            }
            b'[' if bytes.get(i + 1) == Some(&b'<') => {
                let end = text[i..].find(">]").map(|e| i + e + 2).unwrap_or(i + 2);
                out.push((i..end, Token::Attribute));
                i = end;
            }
            b'#' if text[..i].rsplit('\n').next().is_some_and(|before| before.trim().is_empty()) => {
                // #if, #load, #r "nuget: …"
                let end = word_end(bytes, i + 1);
                out.push((i..end, Token::Keyword));
                i = end;
            }
            c if c.is_ascii_digit() => {
                let mut end = i;
                while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'.' || bytes[end] == b'_') {
                    end += 1;
                }
                out.push((i..end, Token::Number));
                i = end;
            }
            c if is_ident(c) => {
                let end = word_end(bytes, i);
                let word = &text[i..end];
                let token = if KEYWORDS.contains(&word) {
                    Some(Token::Keyword)
                } else if TYPES.contains(&word) || matches!(previous.as_str(), "type" | "inherit" | "new" | ":" | "of" | "exception" | "interface") && word.starts_with(|c: char| c.is_alphabetic()) {
                    Some(Token::Type)
                } else if matches!(previous.as_str(), "let" | "rec" | "member" | "abstract" | "override" | "default" | "inline" | "val") {
                    Some(Token::Function)
                } else if matches!(previous.as_str(), "module" | "namespace" | "open") {
                    Some(Token::Namespace)
                } else if previous == "|" && word.starts_with(|c: char| c.is_ascii_uppercase()) {
                    Some(Token::Constant)
                } else {
                    None
                };
                if let Some(token) = token {
                    out.push((i..end, token));
                }
                // `member this.Name`: the name after the self identifier gets the colour.
                if !(matches!(previous.as_str(), "member" | "override" | "default") && bytes.get(end) == Some(&b'.')) {
                    previous = word.to_string();
                }
                i = end;
                continue;
            }
            b':' | b'|' => {
                previous = (c as char).to_string();
                i += 1;
                continue;
            }
            b'.' => {
                i += 1;
                continue;
            }
            _ => i += 1,
        }
        if !c.is_ascii_whitespace() {
            previous.clear();
        }
    }
    out
}

/// Namespaces, modules, types (with union cases), functions and members, nested by
/// indentation; the bodies of functions are skipped.
pub fn symbols(text: &str) -> Vec<Symbol> {
    const MODIFIERS: &[&str] = &["private", "internal", "public", "rec", "inline", "mutable", "static", "abstract", "override", "default", "member", "val"];
    let mut out = Vec::new();
    // Open modules and types: (indentation, name); a namespace or a top-level `module X`
    // (None) lasts until the next one.
    let mut scopes: Vec<(Option<usize>, String)> = Vec::new();
    let mut in_comment = false;
    let mut function: Option<usize> = None;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if in_comment {
            if trimmed.contains("*)") {
                in_comment = false;
            }
            continue;
        }
        if trimmed.starts_with("(*") && !trimmed.contains("*)") {
            in_comment = true;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") || trimmed.starts_with("(*") || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        while scopes.last().is_some_and(|(level, _)| level.is_some_and(|l| indent <= l)) && !trimmed.starts_with('|') && !trimmed.starts_with("with") {
            scopes.pop();
        }
        if function.is_some_and(|level| indent <= level) {
            function = None;
        }
        if function.is_some() {
            continue;
        }
        // Attributes before a declaration on the same line: [<Literal>] let x = 1
        let code = if trimmed.starts_with("[<") { trimmed.split_once(">]").map(|(_, rest)| rest.trim_start()).unwrap_or("") } else { trimmed };
        let words: Vec<&str> = code.split_whitespace().collect();
        let Some(first) = words.first().copied() else { continue };
        let mut at = 1;
        while words.get(at).is_some_and(|w| MODIFIERS.contains(w)) {
            at += 1;
        }
        let next = words.get(at).copied().unwrap_or("");
        let clean = |w: &str| w.split(['<', '(', '=', ':', ',']).next().unwrap_or("").to_string();
        let (kind, name, opens) = match first {
            "namespace" => (SymbolKind::Module, next.to_string(), false),
            "module" => (SymbolKind::Module, clean(next), code.contains('=')),
            "type" | "and" if first == "type" || code.contains('=') => {
                let kind = if code.contains("interface") { SymbolKind::Interface } else if code.contains("struct") { SymbolKind::Struct } else { SymbolKind::Class };
                (kind, clean(next), true)
            }
            "exception" => (SymbolKind::Class, clean(next), false),
            "let" | "member" | "override" | "abstract" | "default" | "static" | "val" => {
                let mut name = next.to_string();
                // member this.Name / member _.Name
                if first != "let" {
                    if let Some((_, member)) = name.split_once('.') {
                        name = member.to_string();
                    }
                }
                let name = clean(&name);
                let head = code.split('=').next().unwrap_or("");
                let kind = if first == "let" {
                    // `let x = …` is a value, `let f x = …` a function.
                    if head.split_whitespace().filter(|w| !MODIFIERS.contains(w)).count() <= 2 && !head.contains('(') && !code.contains(" fun ") { SymbolKind::Field } else { SymbolKind::Function }
                } else if code.contains(" with get") || (!head.contains('(') && head.split_whitespace().filter(|w| !MODIFIERS.contains(w)).count() <= 2) {
                    SymbolKind::Property
                } else {
                    SymbolKind::Method
                };
                (kind, name, false)
            }
            "new" => (SymbolKind::Constructor, "new".to_string(), false),
            "|" if !scopes.is_empty() => {
                let name = clean(words.get(1).copied().unwrap_or(""));
                if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    continue;
                }
                (SymbolKind::EnumMember, name, false)
            }
            _ => continue,
        };
        if name.is_empty() || !name.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '`') {
            continue;
        }
        let whole_file = first == "namespace" || (first == "module" && !opens);
        if whole_file {
            scopes.clear();
        }
        let container = scopes.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>().join(".");
        let column = line.find(&name).unwrap_or(indent) + 1;
        out.push(Symbol { name: name.clone(), kind, container, line: index + 1, column, depth: scopes.len() });
        if whole_file {
            scopes.push((None, name));
        } else if opens {
            scopes.push((Some(indent), name));
        } else if matches!(kind, SymbolKind::Function | SymbolKind::Method | SymbolKind::Property | SymbolKind::Field | SymbolKind::Constructor) {
            function = Some(indent);
        }
    }
    out
}

/// A new module file in an F# project, listed in the .fsproj before the last compiled file
/// (the entry point stays last: F# compiles files in order). Returns the file.
pub fn add_module(project: &std::path::Path, name: &str) -> Result<std::path::PathBuf, String> {
    let dir = project.parent().unwrap_or(std::path::Path::new("."));
    let file = dir.join(format!("{name}.fs"));
    if file.exists() {
        return Err(format!("{} exists.", file.display()));
    }
    let namespace = project.file_stem().map(|s| s.to_string_lossy().replace([' ', '-'], "_")).unwrap_or_default();
    std::fs::write(&file, format!("module {namespace}.{name}\n\nlet hello name = sprintf \"Hello %s\" name\n")).map_err(|e| e.to_string())?;
    let text = std::fs::read_to_string(project).map_err(|e| e.to_string())?;
    std::fs::write(project, with_compile_item(&text, &format!("{name}.fs"))).map_err(|e| e.to_string())?;
    Ok(file)
}

/// The project text with `<Compile Include="file" />` before its last Compile item (or in a
/// new ItemGroup).
pub fn with_compile_item(project: &str, file: &str) -> String {
    let item = format!("<Compile Include=\"{file}\" />");
    if let Some(last) = project.rfind("<Compile Include=") {
        let line_start = project[..last].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let indent = &project[line_start..last];
        let newline = if project.contains("\r\n") { "\r\n" } else { "\n" };
        return format!("{}{indent}{item}{newline}{}", &project[..line_start], &project[line_start..]);
    }
    match project.rfind("</Project>") {
        Some(end) => format!("{}  <ItemGroup>\n    {item}\n  </ItemGroup>\n{}", &project[..end], &project[end..]),
        None => project.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modules_are_added_before_the_entry_point() {
        let project = "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n    <Compile Include=\"Library.fs\" />\n    <Compile Include=\"Program.fs\" />\n  </ItemGroup>\n</Project>\n";
        assert_eq!(with_compile_item(project, "Pricing.fs"), "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n    <Compile Include=\"Library.fs\" />\n    <Compile Include=\"Pricing.fs\" />\n    <Compile Include=\"Program.fs\" />\n  </ItemGroup>\n</Project>\n");
        assert!(with_compile_item("<Project>\n</Project>", "A.fs").contains("<ItemGroup>\n    <Compile Include=\"A.fs\" />"));
        let dir = crate::core::db::tests::TempDir::new();
        let fsproj = dir.file("App/App.fsproj", project);
        let file = add_module(&fsproj, "Pricing").unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("module App.Pricing"));
        assert!(add_module(&fsproj, "Pricing").is_err());
    }

    fn token_of(tokens: &[(Range<usize>, Token)], text: &str, needle: &str) -> Option<Token> {
        let at = text.find(needle)?;
        tokens.iter().find(|(r, _)| r.start <= at && at < r.end).map(|(_, t)| *t)
    }

    const SAMPLE: &str = "namespace Shop\n\nopen System\n\n/// A product.\n[<CLIMutable>]\ntype Product = { Id: int; Name: string; Price: decimal }\n\ntype Shape =\n    | Circle of radius: float\n    | Square of float\n\nmodule Pricing =\n    let vat = 0.2m\n    let total (items: Product list) =\n        let sum = items |> List.sumBy (fun p -> p.Price)\n        sum * (1m + vat)\n\ntype Cart() =\n    member val Items : Product list = [] with get, set\n    member this.Count = this.Items.Length\n    member this.Add(p: Product) = this.Items <- p :: this.Items\n    (* a block (* nested *) comment *)\n    override _.ToString() = \"cart\"\n";

    #[test]
    fn colours() {
        let t = tokens(SAMPLE);
        assert_eq!(token_of(&t, SAMPLE, "namespace"), Some(Token::Keyword));
        assert_eq!(token_of(&t, SAMPLE, "Shop"), Some(Token::Namespace));
        assert_eq!(token_of(&t, SAMPLE, "/// A product"), Some(Token::Comment));
        assert_eq!(token_of(&t, SAMPLE, "[<CLIMutable>]"), Some(Token::Attribute));
        assert_eq!(token_of(&t, SAMPLE, "Product ="), Some(Token::Type));
        assert_eq!(token_of(&t, SAMPLE, "decimal"), Some(Token::Type));
        assert_eq!(token_of(&t, SAMPLE, "Circle"), Some(Token::Constant));
        assert_eq!(token_of(&t, SAMPLE, "total"), Some(Token::Function));
        assert_eq!(token_of(&t, SAMPLE, "Add("), Some(Token::Function));
        assert_eq!(token_of(&t, SAMPLE, "(* a block"), Some(Token::Comment));
        assert_eq!(token_of(&t, SAMPLE, "\"cart\""), Some(Token::String));
        assert_eq!(token_of(&t, SAMPLE, "0.2m"), Some(Token::Number));
    }

    #[test]
    fn outline() {
        let symbols = symbols(SAMPLE);
        let names: Vec<(&str, SymbolKind, &str)> = symbols.iter().map(|s| (s.name.as_str(), s.kind, s.container.as_str())).collect();
        for expected in [
            ("Shop", SymbolKind::Module, ""),
            ("Product", SymbolKind::Class, "Shop"),
            ("Shape", SymbolKind::Class, "Shop"),
            ("Circle", SymbolKind::EnumMember, "Shop.Shape"),
            ("Pricing", SymbolKind::Module, "Shop"),
            ("vat", SymbolKind::Field, "Shop.Pricing"),
            ("total", SymbolKind::Function, "Shop.Pricing"),
            ("Cart", SymbolKind::Class, "Shop"),
            ("Items", SymbolKind::Property, "Shop.Cart"),
            ("Count", SymbolKind::Property, "Shop.Cart"),
            ("Add", SymbolKind::Method, "Shop.Cart"),
            ("ToString", SymbolKind::Method, "Shop.Cart"),
        ] {
            assert!(names.contains(&expected), "{expected:?} in {names:?}");
        }
        assert!(!names.iter().any(|(n, _, _)| *n == "sum"), "locals are not listed");
    }
}
