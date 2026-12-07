//! What follows an accepted completion, as in Rider: a space after a keyword that always
//! takes something after it, parentheses after a method (the caret inside when it takes
//! arguments), `if (|)` after a statement keyword, and a new line after a block keyword
//! (`else:` in Python, `try { | }`). Each behaviour can be turned off (Settings > Features).

use super::syntax::Language;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub space_after_keywords: bool,
    pub method_parentheses: bool,
    pub statement_parentheses: bool,
    pub newline_after_blocks: bool,
}

impl Options {
    pub const ALL_ON: Options = Options { space_after_keywords: true, method_parentheses: true, statement_parentheses: true, newline_after_blocks: true };

    pub fn to_bits(self) -> u8 {
        u8::from(self.space_after_keywords) | u8::from(self.method_parentheses) << 1 | u8::from(self.statement_parentheses) << 2 | u8::from(self.newline_after_blocks) << 3
    }

    pub fn from_bits(bits: u8) -> Self {
        Options { space_after_keywords: bits & 1 != 0, method_parentheses: bits & 2 != 0, statement_parentheses: bits & 4 != 0, newline_after_blocks: bits & 8 != 0 }
    }
}

/// The text added after the completion, and where the caret goes in it (in chars).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suffix {
    pub text: String,
    pub caret: usize,
}

impl Suffix {
    fn at_end(text: impl Into<String>) -> Self {
        let text = text.into();
        Suffix { caret: text.chars().count(), text }
    }
}

/// What the completion is being inserted into.
pub struct Context<'a> {
    pub language: Language,
    /// LSP CompletionItemKind (2 method, 3 function, 4 constructor, 7 class, 14 keyword…).
    pub kind: u8,
    /// The inserted text and the item's detail (a signature, for a method).
    pub inserted: &'a str,
    pub detail: &'a str,
    /// The line before the inserted text and the rest of the line after it.
    pub before: &'a str,
    pub after: &'a str,
    /// Indentation of the line and one indentation step.
    pub indent: &'a str,
    pub unit: &'a str,
}

const BRACE_LANGUAGES: [Language; 6] = [Language::CSharp, Language::JavaScript, Language::TypeScript, Language::Tsx, Language::C, Language::Cpp];

pub fn suffix(context: &Context, options: Options) -> Option<Suffix> {
    let language = context.language;
    if language.is_data() || matches!(language, Language::Xml | Language::Plain | Language::Markdown) {
        return None;
    }
    let word = context.inserted.trim();
    // Snippets and completions that bring their own punctuation are left as they are.
    if word.is_empty() || !word.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '!') {
        return None;
    }
    let next = context.after.chars().next();
    let line_end = context.after.trim().is_empty();
    let keyword = context.kind == 14 || is_keyword(language, word);

    if keyword {
        // `if (|)`, `nameof(|)`.
        if options.statement_parentheses && next.is_none_or(|c| c.is_whitespace()) && line_end {
            if BRACE_LANGUAGES.contains(&language) && STATEMENTS.contains(&word) && !(word == "using" && context.before.trim().is_empty() && is_directive_position(context)) {
                return Some(Suffix { text: " ()".into(), caret: 2 });
            }
            if language == Language::CSharp && ["nameof", "typeof", "sizeof", "default", "checked", "unchecked"].contains(&word) && !context.before.trim_end().ends_with("case") {
                return Some(Suffix { text: "()".into(), caret: 1 });
            }
        }
        if options.newline_after_blocks && line_end {
            if let Some(block) = block_suffix(language, word, context) {
                return Some(block);
            }
        }
        let statement = BRACE_LANGUAGES.contains(&language) && STATEMENTS.contains(&word);
        if options.space_after_keywords && line_end && (takes_something_after(language, word) || statement) {
            return Some(Suffix::at_end(" "));
        }
        return None;
    }

    // Methods and functions: `Name(|)`, or `Name()|` when the signature shows no parameter.
    let callable = matches!(context.kind, 2 | 3 | 4) || (context.kind == 7 && context.before.trim_end().ends_with("new"));
    if options.method_parentheses && callable && next != Some('(') && next != Some('<') && !matches!(language, Language::Plain) {
        // After `nameof(` or a method group passed as an argument there is no call.
        if context.before.trim_end().ends_with("nameof(") || context.before.trim_end().ends_with('&') {
            return None;
        }
        let empty = takes_no_arguments(context.detail);
        return Some(Suffix { text: "()".into(), caret: if empty { 2 } else { 1 } });
    }
    None
}

