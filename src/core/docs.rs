//! Documentation cards shown when hovering code: built-in reference for keywords, the doc
//! comment of declarations found in the code ("smart documentation", without any server), and
//! the Markdown answered by language servers, all turned into one structured card.

use super::build::Severity;
use super::syntax::{Language, Symbol, SymbolKind, Syntax, Token};
use ropey::Rope;
use std::ops::Range;
use std::path::PathBuf;

/// Inline styles of documentation text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Plain,
    Strong,
    Emphasis,
    Code,
    Link,
}

pub type Inline = Vec<(String, Style)>;

/// Highlighted code: text, language and token spans (byte ranges into `text`).
#[derive(Debug, Clone, PartialEq)]
pub struct Code {
    pub text: String,
    pub language: Language,
    pub spans: Vec<(Range<usize>, Token)>,
}

impl Code {
    pub fn new(text: &str, language: Language) -> Self {
        let text = text.trim_end().to_string();
        let mut spans = Vec::new();
        if let Some(mut syntax) = Syntax::new(language) {
            let rope = Rope::from_str(&text);
            syntax.reparse(&rope);
            spans = syntax.highlights(&rope, 0..rope.len_bytes());
        }
        Self { text, language, spans }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Inline),
    Heading(String),
    Bullet(Inline),
    Code(Code),
    Rule,
}

/// What the card describes (decides the icon and the colour of its badge).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardKind {
    Keyword,
    Symbol(SymbolKind),
    /// Server answer whose kind is unknown.
    Info,
    /// Only diagnostics at this place.
    Problem,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocCard {
    pub kind: CardKind,
    pub title: String,
    /// "keyword · C#", "method · Inventory"…
    pub subtitle: String,
    pub signature: Option<Code>,
    pub body: Vec<Block>,
    pub example: Option<Code>,
    /// Where the declaration is (file, 1-based line).
    pub location: Option<(PathBuf, usize)>,
    pub diagnostics: Vec<(Severity, String)>,
    /// Where the information comes from ("rust-analyzer", "Keyword reference"…).
    pub source: String,
    pub link: Option<String>,
    /// Explanation written by the AI provider, on request.
    pub ai: Option<Result<String, String>>,
    pub ai_busy: bool,
}

impl DocCard {
    pub fn new(kind: CardKind, title: impl Into<String>, subtitle: impl Into<String>, source: impl Into<String>) -> Self {
        Self { kind, title: title.into(), subtitle: subtitle.into(), signature: None, body: vec![], example: None, location: None, diagnostics: vec![], source: source.into(), link: None, ai: None, ai_busy: false }
    }

    pub fn problems(diagnostics: Vec<(Severity, String)>) -> Self {
        let title = if diagnostics.len() == 1 { "1 problem".to_string() } else { format!("{} problems", diagnostics.len()) };
        Self { diagnostics, ..Self::new(CardKind::Problem, title, "", "") }
    }

    pub fn is_empty(&self) -> bool {
        self.signature.is_none() && self.body.is_empty() && self.example.is_none() && self.diagnostics.is_empty() && self.ai.is_none()
    }

    /// Plain text of the card, for the AI prompt and for copying.
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        if let Some(signature) = &self.signature {
            out.push_str(&signature.text);
            out.push('\n');
        }
        for block in &self.body {
            match block {
                Block::Paragraph(inline) | Block::Bullet(inline) => out.push_str(&inline.iter().map(|(t, _)| t.as_str()).collect::<String>()),
                Block::Heading(text) => out.push_str(text),
                Block::Code(code) => out.push_str(&code.text),
                Block::Rule => {}
            }
            out.push('\n');
        }
        out.trim().to_string()
    }
}

// ------------------------------------------------------------------------ Markdown