/// `using` at the top of a C# file starts a directive, not a statement.
fn is_directive_position(context: &Context) -> bool {
    context.indent.is_empty()
}

/// The signature in `detail` declares no parameter: `Foo()`, `void Bar()`. Unknown: false.
fn takes_no_arguments(detail: &str) -> bool {
    match detail.find('(') {
        Some(open) => detail[open + 1..].trim_start().starts_with(')'),
        None => false,
    }
}

const STATEMENTS: [&str; 9] = ["if", "while", "for", "foreach", "switch", "catch", "using", "lock", "fixed"];

fn block_suffix(language: Language, word: &str, context: &Context) -> Option<Suffix> {
    let (indent, unit) = (context.indent, context.unit);
    if language == Language::Python {
        if ["else", "try", "finally"].contains(&word) {
            let text = format!(":\n{indent}{unit}");
            return Some(Suffix::at_end(text));
        }
        return None;
    }
    let braces = match language {
        Language::CSharp => ["try", "finally", "do"].contains(&word),
        Language::JavaScript | Language::TypeScript | Language::Tsx | Language::C | Language::Cpp => ["try", "finally", "do"].contains(&word),
        Language::Rust => word == "loop",
        _ => false,
    };
    if !braces {
        return None;
    }
    // C# puts the brace on its own line (Allman), the others on the same line.
    let open = if language == Language::CSharp { format!("\n{indent}{{\n{indent}{unit}") } else { format!(" {{\n{indent}{unit}") };
    let caret = open.chars().count();
    Some(Suffix { text: format!("{open}\n{indent}}}"), caret })
}

/// Keywords after which something always follows on the same line.
fn takes_something_after(language: Language, word: &str) -> bool {
    let list: &[&str] = match language {
        Language::CSharp => &[
            "abstract", "as", "async", "await", "case", "class", "const", "delegate", "else", "enum", "event", "explicit", "extern", "goto", "implicit",
            "in", "interface", "internal", "is", "namespace", "new", "operator", "out", "override", "params", "partial", "private", "protected", "public",
            "readonly", "record", "ref", "required", "return", "sealed", "static", "struct", "throw", "unsafe", "using", "var", "virtual", "void",
            "volatile", "where", "with", "yield", "let", "from", "select", "orderby", "group", "into", "join", "on", "equals", "by",
        ],
        Language::Rust => &[
            "as", "async", "const", "crate", "dyn", "else", "enum", "extern", "fn", "for", "if", "impl", "in", "let", "match", "mod", "move", "mut", "pub",
            "ref", "return", "static", "struct", "trait", "type", "unsafe", "use", "where", "while",
        ],
        Language::Go => &["case", "chan", "const", "defer", "else", "for", "func", "go", "goto", "if", "import", "interface", "map", "package", "range", "return", "struct", "switch", "type", "var"],
        Language::JavaScript | Language::TypeScript | Language::Tsx => &[
            "abstract", "as", "async", "await", "case", "class", "const", "declare", "delete", "else", "enum", "export", "extends", "from", "function", "implements",
            "import", "in", "instanceof", "interface", "keyof", "let", "namespace", "new", "of", "private", "protected", "public", "readonly", "return",
            "static", "throw", "type", "typeof", "var", "void", "yield",
        ],
        Language::C | Language::Cpp => &[
            "auto", "case", "class", "const", "constexpr", "else", "enum", "explicit", "extern", "friend", "goto", "inline", "namespace", "new", "operator",
            "private", "protected", "public", "return", "signed", "static", "struct", "template", "throw", "typedef", "typename", "union", "unsigned",
            "using", "virtual", "volatile", "delete", "long", "short",
        ],
        Language::Python => &[
            "and", "as", "assert", "async", "await", "class", "def", "del", "elif", "except", "for", "from", "global", "if", "import", "in", "is", "lambda",
            "nonlocal", "not", "or", "raise", "return", "while", "with", "yield", "match", "case",
        ],
        _ => &[],
    };
    list.contains(&word)
}