/// Inline Markdown: `code`, **strong**, *emphasis* / _emphasis_, [text](url).
pub fn parse_inline(text: &str) -> Inline {
    let mut out: Inline = Vec::new();
    let mut plain = String::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let flush = |plain: &mut String, out: &mut Inline| {
        if !plain.is_empty() {
            out.push((std::mem::take(plain), Style::Plain));
        }
    };
    let find = |from: usize, pattern: &[char]| -> Option<usize> { (from..chars.len().saturating_sub(pattern.len() - 1)).find(|&j| chars[j..].starts_with(pattern)) };
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' && i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() {
            plain.push(chars[i + 1]);
            i += 2;
            continue;
        }
        if c == '`' {
            if let Some(end) = find(i + 1, &['`']) {
                flush(&mut plain, &mut out);
                out.push((chars[i + 1..end].iter().collect(), Style::Code));
                i = end + 1;
                continue;
            }
        }
        if (c == '*' || c == '_') && i + 1 < chars.len() && chars[i + 1] == c {
            if let Some(end) = find(i + 2, &[c, c]).filter(|&end| end > i + 2) {
                flush(&mut plain, &mut out);
                out.push((chars[i + 2..end].iter().collect(), Style::Strong));
                i = end + 2;
                continue;
            }
        }
        let word_start = i == 0 || !chars[i - 1].is_alphanumeric();
        if (c == '*' || c == '_') && word_start && i + 1 < chars.len() && !chars[i + 1].is_whitespace() {
            if let Some(end) = find(i + 1, &[c]).filter(|&end| end > i + 1 && (end + 1 >= chars.len() || !chars[end + 1].is_alphanumeric())) {
                flush(&mut plain, &mut out);
                out.push((chars[i + 1..end].iter().collect(), Style::Emphasis));
                i = end + 1;
                continue;
            }
        }
        if c == '[' {
            if let Some(close) = find(i + 1, &[']']) {
                if chars.get(close + 1) == Some(&'(') {
                    if let Some(paren) = find(close + 2, &[')']) {
                        flush(&mut plain, &mut out);
                        let label: String = chars[i + 1..close].iter().collect();
                        out.push((label.trim_matches('`').to_string(), Style::Link));
                        i = paren + 1;
                        continue;
                    }
                }
            }
        }
        plain.push(c);
        i += 1;
    }
    flush(&mut plain, &mut out);
    // Merge neighbours of the same style.
    let mut merged: Inline = Vec::new();
    for (text, style) in out {
        match merged.last_mut() {
            Some((last, last_style)) if *last_style == style => last.push_str(&text),
            _ => merged.push((text.replace("&nbsp;", " ").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"), style)),
        }
    }
    merged
}

/// Markdown blocks; fenced code is highlighted with the fence's language (else `fallback`).
pub fn parse_markdown(text: &str, fallback: Language) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut paragraph: Vec<String> = Vec::new();
    let mut lines = text.lines().peekable();
    let flush = |paragraph: &mut Vec<String>, blocks: &mut Vec<Block>| {
        if !paragraph.is_empty() {
            let joined = paragraph.join(" ");
            paragraph.clear();
            if !joined.trim().is_empty() {
                blocks.push(Block::Paragraph(parse_inline(joined.trim())));
            }
        }
    };
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if let Some(fence) = trimmed.strip_prefix("```") {
            flush(&mut paragraph, &mut blocks);
            let language = fence_language(fence.trim()).unwrap_or(fallback);
            let mut code = Vec::new();
            for inner in lines.by_ref() {
                if inner.trim_start().starts_with("```") {
                    break;
                }
                code.push(inner);
            }
            let code = code.join("\n");
            if !code.trim().is_empty() {
                blocks.push(Block::Code(Code::new(&code, language)));
            }
        } else if trimmed.is_empty() {
            flush(&mut paragraph, &mut blocks);
        } else if trimmed.chars().all(|c| c == '-' || c == '*' || c == '_') && trimmed.len() >= 3 {
            flush(&mut paragraph, &mut blocks);
            if !matches!(blocks.last(), None | Some(Block::Rule)) {
                blocks.push(Block::Rule);
            }
        } else if trimmed.starts_with('#') {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Heading(trimmed.trim_start_matches('#').trim().to_string()));
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")).or_else(|| trimmed.strip_prefix("+ ")) {
            flush(&mut paragraph, &mut blocks);
            blocks.push(Block::Bullet(parse_inline(item)));
        } else if let Some((number, item)) = trimmed.split_once(". ").filter(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())) {
            flush(&mut paragraph, &mut blocks);
            let mut inline = vec![(format!("{number}. "), Style::Plain)];
            inline.extend(parse_inline(item));
            blocks.push(Block::Bullet(inline));
        } else {
            paragraph.push(trimmed.to_string());
        }
    }
    flush(&mut paragraph, &mut blocks);
    while matches!(blocks.last(), Some(Block::Rule)) {
        blocks.pop();
    }
    blocks
}