fn is_keyword(language: Language, word: &str) -> bool {
    takes_something_after(language, word) || STATEMENTS.contains(&word) && BRACE_LANGUAGES.contains(&language) || language.keywords().contains(&word) && word.chars().all(|c| c.is_ascii_lowercase())
}

/// What the completion list shows at the right of an item, as in Rider: the type of a
/// member (`IServiceCollection` for `builder.Services`, the return type of a method), the
/// namespace of a type, found in the signature the language server describes it with.
pub fn signature_type(signature: &str, label: &str, kind: u8) -> String {
    let normalized: String = signature.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).collect();
    let mut text = normalized.trim();
    // "(extension) …", "(local variable) …", "(awaitable) …".
    while text.starts_with('(') {
        match text.find(')') {
            Some(end) => text = text[end + 1..].trim_start(),
            None => break,
        }
    }
    // "… (+ 2 overloads)".
    if let Some(at) = text.rfind(" (+ ") {
        text = text[..at].trim_end();
    }
    if text.is_empty() {
        return String::new();
    }
    if matches!(kind, 7 | 8 | 9 | 13 | 22 | 25) {
        // "class Microsoft.AspNetCore.Builder.WebApplicationBuilder" → its namespace.
        let name = text.rsplit(' ').next().unwrap_or(text);
        let name = name.split('<').next().unwrap_or(name);
        return name.rsplit_once('.').map(|(namespace, _)| namespace.to_string()).unwrap_or_default();
    }
    let name = label.trim_end_matches("<>").trim_end_matches("()");
    let is_name = |c: char| c.is_alphanumeric() || c == '_';
    let bytes: Vec<(usize, char)> = text.char_indices().collect();
    let mut found: Option<(usize, char)> = None;
    for (position, _) in text.match_indices(name) {
        let before = text[..position].chars().next_back();
        let after = text[position + name.len()..].chars().next();
        if after.is_some_and(is_name) || before.is_some_and(is_name) {
            continue;
        }
        match before {
            Some('.') => {
                found = Some((position, '.'));
                break;
            }
            Some(' ') if found.is_none() || found.is_some_and(|f| f.1 == ' ') => found = Some((position, ' ')),
            _ => {}
        }
    }
    let _ = bytes;
    let Some((position, separator)) = found else { return String::new() };
    let mut before = text[..position].trim_end();
    if separator == '.' {
        // "IServiceCollection IServiceCollection." → the return type, without the qualifier.
        before = before.trim_end_matches('.');
        let mut depth = 0i32;
        let mut cut = None;
        for (index, c) in before.char_indices() {
            match c {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth -= 1,
                ' ' if depth == 0 => cut = Some(index),
                _ => {}
            }
        }
        before = match cut {
            Some(index) => &before[..index],
            None => "",
        };
    }
    let words: Vec<&str> = before.split_whitespace().filter(|w| !matches!(*w, "static" | "readonly" | "const" | "async" | "virtual" | "override" | "abstract" | "ref" | "out" | "in" | "params" | "this" | "new" | "public" | "private" | "protected" | "internal")).collect();
    words.join(" ")
}

/// The names of the parameters a call must give (no default value), from the parameters of a
/// signature: `Action<A, B> configure`, `bool flag = false` → `configure`.
pub fn required_parameter_names(parameters: &[&str]) -> Vec<String> {
    parameters
        .iter()
        .filter(|p| !p.contains('=') && !p.contains("?:") && !p.trim_start().starts_with("params ") && !p.trim_start().starts_with('*'))
        .filter_map(|p| {
            let text = p.trim().trim_end_matches(',');
            // `name: Type` (TypeScript, Python, Rust) or `Type name` (C#, Java, C).
            let name = match text.split_once(':') {
                Some((name, _)) if !text.contains("::") => name.trim(),
                _ => text.rsplit(|c: char| c.is_whitespace() || c == '*' || c == '&').next().unwrap_or(text),
            };
            let name: String = name.chars().filter(|c| c.is_alphanumeric() || *c == '_').collect();
            (!name.is_empty() && name != "self").then_some(name)
        })
        .collect()
}