/// The language of a Markdown code fence (```csharp, ```ts…).
pub fn fence_language(name: &str) -> Option<Language> {
    Some(match name.to_ascii_lowercase().as_str() {
        "csharp" | "cs" | "c#" => Language::CSharp,
        "rust" | "rs" => Language::Rust,
        "go" => Language::Go,
        "typescript" | "ts" => Language::TypeScript,
        "tsx" | "typescriptreact" => Language::Tsx,
        "javascript" | "js" | "jsx" | "javascriptreact" => Language::JavaScript,
        "c" => Language::C,
        "cpp" | "c++" | "cxx" => Language::Cpp,
        "json" => Language::Json,
        "yaml" | "yml" => Language::Yaml,
        "toml" => Language::Toml,
        "xml" => Language::Xml,
        "python" | "py" | "python3" => Language::Python,
        "sql" | "sqlite" | "postgresql" | "mysql" | "tsql" | "plsql" => Language::Sql,
        "fsharp" | "fs" | "f#" => Language::FSharp,
        "vb" | "vbnet" | "vb.net" | "visualbasic" => Language::VisualBasic,
        "html" | "htm" | "xhtml" => Language::Html,
        "css" | "scss" | "less" => Language::Css,
        "vue" | "svelte" => Language::Vue,
        "razor" | "cshtml" | "blazor" => Language::Razor,
        "xaml" | "axaml" | "csproj" | "msbuild" | "svg" => Language::Xml,
        "proto" | "protobuf" => Language::Proto,
        "http" | "rest" => Language::Http,
        "dockerfile" | "docker" => Language::Dockerfile,
        "gdscript" | "gd" => Language::GdScript,
        "markdown" | "md" => Language::Markdown,
        "ini" | "cfg" => Language::Toml,
        "jsonc" | "json5" => Language::Json,
        _ => return None,
    })
}

/// A card from a language server's hover Markdown. The leading code block becomes the
/// signature; a second leading one (rust-analyzer puts the module path first) becomes the
/// subtitle; the first link to documentation becomes the card's link.
pub fn card_from_server(markdown: &str, language: Language, server: &str) -> Option<DocCard> {
    let mut blocks = parse_markdown(markdown, language);
    let mut card = DocCard::new(CardKind::Info, "", "", server);
    let leading_codes = blocks.iter().take_while(|b| matches!(b, Block::Code(_) | Block::Rule)).filter(|b| matches!(b, Block::Code(_))).count();
    if leading_codes >= 2 {
        if let Block::Code(path) = blocks.remove(0) {
            card.subtitle = path.text.lines().next().unwrap_or("").to_string();
        }
    }
    while matches!(blocks.first(), Some(Block::Rule)) {
        blocks.remove(0);
    }
    if let Some(Block::Code(code)) = blocks.first() {
        card.signature = Some(code.clone());
        blocks.remove(0);
    }
    while matches!(blocks.first(), Some(Block::Rule)) {
        blocks.remove(0);
    }
    // gopls ends with "[`fmt.Println` on pkg.go.dev](https://…)": keep it as the link.
    let link_re = regex::Regex::new(r"\[[^\]]*\]\((https?://[^)\s]+)\)").expect("valid regex");
    card.link = link_re.captures(markdown).map(|c| c[1].to_string());
    if card.link.is_some() {
        if let Some(Block::Paragraph(inline)) = blocks.last() {
            if inline.iter().all(|(_, s)| *s == Style::Link || *s == Style::Plain) && inline.iter().any(|(_, s)| *s == Style::Link) && inline.iter().map(|(t, _)| t.len()).sum::<usize>() < 80 {
                blocks.pop();
            }
        }
    }
    card.body = blocks;
    if let Some(signature) = &card.signature {
        card.title = signature_title(&signature.text);
        card.kind = signature_kind(&signature.text);
    }
    (!card.is_empty()).then_some(card)
}

/// "public static void WriteLine(string value)" → "WriteLine".
fn signature_title(signature: &str) -> String {
    let first = signature.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let before_paren = first.split('(').next().unwrap_or(first);
    let before_paren = before_paren.split(['=', ':', '<', '{']).next().unwrap_or(before_paren).trim();
    before_paren.rsplit([' ', '.', ':']).find(|w| !w.is_empty()).unwrap_or(first).trim_matches(|c: char| !c.is_alphanumeric() && c != '_').to_string()
}

fn signature_kind(signature: &str) -> CardKind {
    let words: Vec<&str> = signature.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect();
    let has = |w: &str| words.contains(&w);
    let kind = if has("class") {
        SymbolKind::Class
    } else if has("struct") {
        SymbolKind::Struct
    } else if has("interface") || has("trait") {
        SymbolKind::Interface
    } else if has("enum") {
        SymbolKind::Enum
    } else if has("namespace") || has("mod") || has("package") || has("module") {
        SymbolKind::Module
    } else if has("const") && !signature.contains('(') {
        SymbolKind::Constant
    } else if signature.contains('(') || has("fn") || has("func") || has("function") {
        SymbolKind::Method
    } else if has("type") {
        SymbolKind::TypeAlias
    } else if has("get") || has("set") {
        SymbolKind::Property
    } else {
        return CardKind::Info;
    };
    CardKind::Symbol(kind)
}

// ------------------------------------------------------------------- doc comments

/// The documentation comment written above line `line` (1-based) of `source`, as Markdown:
/// C# XML docs, JSDoc / Doxygen tags, or the plain text of `///` and `//` comments.
pub fn doc_comment(source: &str, line: usize, language: Language) -> Option<String> {
    let lines: Vec<&str> = source.lines().collect();
    let mut index = line.checked_sub(1)?; // the declaration line, 0-based
    // Skip attributes, decorators and blank lines between the comment and the declaration.
    let is_attribute = |l: &str| {
        let t = l.trim();
        (t.starts_with('[') && t.ends_with(']')) || t.starts_with("#[") || (t.starts_with('@') && !t.starts_with("@param"))
    };
    while index > 0 && is_attribute(lines.get(index - 1)?) {
        index -= 1;
    }
    let mut collected: Vec<String> = Vec::new();
    let previous = lines.get(index.checked_sub(1)?)?.trim();
    if previous.ends_with("*/") {
        // Block comment: walk up to its start.
        let mut i = index - 1;
        loop {
            collected.push(lines[i].to_string());
            if lines[i].contains("/*") || i == 0 {
                break;
            }
            i -= 1;
        }
        collected.reverse();
        let text = collected.join("\n");
        let inner = text.trim().trim_start_matches("/**").trim_start_matches("/*!").trim_start_matches("/*").trim_end_matches("*/");
        let cleaned: Vec<String> = inner.lines().map(|l| l.trim().trim_start_matches('*').strip_prefix(' ').unwrap_or(l.trim().trim_start_matches('*')).to_string()).collect();
        return tagged_comment(&cleaned.join("\n"));
    }
    let prefix = |l: &str| -> Option<String> {
        let t = l.trim_start();
        for marker in ["///", "//!", "//"] {
            if let Some(rest) = t.strip_prefix(marker) {
                return Some(rest.strip_prefix(' ').unwrap_or(rest).to_string());
            }
        }
        if matches!(language, Language::Yaml | Language::Toml) {
            return t.strip_prefix('#').map(|r| r.trim_start().to_string());
        }
        None
    };
    let mut i = index;
    while i > 0 {
        match prefix(lines[i - 1]) {
            Some(text) => collected.push(text),
            None => break,
        }
        i -= 1;
    }
    if collected.is_empty() {
        return None;
    }
    collected.reverse();
    let text = collected.join("\n");
    if text.contains("<summary>") || text.contains("<param") || text.contains("<returns>") {
        return xml_doc(&text);
    }
    if text.lines().any(|l| l.trim_start().starts_with('@') || l.trim_start().starts_with('\\')) {
        return tagged_comment(&text);
    }
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// What a folded documentation comment shows on its line, as Rider does: the text of its
/// `<summary>` (or of its first sentence when it has no XML) for `///` and `//!` lines; None for
/// other comments.
pub fn folded_summary(lines: &[String]) -> Option<String> {
    use std::sync::OnceLock;
    static INLINE: OnceLock<[regex::Regex; 3]> = OnceLock::new();
    let [reference, tag, summary] = INLINE.get_or_init(|| {
        [
            regex::Regex::new(r#"<(?:see|seealso|paramref|typeparamref)\s+(?:cref|langword|href|name)="(?:[A-Z]:)?([^"]+)"\s*/>"#).expect("regex"),
            regex::Regex::new(r"</?[a-zA-Z][^>]*>").expect("regex"),
            regex::Regex::new(r"(?s)<summary>(.*?)(?:</summary>|$)").expect("regex"),
        ]
    });
    let mut text = String::new();
    for line in lines {
        let trimmed = line.trim_start();
        let body = trimmed.strip_prefix("///").or_else(|| trimmed.strip_prefix("//!"))?;
        // `////` is a plain comment.
        if body.starts_with('/') {
            return None;
        }
        text.push_str(body.trim());
        text.push('\n');
    }
    let xml = text.contains('<') && text.contains('>');
    let body = match summary.captures(&text) {
        Some(found) => found[1].to_string(),
        None if xml && text.trim_start().starts_with('<') => return None,
        None => text.clone(),
    };
    // A cref names its member by its last part: `T:System.String` → `String`, `M:A.B(int)` → `B(int)`.
    let body = reference.replace_all(&body, |c: &regex::Captures| {
        let name = &c[1];
        let simple = name.split('(').next().unwrap_or(name);
        let last = simple.rsplit('.').next().unwrap_or(simple);
        format!("{last}{}", &name[simple.len()..])
    });
    let body = tag.replace_all(&body, "");
    let mut line = body.split_whitespace().collect::<Vec<_>>().join(" ").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() > 160 {
        line = format!("{}…", line.chars().take(159).collect::<String>().trim_end());
    }
    Some(line)
}

/// C# XML documentation → Markdown.
fn xml_doc(xml: &str) -> Option<String> {
    let inline = |text: &str| -> String {
        let see = regex::Regex::new(r#"<(?:see|seealso)\s+(?:cref|langword|href)="(?:[A-Z]:)?([^"]+)"\s*/>"#).expect("regex");
        let paramref = regex::Regex::new(r#"<(?:paramref|typeparamref)\s+name="([^"]+)"\s*/>"#).expect("regex");
        let code = regex::Regex::new(r"<c>(.*?)</c>").expect("regex");
        let tags = regex::Regex::new(r"</?[a-zA-Z][^>]*>").expect("regex");
        let text = see.replace_all(text, "`$1`");
        let text = paramref.replace_all(&text, "`$1`");
        let text = code.replace_all(&text, "`$1`");
        let text = tags.replace_all(&text, "");
        text.split_whitespace().collect::<Vec<_>>().join(" ").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
    };
    let element = |name: &str| -> Option<String> {
        let start = xml.find(&format!("<{name}>"))? + name.len() + 2;
        let end = xml[start..].find(&format!("</{name}>"))? + start;
        Some(xml[start..end].to_string())
    };
    let mut out = String::new();
    if let Some(summary) = element("summary") {
        out.push_str(&inline(&summary));
    }
    let params = regex::Regex::new(r#"(?s)<(param|typeparam)\s+name="([^"]+)"\s*>(.*?)</(?:param|typeparam)>"#).expect("regex");
    let mut first = true;
    for capture in params.captures_iter(xml) {
        if first {
            out.push_str("\n\n**Parameters**\n");
            first = false;
        }
        out.push_str(&format!("- `{}` — {}\n", &capture[2], inline(&capture[3])));
    }
    if let Some(returns) = element("returns") {
        out.push_str(&format!("\n**Returns** {}\n", inline(&returns)));
    }
    let exceptions = regex::Regex::new(r#"(?s)<exception\s+cref="(?:[A-Z]:)?([^"]+)"\s*>(.*?)</exception>"#).expect("regex");
    for capture in exceptions.captures_iter(xml) {
        out.push_str(&format!("\n**Throws** `{}` {}\n", &capture[1], inline(&capture[2])));
    }
    if let Some(remarks) = element("remarks") {
        out.push_str(&format!("\n{}\n", inline(&remarks)));
    }
    if let Some(example) = element("example") {
        let code = regex::Regex::new(r"(?s)<code>(.*?)</code>").expect("regex");
        match code.captures(&example) {
            Some(capture) => out.push_str(&format!("\n```csharp\n{}\n```\n", capture[1].trim())),
            None => out.push_str(&format!("\n{}\n", inline(&example))),
        }
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// JSDoc / Doxygen tags (@param, @returns, \brief…) → Markdown.
fn tagged_comment(text: &str) -> Option<String> {
    let mut description = Vec::new();
    let mut params = Vec::new();
    let mut extra = Vec::new();
    let mut example: Option<Vec<String>> = None;
    for line in text.lines() {
        let t = line.trim();
        let tag = t.strip_prefix('@').or_else(|| t.strip_prefix('\\'));
        let Some(tag) = tag else {
            match &mut example {
                Some(lines) => lines.push(line.to_string()),
                None => description.push(t.to_string()),
            }
            continue;
        };
        let (name, rest) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let rest = rest.trim();
        match name {
            "param" | "arg" | "argument" | "tparam" => {
                let rest = rest.trim_start_matches(|c| c == '{').to_string();
                let (typ, rest) = if tag.contains('{') { rest.split_once('}').map(|(t, r)| (Some(t.to_string()), r.trim().to_string())).unwrap_or((None, rest)) } else { (None, rest) };
                let (param, desc) = rest.split_once(char::is_whitespace).unwrap_or((rest.as_str(), ""));
                let desc = desc.trim().trim_start_matches('-').trim();
                params.push(match typ {
                    Some(typ) => format!("- `{param}` ({typ}) — {desc}"),
                    None => format!("- `{param}` — {desc}"),
                });
            }
            "brief" | "summary" | "description" => description.push(rest.to_string()),
            "return" | "returns" | "retval" => extra.push(format!("**Returns** {}", rest.trim_start_matches(|c| c == '{').replace('}', ""))),
            "throws" | "throw" | "exception" => extra.push(format!("**Throws** {rest}")),
            "deprecated" => extra.push(format!("**Deprecated** {rest}")),
            "see" | "sa" => extra.push(format!("See `{rest}`")),
            "example" => example = Some(Vec::new()),
            "since" | "author" | "version" => extra.push(format!("*{name}* {rest}")),
            _ => {}
        }
    }
    let mut out = description.join("\n").trim().to_string();
    if !params.is_empty() {
        out.push_str("\n\n**Parameters**\n");
        out.push_str(&params.join("\n"));
    }
    for line in extra {
        out.push_str(&format!("\n\n{line}"));
    }
    if let Some(lines) = example.filter(|l| l.iter().any(|l| !l.trim().is_empty())) {
        let code = lines.join("\n");
        if code.contains("```") {
            out.push_str(&format!("\n\n{code}"));
        } else {
            out.push_str(&format!("\n\n```\n{}\n```", code.trim()));
        }
    }
    let out = out.trim().to_string();
    (!out.is_empty()).then_some(out)
}

/// The declaration starting at `line` (1-based): up to the body or the end of the statement.
pub fn declaration_text(source: &str, line: usize) -> Option<String> {
    let mut taken: Vec<String> = Vec::new();
    let mut depth = 0i32;
    for l in source.lines().skip(line.checked_sub(1)?).take(8) {
        let mut cut = l.trim_end().to_string();
        let mut done = false;
        for (i, c) in l.char_indices() {
            match c {
                '(' | '[' | '<' if c != '<' || depth > 0 || l[..i].trim_end().ends_with(|c: char| c.is_alphanumeric()) => depth += 1,
                ')' | ']' => depth -= 1,
                '>' if depth > 0 && !l[..i].ends_with('=') && !l[..i].ends_with('-') => depth -= 1,
                '{' if depth <= 0 => {
                    cut = l[..i].trim_end().to_string();
                    done = true;
                    break;
                }
                _ => {}
            }
        }
        let trimmed = cut.trim_end();
        if !done && depth <= 0 && (trimmed.ends_with(';') || trimmed.contains("=>") || trimmed.ends_with(',') || trimmed.contains(" = ")) {
            done = true;
        }
        if !(taken.is_empty() && cut.trim().is_empty()) {
            let line = cut.trim_end();
            taken.push(if done { line.trim_end_matches([';', ',']) } else { line }.to_string());
        }
        if done {
            break;
        }
    }
    let indent = taken.first().map(|l| l.len() - l.trim_start().len()).unwrap_or(0);
    let text: Vec<&str> = taken.iter().map(|l| l.get(indent.min(l.len() - l.trim_start().len())..).unwrap_or(l)).collect();
    let text = text.join("\n").trim().to_string();
    (!text.is_empty()).then_some(text)
}

pub fn kind_label(kind: SymbolKind) -> &'static str {
    match kind {
        SymbolKind::Class => "class",
        SymbolKind::Struct => "struct",
        SymbolKind::Interface => "interface",
        SymbolKind::Enum => "enum",
        SymbolKind::Record => "record",
        SymbolKind::Delegate => "delegate",
        SymbolKind::Method => "method",
        SymbolKind::Property => "property",
        SymbolKind::Field => "field",
        SymbolKind::Event => "event",
        SymbolKind::EnumMember => "enum member",
        SymbolKind::Constructor => "constructor",
        SymbolKind::Function => "function",
        SymbolKind::Module => "module",
        SymbolKind::Constant => "constant",
        SymbolKind::TypeAlias => "type",
        SymbolKind::Heading => "heading",
    }
}

/// "Smart documentation": a declaration found in the code, with its doc comment.
pub fn symbol_card(symbol: &Symbol, source: &str, path: PathBuf, language: Language) -> DocCard {
    let subtitle = if symbol.container.is_empty() { kind_label(symbol.kind).to_string() } else { format!("{} · {}", kind_label(symbol.kind), symbol.container) };
    let mut card = DocCard::new(CardKind::Symbol(symbol.kind), symbol.name.clone(), subtitle, "From the code");
    card.signature = declaration_text(source, symbol.line).map(|text| Code::new(&text, language));
    if let Some(comment) = doc_comment(source, symbol.line, language) {
        card.body = parse_markdown(&comment, language);
    }
    card.location = Some((path, symbol.line));
    card
}

// ----------------------------------------------------------------------- keywords

/// The built-in reference card of a keyword or built-in type, when `word` is one.
pub fn keyword_card(language: Language, word: &str) -> Option<DocCard> {
    let table: &[(&str, &str, &str)] = match language {
        Language::CSharp => super::keywords::CSHARP,
        Language::Rust => super::keywords::RUST,
        Language::Go => super::keywords::GO,
        Language::JavaScript | Language::TypeScript | Language::Tsx => super::keywords::SCRIPT,
        Language::C | Language::Cpp => super::keywords::CPP,
        Language::Python => super::keywords::PYTHON,
        _ => return None,
    };
    let &(_, description, example) = table.iter().find(|(k, _, _)| *k == word)?;
    if matches!(language, Language::JavaScript) && super::keywords::TYPESCRIPT_ONLY.contains(&word) {
        return None;
    }
    let mut card = DocCard::new(CardKind::Keyword, word, format!("keyword · {}", language.label()), "Keyword reference");
    card.body = parse_markdown(description, language);
    if !example.is_empty() {
        card.example = Some(Code::new(example, language));
    }
    card.link = Some(keyword_link(language, word));
    Some(card)
}

fn keyword_link(language: Language, word: &str) -> String {
    match language {
        Language::CSharp => {
            let builtin = ["bool", "byte", "sbyte", "char", "decimal", "double", "float", "int", "uint", "long", "ulong", "short", "ushort", "nint", "nuint"];
            let integral = ["byte", "sbyte", "int", "uint", "long", "ulong", "short", "ushort", "nint", "nuint"];
            if integral.contains(&word) {
                "https://learn.microsoft.com/dotnet/csharp/language-reference/builtin-types/integral-numeric-types".into()
            } else if builtin.contains(&word) {
                format!("https://learn.microsoft.com/dotnet/csharp/language-reference/builtin-types/{}", if ["float", "double", "decimal"].contains(&word) { "floating-point-numeric-types" } else { word })
            } else {
                format!("https://learn.microsoft.com/dotnet/csharp/language-reference/keywords/{word}")
            }
        }
        Language::Rust => format!("https://doc.rust-lang.org/std/keyword.{word}.html"),
        Language::Python => "https://docs.python.org/3/reference/compound_stmts.html".into(),
        Language::Go => "https://go.dev/ref/spec".into(),
        Language::TypeScript | Language::Tsx if super::keywords::TYPESCRIPT_ONLY.contains(&word) => "https://www.typescriptlang.org/docs/handbook/2/everyday-types.html".into(),
        Language::JavaScript | Language::TypeScript | Language::Tsx => format!("https://developer.mozilla.org/en-US/search?q={word}"),
        _ => format!("https://en.cppreference.com/w/cpp/keyword/{word}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folded_doc_comments_show_their_summary() {
        let lines = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(folded_summary(&lines(&["    /// <summary>", "    /// Adds two numbers and returns", "    /// their <see cref=\"T:System.Int32\"/> sum.", "    /// </summary>", "    /// <param name=\"a\">First.</param>"])).as_deref(), Some("Adds two numbers and returns their Int32 sum."));
        assert_eq!(folded_summary(&lines(&["/// <summary>Uses <paramref name=\"value\"/> and <c>null</c>.</summary>"])).as_deref(), Some("Uses value and null."));
        assert_eq!(folded_summary(&lines(&["/// Returns the parsed value.", "/// More details."])).as_deref(), Some("Returns the parsed value. More details."));
        assert_eq!(folded_summary(&lines(&["/// <param name=\"a\">x</param>"])), None, "no summary");
        assert_eq!(folded_summary(&lines(&["// plain comment", "// more"])), None);
        assert_eq!(folded_summary(&lines(&["//// banner"])), None);
        assert_eq!(folded_summary(&lines(&["/// <summary>", "/// </summary>"])), None);
    }

    #[test]
    fn markdown_blocks_and_inlines() {
        let blocks = parse_markdown("Adds **two** numbers, see `Math.Add` and [docs](https://x.y).\n\n- first *item*\n- second\n\n```rust\nfn add(a: i32) -> i32\n```\n---\n# Notes", Language::CSharp);
        assert_eq!(blocks.len(), 6);
        let Block::Paragraph(inline) = &blocks[0] else { panic!() };
        assert_eq!(inline.iter().map(|(t, s)| (t.as_str(), *s)).collect::<Vec<_>>(), [("Adds ", Style::Plain), ("two", Style::Strong), (" numbers, see ", Style::Plain), ("Math.Add", Style::Code), (" and ", Style::Plain), ("docs", Style::Link), (".", Style::Plain)]);
        assert!(matches!(&blocks[1], Block::Bullet(i) if i[1] == ("item".to_string(), Style::Emphasis)));
        let Block::Code(code) = &blocks[3] else { panic!() };
        assert_eq!((code.language, code.text.as_str()), (Language::Rust, "fn add(a: i32) -> i32"));
        assert!(code.spans.iter().any(|(_, t)| *t == Token::Keyword));
        assert_eq!(blocks[4], Block::Rule);
        assert_eq!(blocks[5], Block::Heading("Notes".into()));
        // snake_case words are not emphasis.
        assert_eq!(parse_inline("call my_func_name now"), [("call my_func_name now".to_string(), Style::Plain)]);
    }

    #[test]
    fn server_answers_become_cards() {
        // rust-analyzer: module path, signature, separator, docs.
        let card = card_from_server("```rust\nrusty::Inventory\n```\n\n```rust\npub fn total(&self) -> u32\n```\n\n---\n\nSum of the items.", Language::Rust, "rust-analyzer").unwrap();
        assert_eq!((card.title.as_str(), card.subtitle.as_str(), card.kind), ("total", "rusty::Inventory", CardKind::Symbol(SymbolKind::Method)));
        assert_eq!(card.signature.unwrap().text, "pub fn total(&self) -> u32");
        assert_eq!(card.body.len(), 1);
        // gopls: the trailing pkg.go.dev link becomes the card's link.
        let card = card_from_server("```go\nfunc fmt.Println(a ...any) (n int, err error)\n```\n\nPrintln formats using the default formats.\n\n[`fmt.Println` on pkg.go.dev](https://pkg.go.dev/fmt#Println)", Language::Go, "gopls").unwrap();
        assert_eq!((card.title.as_str(), card.link.as_deref()), ("Println", Some("https://pkg.go.dev/fmt#Println")));
        assert_eq!(card.body.len(), 1);
        // Roslyn.
        let card = card_from_server("```csharp\nclass System.Console\n```\n  \nRepresents the standard input, output, and error streams.", Language::CSharp, "Roslyn").unwrap();
        assert_eq!((card.title.as_str(), card.kind), ("Console", CardKind::Symbol(SymbolKind::Class)));
        assert!(card_from_server("  ", Language::CSharp, "x").is_none());
    }

    #[test]
    fn doc_comments_of_every_style() {
        let cs = "/// <summary>Adds <paramref name=\"a\"/> to <see cref=\"T:System.Int32\"/>.</summary>\n/// <param name=\"a\">The first value.</param>\n/// <returns>The sum.</returns>\n[Pure]\npublic int Add(int a, int b) => a + b;";
        let doc = doc_comment(cs, 5, Language::CSharp).unwrap();
        assert_eq!(doc, "Adds `a` to `System.Int32`.\n\n**Parameters**\n- `a` — The first value.\n\n**Returns** The sum.");
        assert_eq!(declaration_text(cs, 5).unwrap(), "public int Add(int a, int b) => a + b");

        let ts = "/**\n * Finds a user.\n * @param {number} id - The identifier.\n * @returns The user, if any.\n */\nfind(id: number): User | undefined {\n  return x;\n}";
        assert_eq!(doc_comment(ts, 6, Language::TypeScript).unwrap(), "Finds a user.\n\n**Parameters**\n- `id` (number) — The identifier.\n\n**Returns** The user, if any.");
        assert_eq!(declaration_text(ts, 6).unwrap(), "find(id: number): User | undefined");

        let rust = "    /// Sum of the items.\n    ///\n    /// Empty inventories return `0`.\n    #[inline]\n    pub fn total(&self) -> u32 {";
        assert_eq!(doc_comment(rust, 5, Language::Rust).unwrap(), "Sum of the items.\n\nEmpty inventories return `0`.");
        assert_eq!(declaration_text(rust, 5).unwrap(), "pub fn total(&self) -> u32");

        let go = "// Hello greets.\nfunc (g Greeter) Hello() string {";
        assert_eq!(doc_comment(go, 2, Language::Go).unwrap(), "Hello greets.");
        let cpp = "/// \\brief Adds a point.\n/// \\param p The point.\nvoid add(Point p) { points.push_back(p); }";
        assert_eq!(doc_comment(cpp, 3, Language::Cpp).unwrap(), "Adds a point.\n\n**Parameters**\n- `p` — The point.");
        assert!(doc_comment("int x;\nint y;", 2, Language::C).is_none());
        // Multi-line signature stops at the body.
        assert_eq!(declaration_text("public Task<int> Run(\n    int a,\n    int b)\n{", 1).unwrap(), "public Task<int> Run(\n    int a,\n    int b)");
    }

    #[test]
    fn keywords_have_reference_cards() {
        for (language, word) in [(Language::CSharp, "async"), (Language::CSharp, "int"), (Language::Rust, "impl"), (Language::Go, "defer"), (Language::TypeScript, "keyof"), (Language::JavaScript, "const"), (Language::Cpp, "constexpr")] {
            let card = keyword_card(language, word).unwrap_or_else(|| panic!("{word}"));
            assert_eq!(card.kind, CardKind::Keyword);
            assert!(!card.body.is_empty() && card.link.is_some(), "{word}");
        }
        assert!(keyword_card(Language::JavaScript, "keyof").is_none());
        assert!(keyword_card(Language::CSharp, "Inventory").is_none());
        // Every keyword the highlighter knows has an entry (C#).
        let missing: Vec<&str> = Language::CSharp.keywords().iter().copied().filter(|k| keyword_card(Language::CSharp, k).is_none()).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }
}