/// The arguments of a call whose `(` is at the start of `text`: their char ranges (empty for
/// `()`), and where the closing `)` is. None when it is not closed.
pub fn argument_ranges(text: &str) -> Option<(Vec<std::ops::Range<usize>>, usize)> {
    let chars: Vec<char> = text.chars().collect();
    if chars.first() != Some(&'(') {
        return None;
    }
    let mut ranges = Vec::new();
    let mut depth = 0usize;
    let mut start = 1;
    let mut quote: Option<char> = None;
    let mut index = 1;
    while index < chars.len() {
        let c = chars[index];
        if let Some(q) = quote {
            if c == '\\' {
                index += 1;
            } else if c == q {
                quote = None;
            }
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '(' | '[' | '{' => depth += 1,
                ')' | ']' | '}' if depth > 0 => depth -= 1,
                ')' => {
                    ranges.push(trimmed(&chars, start, index));
                    return Some((ranges, index));
                }
                ',' if depth == 0 => {
                    ranges.push(trimmed(&chars, start, index));
                    start = index + 1;
                }
                '\n' if depth == 0 && index > 400 => return None,
                _ => {}
            }
        }
        index += 1;
    }
    None
}

fn trimmed(chars: &[char], mut start: usize, mut end: usize) -> std::ops::Range<usize> {
    while start < end && chars[start].is_whitespace() {
        start += 1;
    }
    while end > start && chars[end - 1].is_whitespace() {
        end -= 1;
    }
    start..end
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(language: Language, kind: u8, inserted: &str, before: &str, after: &str) -> Option<Suffix> {
        at_with(language, kind, inserted, "", before, after, Options::ALL_ON)
    }

    fn at_with(language: Language, kind: u8, inserted: &str, detail: &str, before: &str, after: &str, options: Options) -> Option<Suffix> {
        let indent: String = before.chars().take_while(|c| c.is_whitespace()).collect();
        suffix(&Context { language, kind, inserted, detail, before, after, indent: &indent, unit: "    " }, options)
    }

    fn text(suffix: Option<Suffix>) -> String {
        suffix.map(|s| {
            let mut text = s.text.clone();
            let byte = text.char_indices().nth(s.caret).map(|(i, _)| i).unwrap_or(text.len());
            text.insert(byte, '|');
            text
        }).unwrap_or_default()
    }

    #[test]
    fn keywords_get_a_space_statements_parentheses_and_blocks_a_new_line() {
        let cs = Language::CSharp;
        assert_eq!(text(at(cs, 14, "public", "    ", "")), " |");
        assert_eq!(text(at(cs, 14, "return", "        ", "")), " |");
        assert_eq!(text(at(cs, 14, "if", "        ", "")), " (|)");
        assert_eq!(text(at(cs, 14, "nameof", "        var n = ", "")), "(|)");
        assert_eq!(text(at(cs, 14, "try", "        ", "")), "\n        {\n            |\n        }");
        // `using` at the top is a directive; in a method a statement.
        assert_eq!(text(at(cs, 14, "using", "", "")), " |");
        assert_eq!(text(at(cs, 14, "using", "        ", "")), " (|)");
        // Words that stand alone, and anything in the middle of a line, get nothing.
        assert_eq!(text(at(cs, 14, "break", "        ", "")), "");
        assert_eq!(text(at(cs, 14, "this", "        ", "")), "");
        assert_eq!(text(at(cs, 14, "return", "        ", ";")), "");

        let js = Language::TypeScript;
        assert_eq!(text(at(js, 14, "try", "  ", "")), " {\n      |\n  }");
        assert_eq!(text(at(js, 14, "const", "  ", "")), " |");

        let py = Language::Python;
        assert_eq!(text(at(py, 14, "else", "    ", "")), ":\n        |");
        assert_eq!(text(at(py, 14, "def", "", "")), " |");
        assert_eq!(text(at(py, 14, "if", "    ", "")), " |");
        assert_eq!(text(at(Language::Rust, 14, "loop", "    ", "")), " {\n        |\n    }");

        // Nothing for data files.
        assert_eq!(text(at(Language::Json, 14, "true", "", "")), "");
    }

    #[test]
    fn methods_get_parentheses_with_the_caret_inside_when_they_take_arguments() {
        let cs = Language::CSharp;
        assert_eq!(text(at_with(cs, 2, "Greet", "string Greeter.Greet(string name)", "        greeter.", "", Options::ALL_ON)), "(|)");
        assert_eq!(text(at_with(cs, 2, "Clear", "void List.Clear()", "        list.", ";", Options::ALL_ON)), "()|");
        // Already followed by `(`, or used as a method group in nameof: left alone.
        assert_eq!(text(at_with(cs, 2, "Greet", "", "        greeter.", "(name)", Options::ALL_ON)), "");
        assert_eq!(text(at_with(cs, 2, "Greet", "", "        var n = nameof(", ")", Options::ALL_ON)), "");
        // A class after `new` is a constructor call.
        assert_eq!(text(at_with(cs, 7, "Greeter", "", "        var g = new ", "", Options::ALL_ON)), "(|)");
        assert_eq!(text(at_with(cs, 7, "Greeter", "", "        Greeter", "", Options::ALL_ON)), "");
    }

    #[test]
    fn each_behaviour_can_be_turned_off() {
        let off = Options { space_after_keywords: false, method_parentheses: false, statement_parentheses: false, newline_after_blocks: false };
        assert_eq!(Options::from_bits(Options::ALL_ON.to_bits()), Options::ALL_ON);
        assert_eq!(Options::from_bits(off.to_bits()), off);
        assert_eq!(at_with(Language::CSharp, 14, "public", "", "", "", off), None);
        assert_eq!(at_with(Language::CSharp, 2, "Greet", "", "x.", "", off), None);
        assert_eq!(at_with(Language::Python, 14, "else", "", "", "", off), None);
        // Without parentheses after statements, `if` gets a space.
        let only_space = Options { space_after_keywords: true, ..off };
        assert_eq!(text(at_with(Language::CSharp, 14, "if", "", "    ", "", only_space)), " |");
        assert_eq!(text(at_with(Language::Rust, 14, "if", "", "    ", "", only_space)), " |");
    }

    #[test]
    fn signatures_give_the_type_shown_in_the_list() {
        assert_eq!(signature_type("IServiceCollection WebApplicationBuilder.Services { get; }", "Services", 10), "IServiceCollection");
        assert_eq!(signature_type("(extension) IServiceCollection IServiceCollection.AddSerilog(Action<IServiceProvider, LoggerConfiguration> configureLogger) (+ 2 overloads)", "AddSerilog", 2), "IServiceCollection");
        assert_eq!(signature_type("(local variable) WebApplicationBuilder builder", "builder", 6), "WebApplicationBuilder");
        assert_eq!(signature_type("Task<ActionResult<List<string>>> TaskController.GetTasksAvailable()", "GetTasksAvailable", 2), "Task<ActionResult<List<string>>>");
        assert_eq!(signature_type("(extension) IServiceCollection ServiceCollectionHostedServiceExtensions.AddHostedService<THostedService>(this IServiceCollection services)", "AddHostedService<>", 2), "IServiceCollection");
        assert_eq!(signature_type("class Microsoft.AspNetCore.Builder.WebApplicationBuilder", "WebApplicationBuilder", 7), "Microsoft.AspNetCore.Builder");
        assert_eq!(signature_type("void Calc.Report.Print(string text)", "Print", 2), "void");
        assert_eq!(signature_type("", "x", 2), "");
    }

    #[test]
    fn calls_are_filled_with_their_required_parameters() {
        assert_eq!(required_parameter_names(&["Action<IServiceProvider, LoggerConfiguration> configureLogger", "bool preserveStaticLogger = false"]), vec!["configureLogger"]);
        assert_eq!(required_parameter_names(&["width: number", "height?: number"]), vec!["width"]);
        assert_eq!(required_parameter_names(&["self", "name: str", "count=1"]), vec!["name"]);
        assert_eq!(required_parameter_names(&["const char *text", "int size"]), vec!["text", "size"]);
        let (ranges, close) = argument_ranges("(a, Foo(b, c), \"x,y\") + 1").unwrap();
        assert_eq!(ranges, vec![1..2, 4..13, 15..20]);
        assert_eq!(close, 20);
        assert_eq!(argument_ranges("()").unwrap(), (vec![1..1], 1));
        assert_eq!(argument_ranges("(a, ").map(|r| r.1), None);
    }
}
