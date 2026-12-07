//! Syntax highlighting and symbol extraction with tree-sitter.
//!
//! Parsing is incremental (edits are fed to the previous tree) and highlighting is only
//! computed for the byte range that is on screen, so cost is independent of file size.

use ropey::Rope;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use tree_sitter::{InputEdit, Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    CSharp,
    /// F# and Visual Basic .NET, coloured by lexers (`core::fsharp`, `core::langs`).
    FSharp,
    VisualBasic,
    Json,
    Xml,
    Yaml,
    Toml,
    Rust,
    Go,
    JavaScript,
    TypeScript,
    Tsx,
    C,
    Cpp,
    Python,
    Sql,
    Html,
    /// Razor components and views (.razor, .cshtml): markup and C# (`core::razor`).
    Razor,
    Css,
    /// Vue (and Svelte) single-file components: markup, `<script>` and `<style>`.
    Vue,
    /// Protocol Buffers (.proto), coloured by a lexer.
    Proto,
    /// HTTP request files (.http, .rest), coloured by a lexer.
    Http,
    /// Dockerfiles and GDScript (Godot), coloured by lexers (`core::langs`).
    Dockerfile,
    GdScript,
    /// Markdown (CommonMark and GitHub's extensions), coloured by `core::markdown`.
    Markdown,
    Plain,
}

impl Language {
    pub fn from_path(path: &Path) -> Self {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
        match name.as_str() {
            "cargo.lock" | "pipfile" | "poetry.lock" => return Self::Toml,
            ".babelrc" | ".eslintrc" | ".prettierrc" | "tsconfig.json" | "jsconfig.json" => return Self::Json,
            ".clang-format" | ".clang-tidy" | ".clangd" => return Self::Yaml,
            "dockerfile" | "containerfile" => return Self::Dockerfile,
            name if name.starts_with("dockerfile.") || name.ends_with(".dockerfile") => return Self::Dockerfile,
            _ => {}
        }
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        match extension.as_str() {
            "cs" | "csx" => Self::CSharp,
            "fs" | "fsi" | "fsx" | "fsscript" => Self::FSharp,
            "vb" => Self::VisualBasic,
            "json" | "jsonc" | "json5" | "code-workspace" => Self::Json,
            "xml" | "csproj" | "fsproj" | "vbproj" | "vcxproj" | "props" | "targets" | "xaml" | "axaml" | "resx" | "config" | "slnx"
            | "manifest" | "nuspec" | "svg" | "plist" | "appxmanifest" => Self::Xml,
            "yaml" | "yml" => Self::Yaml,
            "toml" => Self::Toml,
            "rs" => Self::Rust,
            "go" => Self::Go,
            "js" | "mjs" | "cjs" | "jsx" => Self::JavaScript,
            "ts" | "mts" | "cts" => Self::TypeScript,
            "tsx" => Self::Tsx,
            "c" => Self::C,
            // Shaders (Unity, HLSL, GLSL) read well with the C++ grammar.
            "cpp" | "cc" | "cxx" | "c++" | "h" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "inl" | "ixx" | "cppm" | "tpp" | "shader" | "cginc" | "hlsl" | "hlsli" | "glsl" | "compute" => Self::Cpp,
            "py" | "pyw" | "pyi" => Self::Python,
            "sql" | "ddl" | "dml" | "psql" | "pgsql" => Self::Sql,
            "html" | "htm" | "xhtml" | "shtml" => Self::Html,
            "cshtml" | "razor" => Self::Razor,
            "css" | "scss" | "less" | "pcss" | "postcss" => Self::Css,
            "vue" | "svelte" => Self::Vue,
            "proto" => Self::Proto,
            "http" | "rest" => Self::Http,
            "gd" => Self::GdScript,
            "md" | "markdown" | "mdown" | "mkd" | "mkdn" | "mdx" => Self::Markdown,
            // Godot scenes and resources are INI-like.
            "tscn" | "tres" | "godot" => Self::Toml,
            _ => Self::Plain,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CSharp => "C#",
            Self::FSharp => "F#",
            Self::VisualBasic => "Visual Basic",
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
            Self::Rust => "Rust",
            Self::Go => "Go",
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Tsx => "TSX",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Python => "Python",
            Self::Sql => "SQL",
            Self::Html => "HTML",
            Self::Razor => "Razor",
            Self::Css => "CSS",
            Self::Vue => "Vue",
            Self::Proto => "Protocol Buffers",
            Self::Http => "HTTP",
            Self::Dockerfile => "Dockerfile",
            Self::GdScript => "GDScript",
            Self::Markdown => "Markdown",
            Self::Plain => "Plain text",
        }
    }

    pub fn line_comment(self) -> Option<&'static str> {
        match self {
            Self::CSharp | Self::FSharp | Self::Json | Self::Rust | Self::Go | Self::JavaScript | Self::TypeScript | Self::Tsx | Self::C | Self::Cpp | Self::Proto => Some("//"),
            Self::Yaml | Self::Toml | Self::Python | Self::Http | Self::Dockerfile | Self::GdScript => Some("#"),
            Self::VisualBasic => Some("'"),
            Self::Sql => Some("--"),
            // Block comments only (`<!-- -->`, `/* */`, `@* *@`).
            Self::Xml | Self::Html | Self::Razor | Self::Css | Self::Vue | Self::Markdown | Self::Plain => None,
        }
    }

    /// Coloured by a lexer of NextIDE's rather than a tree-sitter grammar.
    pub fn is_lexed(self) -> bool {
        matches!(self, Self::Sql | Self::Proto | Self::Http | Self::Razor | Self::FSharp | Self::VisualBasic | Self::Dockerfile | Self::GdScript | Self::Markdown)
    }

    /// Data formats: no declarations, but syntax errors are worth reporting without a server.
    pub fn is_data(self) -> bool {
        matches!(self, Self::Json | Self::Yaml | Self::Toml)
    }

    /// Keywords offered by the local (server-less) completion.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            Self::CSharp => &[
                "abstract", "as", "async", "await", "base", "bool", "break", "byte", "case", "catch", "char", "checked", "class", "const",
                "continue", "decimal", "default", "delegate", "do", "double", "else", "enum", "event", "explicit", "extern", "false",
                "finally", "fixed", "float", "for", "foreach", "get", "goto", "if", "implicit", "in", "init", "int", "interface",
                "internal", "is", "lock", "long", "namespace", "new", "null", "nameof", "object", "operator", "out", "override",
                "params", "partial", "private", "protected", "public", "readonly", "record", "ref", "required", "return", "sbyte",
                "sealed", "set", "short", "sizeof", "stackalloc", "static", "string", "struct", "switch", "this", "throw", "true",
                "try", "typeof", "uint", "ulong", "unchecked", "unsafe", "ushort", "using", "var", "virtual", "void", "volatile",
                "when", "where", "while", "with", "yield",
            ],
            Self::Rust => &[
                "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern", "false", "fn", "for",
                "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return", "self", "Self", "static",
                "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "Option", "Some", "None", "Result",
                "Ok", "Err", "String", "Vec", "Box", "println!", "format!", "vec!", "assert_eq!", "bool", "u8", "u16", "u32", "u64",
                "usize", "i32", "i64", "isize", "f32", "f64", "str", "char",
            ],
            Self::Go => &[
                "break", "case", "chan", "const", "continue", "default", "defer", "else", "fallthrough", "for", "func", "go", "goto",
                "if", "import", "interface", "map", "package", "range", "return", "select", "struct", "switch", "type", "var", "nil",
                "true", "false", "error", "string", "int", "int64", "float64", "bool", "byte", "rune", "make", "len", "append", "new",
                "panic", "recover",
            ],
            Self::JavaScript | Self::TypeScript | Self::Tsx => &[
                "async", "await", "break", "case", "catch", "class", "const", "continue", "debugger", "default", "delete", "do",
                "else", "export", "extends", "false", "finally", "for", "from", "function", "if", "import", "in", "instanceof", "let",
                "new", "null", "of", "return", "static", "super", "switch", "this", "throw", "true", "try", "typeof", "undefined",
                "var", "void", "while", "yield", "console", "interface", "type", "enum", "implements", "readonly", "private",
                "protected", "public", "abstract", "string", "number", "boolean", "any", "unknown", "never", "keyof",
            ],
            Self::C | Self::Cpp => &[
                "auto", "bool", "break", "case", "catch", "char", "class", "const", "constexpr", "continue", "default", "delete",
                "do", "double", "else", "enum", "explicit", "extern", "false", "float", "for", "friend", "goto", "if", "include",
                "inline", "int", "long", "namespace", "new", "noexcept", "nullptr", "operator", "override", "private", "protected",
                "public", "return", "short", "signed", "sizeof", "static", "static_cast", "struct", "switch", "template", "this",
                "throw", "true", "try", "typedef", "typename", "union", "unsigned", "using", "virtual", "void", "volatile", "while",
                "std", "string", "vector", "size_t",
            ],
            Self::Python => &[
                "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else",
                "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal", "not", "or", "pass", "raise",
                "return", "try", "while", "with", "yield", "match", "case", "self", "cls", "print", "len", "range", "enumerate", "zip", "list",
                "dict", "set", "tuple", "str", "int", "float", "bool", "bytes", "isinstance", "super", "open", "sorted", "__init__", "__name__",
            ],
            Self::Sql => SQL_KEYWORDS,
            Self::Yaml => &["true", "false", "null"],
            Self::Toml => &["true", "false"],
            Self::Css => &[
                "display", "flex", "grid", "block", "inline", "none", "position", "relative", "absolute", "fixed", "sticky", "margin",
                "padding", "border", "width", "height", "color", "background", "font", "font-size", "font-weight", "justify-content",
                "align-items", "gap", "transition", "transform", "opacity", "z-index", "overflow", "important", "inherit", "auto",
            ],
            Self::Vue => &["template", "script", "style", "setup", "scoped", "props", "emit", "ref", "reactive", "computed", "watch", "defineProps", "defineEmits", "onMounted", "v-if", "v-else", "v-for", "v-model", "v-bind", "v-on", "v-show", "v-slot"],
            Self::Proto => super::proto::KEYWORDS,
            Self::Http => &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "GRPC", "Content-Type", "Accept", "Authorization", "application/json"],
            Self::FSharp => super::fsharp::KEYWORDS,
            Self::VisualBasic => super::langs::VB_KEYWORDS,
            Self::Razor => super::razor::DIRECTIVES,
            Self::Dockerfile => super::langs::DOCKERFILE_KEYWORDS,
            Self::GdScript => super::langs::GDSCRIPT_KEYWORDS,
            Self::Json | Self::Xml | Self::Html | Self::Markdown | Self::Plain => &[],
        }
    }
}

/// Highlight classes the theme assigns colours to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Token {
    Keyword,
    Type,
    Function,
    String,
    Number,
    Comment,
    Constant,
    Property,
    Parameter,
    Variable,
    Operator,
    Punctuation,
    Attribute,
    Tag,
    Namespace,
    // Told apart by the language server's semantic tokens (`core::semantic`).
    Struct,
    Interface,
    Enum,
    TypeParameter,
    Field,
    Event,
    ExtensionMethod,
}

fn token_for_capture(name: &str) -> Option<Token> {
    let head = name.split('.').next().unwrap_or(name);
    Some(match (head, name) {
        (_, "type.builtin") | (_, "constant.builtin") | (_, "variable.builtin") => Token::Keyword,
        (_, "variable.parameter") => Token::Parameter,
        (_, "string.special.key") => Token::Property,
        ("keyword", _) | ("include", _) | ("conditional", _) | ("repeat", _) | ("exception", _) => Token::Keyword,
        ("type", _) => Token::Type,
        ("function", _) | ("method", _) | ("constructor", _) => Token::Function,
        ("string", _) | ("character", _) => Token::String,
        ("number", _) | ("float", _) | ("boolean", _) => Token::Number,
        ("comment", _) => Token::Comment,
        ("constant", _) | ("label", _) => Token::Constant,
        ("property", _) | ("field", _) => Token::Property,
        ("parameter", _) => Token::Parameter,
        ("variable", _) => Token::Variable,
        ("operator", _) => Token::Operator,
        ("punctuation", _) => Token::Punctuation,
        ("attribute", _) => Token::Attribute,
        ("tag", _) => Token::Tag,
        ("module", _) | ("namespace", _) => Token::Namespace,
        _ => return None,
    })
}

/// Additions to the stock C# query: calls, member access, attributes, object creation.
const CSHARP_EXTRA: &str = r#"
(invocation_expression function: (identifier) @function)
(invocation_expression function: (member_access_expression name: (identifier) @function))
(invocation_expression function: (generic_name (identifier) @function))
(invocation_expression function: (member_access_expression name: (generic_name (identifier) @function)))
(object_creation_expression type: (identifier) @type)
(attribute name: (identifier) @attribute)
(parameter name: (identifier) @variable.parameter)
(property_declaration name: (identifier) @property)
"#;

/// Additions to the stock Python query: definitions, parameters, decorators, `self`.
const PYTHON_EXTRA: &str = r#"
(function_definition name: (identifier) @function)
(class_definition name: (identifier) @type)
(parameters (identifier) @variable.parameter)
(default_parameter name: (identifier) @variable.parameter)
(typed_parameter (identifier) @variable.parameter)
(typed_default_parameter name: (identifier) @variable.parameter)
(decorator (identifier) @attribute)
(decorator (attribute attribute: (identifier) @attribute))
((identifier) @variable.builtin (#match? @variable.builtin "^(self|cls)$"))
(type (identifier) @type)
"#;

/// HTML: entities, and the stock query.
const HTML_EXTRA: &str = r#"
(entity) @constant
(doctype) @keyword
"#;

/// Vue (and Svelte) markup: directives (`v-if`, `@click`, `:value`, `#default`) as keywords.
const VUE_EXTRA: &str = r#"
((attribute_name) @keyword (#match? @keyword "^(v-|@|:|#)"))
"#;

/// CSS: class and id selectors like types, properties as properties, variables.
const CSS_EXTRA: &str = r#"
(class_selector (class_name) @type)
(id_selector (id_name) @constant)
(declaration (property_name) @property)
"#;

/// The stock XML query only covers DTDs; this one colours elements and attributes.
const XML_QUERY: &str = r#"
(STag (Name) @tag)
(ETag (Name) @tag)
(EmptyElemTag (Name) @tag)
(Attribute (Name) @property)
(AttValue) @string
(Comment) @comment
(CDSect) @string
(EntityRef) @constant
(CharRef) @constant
(XMLDecl) @keyword
(PI) @comment
"#;

struct Grammar {
    language: tree_sitter::Language,
    query: Query,
    tokens: Vec<Option<Token>>,
}

fn grammar(language: Language) -> Option<&'static Grammar> {
    fn build(language: tree_sitter::Language, sources: &[String]) -> Option<Grammar> {
        // Try the richest query first; fall back if the grammar rejects a pattern.
        let query = sources.iter().find_map(|source| Query::new(&language, source).ok())?;
        let tokens = query.capture_names().iter().map(|name| token_for_capture(name)).collect();
        Some(Grammar { language, query, tokens })
    }

    fn load(language: Language) -> Option<Grammar> {
        let join = |parts: &[&str]| parts.join("\n");
        match language {
            Language::CSharp => {
                let base = tree_sitter_c_sharp::HIGHLIGHTS_QUERY;
                build(tree_sitter_c_sharp::LANGUAGE.into(), &[format!("{base}\n{CSHARP_EXTRA}"), base.to_string()])
            }
            Language::Json => build(tree_sitter_json::LANGUAGE.into(), &[tree_sitter_json::HIGHLIGHTS_QUERY.to_string()]),
            Language::Xml => build(tree_sitter_xml::LANGUAGE_XML.into(), &[XML_QUERY.to_string(), tree_sitter_xml::XML_HIGHLIGHT_QUERY.to_string()]),
            Language::Yaml => build(tree_sitter_yaml::LANGUAGE.into(), &[tree_sitter_yaml::HIGHLIGHTS_QUERY.to_string()]),
            Language::Toml => build(tree_sitter_toml_ng::LANGUAGE.into(), &[tree_sitter_toml_ng::HIGHLIGHTS_QUERY.to_string()]),
            Language::Rust => build(tree_sitter_rust::LANGUAGE.into(), &[tree_sitter_rust::HIGHLIGHTS_QUERY.to_string()]),
            Language::Go => build(tree_sitter_go::LANGUAGE.into(), &[tree_sitter_go::HIGHLIGHTS_QUERY.to_string()]),
            Language::JavaScript => build(
                tree_sitter_javascript::LANGUAGE.into(),
                &[join(&[tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_javascript::JSX_HIGHLIGHT_QUERY]), tree_sitter_javascript::HIGHLIGHT_QUERY.to_string()],
            ),
            // The TypeScript queries only add to the JavaScript ones.
            Language::TypeScript => build(
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
                &[join(&[tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY]), tree_sitter_typescript::HIGHLIGHTS_QUERY.to_string()],
            ),
            Language::Tsx => build(
                tree_sitter_typescript::LANGUAGE_TSX.into(),
                &[
                    join(&[tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_javascript::JSX_HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY]),
                    join(&[tree_sitter_javascript::HIGHLIGHT_QUERY, tree_sitter_typescript::HIGHLIGHTS_QUERY]),
                ],
            ),
            Language::C => build(tree_sitter_c::LANGUAGE.into(), &[tree_sitter_c::HIGHLIGHT_QUERY.to_string()]),
            // Likewise the C++ query extends the C one.
            Language::Cpp => build(
                tree_sitter_cpp::LANGUAGE.into(),
                &[join(&[tree_sitter_c::HIGHLIGHT_QUERY, tree_sitter_cpp::HIGHLIGHT_QUERY]), tree_sitter_cpp::HIGHLIGHT_QUERY.to_string()],
            ),
            Language::Python => build(tree_sitter_python::LANGUAGE.into(), &[format!("{}\n{PYTHON_EXTRA}", tree_sitter_python::HIGHLIGHTS_QUERY), tree_sitter_python::HIGHLIGHTS_QUERY.to_string()]),
            Language::Html => build(tree_sitter_html::LANGUAGE.into(), &[format!("{}\n{HTML_EXTRA}", tree_sitter_html::HIGHLIGHTS_QUERY), tree_sitter_html::HIGHLIGHTS_QUERY.to_string()]),
            Language::Vue => build(
                tree_sitter_html::LANGUAGE.into(),
                &[format!("{}\n{HTML_EXTRA}\n{VUE_EXTRA}", tree_sitter_html::HIGHLIGHTS_QUERY), tree_sitter_html::HIGHLIGHTS_QUERY.to_string()],
            ),
            Language::Css => build(tree_sitter_css::LANGUAGE.into(), &[format!("{}\n{CSS_EXTRA}", tree_sitter_css::HIGHLIGHTS_QUERY), tree_sitter_css::HIGHLIGHTS_QUERY.to_string()]),
            Language::Sql | Language::Proto | Language::Http | Language::Plain => None,
            Language::Razor | Language::FSharp | Language::VisualBasic | Language::Dockerfile | Language::GdScript | Language::Markdown => None,
        }
    }

    const ALL: [Language; 16] = [
        Language::CSharp,
        Language::Json,
        Language::Xml,
        Language::Yaml,
        Language::Toml,
        Language::Rust,
        Language::Go,
        Language::JavaScript,
        Language::TypeScript,
        Language::Tsx,
        Language::C,
        Language::Cpp,
        Language::Python,
        Language::Html,
        Language::Css,
        Language::Vue,
    ];
    // Queries are compiled lazily, one language at a time, the first time it is needed.
    static CELLS: [OnceLock<Option<Grammar>>; 16] = [const { OnceLock::new() }; 16];
    let slot = ALL.iter().position(|l| *l == language)?;
    CELLS[slot].get_or_init(|| load(language)).as_ref()
}

/// Incremental parse state of one open document.
pub struct Syntax {
    pub language: Language,
    /// None for the languages coloured by a lexer (SQL).
    grammar: Option<&'static Grammar>,
    parser: Parser,
    tree: Option<Tree>,
}

fn parse_rope(parser: &mut Parser, rope: &Rope, old: Option<&Tree>) -> Option<Tree> {
    let length = rope.len_bytes();
    parser.parse_with_options(
        &mut |byte, _| {
            if byte >= length {
                return "";
            }
            let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
            &chunk[byte - chunk_start..]
        },
        old,
        None,
    )
}

impl Syntax {
    pub fn new(language: Language) -> Option<Self> {
        if language.is_lexed() {
            return Some(Self { language, grammar: None, parser: Parser::new(), tree: None });
        }
        let grammar = grammar(language)?;
        let mut parser = Parser::new();
        parser.set_language(&grammar.language).ok()?;
        Some(Self { language, grammar: Some(grammar), parser, tree: None })
    }

    /// Tells the tree about an edit; call before `reparse`.
    pub fn edit(&mut self, edit: &InputEdit) {
        if let Some(tree) = &mut self.tree {
            tree.edit(edit);
        }
    }

    /// Re-parses, reusing every subtree that the recorded edits did not touch.
    pub fn reparse(&mut self, rope: &Rope) {
        if self.grammar.is_some() {
            self.tree = parse_rope(&mut self.parser, rope, self.tree.as_ref());
        }
    }

    /// The current tree (None for the languages coloured by a lexer).
    pub fn tree(&self) -> Option<&Tree> {
        self.tree.as_ref()
    }

    pub fn has_tree(&self) -> bool {
        self.tree.is_some() || self.grammar.is_none()
    }

    /// Highlight spans intersecting `bytes`, sorted by start, non-overlapping.
    pub fn highlights(&self, rope: &Rope, bytes: Range<usize>) -> Vec<(Range<usize>, Token)> {
        let Some(grammar) = self.grammar else { return lexed_highlights(self.language, rope, bytes) };
        let Some(tree) = &self.tree else { return vec![] };
        let mut cursor = QueryCursor::new();
        cursor.set_byte_range(bytes.clone());
        let provider = |node: Node| {
            let range = node.byte_range();
            let end = range.end.min(rope.len_bytes());
            rope.byte_slice(range.start.min(end)..end).chunks().map(|chunk: &str| chunk.as_bytes())
        };
        let mut captures = cursor.captures(&grammar.query, tree.root_node(), provider);

        // Later patterns are more specific than earlier ones: they override on the same span.
        let mut spans: Vec<(Range<usize>, Token, usize)> = Vec::new();
        while let Some((matched, index)) = StreamingIterator::next(&mut captures) {
            let capture = matched.captures()[*index];
            let Some(token) = grammar.tokens[capture.index as usize] else { continue };
            let range = capture.node.byte_range();
            if range.end <= bytes.start || range.start >= bytes.end || range.is_empty() {
                continue;
            }
            spans.push((range, token, matched.pattern_index));
        }
        let window = bytes.start.min(rope.len_bytes())..bytes.end.min(rope.len_bytes());
        let mut flat = flatten(spans, window.clone());
        // XAML: the markup extensions inside attribute values (`{Binding Name}`).
        if self.language == Language::Xml && super::xaml::looks_like_xaml(&rope.slice(..rope.len_chars().min(4096)).to_string()) {
            flat = super::xaml::overlay(flat, |r: Range<usize>| rope.byte_slice(r.start.min(rope.len_bytes())..r.end.min(rope.len_bytes())).to_string());
        }
        // HTML and Vue: `<script>` and `<style>` coloured in their own language.
        if matches!(self.language, Language::Html | Language::Vue) {
            let text_of = |range: Range<usize>| rope.byte_slice(range.start.min(rope.len_bytes())..range.end.min(rope.len_bytes())).to_string();
            for (region, _, language) in embedded_regions(tree.root_node(), &text_of) {
                if region.end <= window.start || region.start >= window.end || region.is_empty() {
                    continue;
                }
                let Some(mut inner) = Syntax::new(language) else { continue };
                let code = Rope::from_str(&text_of(region.clone()));
                inner.reparse(&code);
                flat.retain(|(range, _)| range.end <= region.start || range.start >= region.end);
                for (range, token) in inner.highlights(&code, 0..code.len_bytes()) {
                    let (start, end) = ((range.start + region.start).max(window.start), (range.end + region.start).min(window.end));
                    if start < end {
                        flat.push((start..end, token));
                    }
                }
            }
            flat.sort_by_key(|(range, _)| range.start);
        }
        flat
    }

    /// The blocks enclosing `line` (namespace, type, member, if/for/…): for each, the row of
    /// its header (the line with its name, past attributes) and its last row. Outermost first.
    pub fn scopes_at(&self, rope: &Rope, line: usize) -> Vec<(usize, usize)> {
        let Some(tree) = &self.tree else { return vec![] };
        if line >= rope.len_lines() {
            return vec![];
        }
        let text: String = rope.line(line).chars().collect();
        let indent = text.len() - text.trim_start().len();
        let point = tree_sitter::Point { row: line, column: indent };
        let Some(mut node) = tree.root_node().descendant_for_point_range(point, point) else { return vec![] };
        let mut scopes: Vec<(usize, usize)> = Vec::new();
        loop {
            if is_scope(node.kind()) {
                let header = node.child_by_field_name("name").map(|n| n.start_position().row).unwrap_or(node.start_position().row);
                let end = node.end_position().row;
                if header < line && end >= line && end > header && !scopes.iter().any(|s| s.0 == header) {
                    scopes.push((header, end));
                }
            }
            match node.parent() {
                Some(parent) => node = parent,
                None => break,
            }
        }
        scopes.reverse();
        scopes
    }

    /// Declarations in the document, in source order.
    pub fn symbols(&self, rope: &Rope) -> Vec<Symbol> {
        if self.language == Language::Xml {
            // XAML: the element tree and the named elements; other XML has no outline.
            let text = rope.to_string();
            return if super::xaml::looks_like_xaml(text.get(..4096).unwrap_or(&text)) { super::xaml::symbols(&text) } else { vec![] };
        }
        if self.language.is_data() {
            return vec![];
        }
        if self.language.is_lexed() {
            return lexed_symbols(self.language, &rope.to_string());
        }
        let Some(tree) = &self.tree else { return vec![] };
        let text = rope.to_string();
        collect_symbols(self.language, tree.root_node(), text.as_bytes())
    }

    /// What follows each symbol's name in a structure view, as in Rider: the parameters of
    /// methods and functions and the type of members (`(string name) : Task<User>`, ` : int`).
    pub fn symbol_details(&self, rope: &Rope, symbols: &[Symbol]) -> Vec<String> {
        match &self.tree {
            Some(tree) if !matches!(self.language, Language::Sql | Language::Proto | Language::Http | Language::Html | Language::Css | Language::Vue) => details_of(tree.root_node(), rope.to_string().as_bytes(), symbols),
            _ => vec![String::new(); symbols.len()],
        }
    }

    /// Syntax errors found by the parser (for data files, which have no language server):
    /// 0-based (line, column, end line, end column, message).
    pub fn syntax_errors(&self, limit: usize) -> Vec<(usize, usize, usize, usize, String)> {
        let Some(tree) = &self.tree else { return vec![] };
        let mut errors = Vec::new();
        collect_errors(tree.root_node(), limit, &mut errors);
        errors
    }
}

/// Resolves overlaps by painting: wider spans first, so inner (more specific) spans win
/// over the ones that contain them, and for identical spans the pattern declared last wins.
/// The window is the visible byte range, so this stays proportional to what is on screen.
fn flatten(mut spans: Vec<(Range<usize>, Token, usize)>, window: Range<usize>) -> Vec<(Range<usize>, Token)> {
    if window.is_empty() {
        return vec![];
    }
    spans.sort_by(|a, b| (b.0.end - b.0.start).cmp(&(a.0.end - a.0.start)).then(a.2.cmp(&b.2)));
    let mut cells: Vec<Option<Token>> = vec![None; window.end - window.start];
    for (range, token, _) in spans {
        let start = range.start.max(window.start) - window.start;
        let end = range.end.min(window.end) - window.start;
        cells[start..end].fill(Some(token));
    }

    let mut result = Vec::new();
    let mut run_start = 0;
    for index in 1..=cells.len() {
        if index == cells.len() || cells[index] != cells[run_start] {
            if let Some(token) = cells[run_start] {
                result.push((window.start + run_start..window.start + index, token));
            }
            run_start = index;
        }
    }
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SymbolKind {
    Class = 1,
    Struct,
    Interface,
    Enum,
    Record,
    Delegate,
    Method,
    Property,
    Field,
    Event,
    EnumMember,
    Constructor,
    Function,
    Module,
    Constant,
    TypeAlias,
    /// A heading of a Markdown file.
    Heading,
}

impl SymbolKind {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Class,
            2 => Self::Struct,
            3 => Self::Interface,
            4 => Self::Enum,
            5 => Self::Record,
            6 => Self::Delegate,
            7 => Self::Method,
            8 => Self::Property,
            9 => Self::Field,
            10 => Self::Event,
            11 => Self::EnumMember,
            13 => Self::Function,
            14 => Self::Module,
            15 => Self::Constant,
            16 => Self::TypeAlias,
            17 => Self::Heading,
            _ => Self::Constructor,
        }
    }

    pub fn is_type(self) -> bool {
        matches!(self, Self::Class | Self::Struct | Self::Interface | Self::Enum | Self::Record | Self::Delegate | Self::TypeAlias)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Class => "class",
            Self::Struct => "struct",
            Self::Interface => "interface",
            Self::Enum => "enum",
            Self::Record => "record",
            Self::Delegate => "delegate",
            Self::Method => "method",
            Self::Property => "property",
            Self::Field => "field",
            Self::Event => "event",
            Self::EnumMember => "enum member",
            Self::Constructor => "constructor",
            Self::Function => "function",
            Self::Module => "module",
            Self::Constant => "constant",
            Self::TypeAlias => "type",
            Self::Heading => "heading",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    /// Enclosing namespace and types, dot separated.
    pub container: String,
    /// 1-based line, 1-based column (in bytes, which equals chars for ASCII identifiers).
    pub line: usize,
    pub column: usize,
    /// Nesting depth among types, for outline indentation.
    pub depth: usize,
}

/// Syntax nodes that open a block worth pinning at the top of the editor ("sticky lines").
fn is_scope(kind: &str) -> bool {
    matches!(
        kind,
        // C#
        "namespace_declaration" | "class_declaration" | "struct_declaration" | "interface_declaration" | "record_declaration"
            | "record_struct_declaration" | "enum_declaration" | "method_declaration" | "constructor_declaration" | "destructor_declaration"
            | "operator_declaration" | "conversion_operator_declaration" | "property_declaration" | "indexer_declaration" | "event_declaration"
            | "accessor_declaration" | "local_function_statement" | "if_statement" | "else_clause" | "for_statement" | "foreach_statement"
            | "while_statement" | "do_statement" | "switch_statement" | "switch_section" | "try_statement" | "catch_clause" | "finally_clause"
            | "using_statement" | "lock_statement"
            // Rust
            | "function_item" | "impl_item" | "trait_item" | "mod_item" | "struct_item" | "enum_item" | "match_expression" | "match_arm"
            | "if_expression" | "for_expression" | "while_expression" | "loop_expression" | "closure_expression"
            // Go, JavaScript / TypeScript, C / C++
            | "function_declaration" | "method_definition" | "type_declaration" | "class_body" | "for_in_statement" | "function_definition"
            | "class_specifier" | "struct_specifier" | "namespace_definition" | "enum_specifier" | "case_statement" | "arrow_function"
            | "function_expression" | "generator_function_declaration" | "internal_module"
            | "for_range_loop" | "lambda_expression" | "union_specifier" | "linkage_specification" | "macro_definition" | "union_item"
            | "func_literal" | "expression_switch_statement" | "type_switch_statement" | "select_statement" | "expression_case"
            | "type_case" | "communication_case" | "default_case" | "for_of_statement" | "switch_case" | "catch_clause_js"
            // Python
            | "class_definition" | "with_statement" | "elif_clause" | "except_clause" | "match_statement" | "case_clause"
            // Data files: multi-line keys
            | "pair" | "block_mapping_pair" | "element" | "table" | "table_array_element"
    )
}

/// Declarations of a file with their details (see `Syntax::symbol_details`), for a file that
/// is not open (the explorer's members).
pub fn extract_symbols_with_details(language: Language, source: &str) -> Vec<(Symbol, String)> {
    let symbols = extract_symbols(language, source);
    let details = match grammar(language).filter(|_| language != Language::Sql) {
        Some(grammar) => {
            let mut parser = Parser::new();
            match parser.set_language(&grammar.language).ok().and_then(|_| parser.parse(source, None)) {
                Some(tree) => details_of(tree.root_node(), source.as_bytes(), &symbols),
                None => vec![String::new(); symbols.len()],
            }
        }
        None => vec![String::new(); symbols.len()],
    };
    symbols.into_iter().zip(details).collect()
}

/// Parameters and type of each symbol, found from its name in the tree: the nearest
/// enclosing node with a parameter list or a type (a method, a field's declaration…).
fn details_of(root: Node, source: &[u8], symbols: &[Symbol]) -> Vec<String> {
    let clean = |node: Node| -> String {
        let text = text_of(node, source).split_whitespace().collect::<Vec<_>>().join(" ");
        text.replace("( ", "(").replace(" )", ")")
    };
    symbols
        .iter()
        .map(|symbol| {
            let described = !symbol.kind.is_type() || symbol.kind == SymbolKind::Delegate;
            if !described || matches!(symbol.kind, SymbolKind::EnumMember | SymbolKind::Module) || symbol.line == 0 {
                return String::new();
            }
            let point = tree_sitter::Point { row: symbol.line - 1, column: symbol.column.saturating_sub(1) };
            let Some(name) = root.descendant_for_point_range(point, point) else { return String::new() };
            let mut node = name;
            for _ in 0..3 {
                let Some(parent) = node.parent() else { break };
                node = parent;
                if node.kind().ends_with("body") || node.kind().contains("declaration_list") || node.kind() == "block" {
                    break;
                }
                let parameters = node.child_by_field_name("parameters");
                let mut returns = ["returns", "return_type", "result", "type"].iter().find_map(|f| node.child_by_field_name(f)).filter(|t| !t.byte_range().contains(&name.start_byte()));
                // C and C++: `int add(int a)` → the parameters are on the declarator, the type above it.
                if returns.is_none() && node.kind() == "function_declarator" {
                    returns = node.parent().and_then(|p| p.child_by_field_name("type"));
                }
                if parameters.is_none() && returns.is_none() {
                    continue;
                }
                let mut detail = parameters.map(clean).unwrap_or_default();
                if let Some(returns) = returns {
                    let returns = clean(returns);
                    let returns = returns.trim_start_matches("->").trim_start_matches(':').trim();
                    if !returns.is_empty() {
                        detail.push_str(" : ");
                        detail.push_str(returns);
                    }
                }
                if detail.chars().count() > 160 {
                    detail = detail.chars().take(159).collect::<String>() + "…";
                }
                return detail;
            }
            String::new()
        })
        .collect()
}

/// Parses source code and lists its declarations (used by the indexer, thread-safe).
pub fn extract_symbols(language: Language, source: &str) -> Vec<Symbol> {
    if language.is_data() || matches!(language, Language::Xml | Language::Plain) {
        return vec![];
    }
    if language.is_lexed() {
        return lexed_symbols(language, source);
    }
    let Some(grammar) = grammar(language) else { return vec![] };
    let mut parser = Parser::new();
    if parser.set_language(&grammar.language).is_err() {
        return vec![];
    }
    match parser.parse(source, None) {
        Some(tree) => collect_symbols(language, tree.root_node(), source.as_bytes()),
        None => vec![],
    }
}

fn collect_symbols(language: Language, root: Node, source: &[u8]) -> Vec<Symbol> {
    let mut symbols = Vec::new();
    let mut containers: Vec<String> = Vec::new();
    match language {
        Language::CSharp => walk_symbols(root, source, &mut containers, 0, &mut symbols),
        Language::Css => css_symbols(root, source, "", 0, &mut symbols),
        // The declarations of the `<script>` blocks, at their place in the file.
        Language::Html | Language::Vue => {
            let text_of = |range: Range<usize>| String::from_utf8_lossy(&source[range.start.min(source.len())..range.end.min(source.len())]).to_string();
            for (region, start, sub) in embedded_regions(root, &text_of) {
                if sub == Language::Css {
                    continue;
                }
                for mut symbol in extract_symbols(sub, &text_of(region)) {
                    if symbol.line == 1 {
                        symbol.column += start.column;
                    }
                    symbol.line += start.row;
                    symbols.push(symbol);
                }
            }
        }
        _ => walk_declarations(language, root, source, &mut containers, 0, false, &mut symbols),
    }
    symbols
}

/// The `<script>` and `<style>` blocks of an HTML or Vue file: their code (bytes), where it
/// starts, and its language (`lang="ts"`, `type="application/json"`…).
fn embedded_regions(root: Node, text_of: &dyn Fn(Range<usize>) -> String) -> Vec<(Range<usize>, tree_sitter::Point, Language)> {
    let mut regions = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        let kind = node.kind();
        if kind == "script_element" || kind == "style_element" {
            let mut cursor = node.walk();
            let children: Vec<Node> = node.children(&mut cursor).collect();
            let attribute = |name: &str| -> Option<String> {
                let start = children.iter().find(|c| c.kind() == "start_tag")?;
                let mut cursor = start.walk();
                let attributes: Vec<Node> = start.children(&mut cursor).filter(|c| c.kind() == "attribute").collect();
                attributes.into_iter().find_map(|attribute| {
                    let mut cursor = attribute.walk();
                    let parts: Vec<Node> = attribute.children(&mut cursor).collect();
                    let key = parts.iter().find(|p| p.kind() == "attribute_name").map(|p| text_of(p.byte_range()))?;
                    (key.eq_ignore_ascii_case(name)).then(|| parts.iter().find(|p| p.kind() != "attribute_name" && p.kind() != "=").map(|p| text_of(p.byte_range()).trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase()).unwrap_or_default())
                })
            };
            let language = if kind == "style_element" {
                Language::Css
            } else {
                match (attribute("lang").as_deref(), attribute("type").as_deref()) {
                    (Some("ts"), _) | (_, Some("text/typescript")) => Language::TypeScript,
                    (Some("tsx"), _) => Language::Tsx,
                    (_, Some(t)) if t.contains("json") => Language::Json,
                    _ => Language::JavaScript,
                }
            };
            if let Some(raw) = children.iter().find(|c| c.kind() == "raw_text") {
                regions.push((raw.byte_range(), raw.start_position(), language));
            }
            continue;
        }
        let mut cursor = node.walk();
        let children: Vec<Node> = node.children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    regions.sort_by_key(|(range, _, _)| range.start);
    regions
}

/// CSS: rules by their selectors, `@media` blocks with the rules inside, `@keyframes`.
fn css_symbols(node: Node, source: &[u8], container: &str, depth: usize, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.named_children(&mut cursor).collect();
    let clip = |text: &str| {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.chars().count() > 70 { format!("{}…", text.chars().take(69).collect::<String>()) } else { text }
    };
    for child in children {
        let at = child.start_position();
        let symbol = |name: String, kind: SymbolKind| Symbol { name, kind, container: container.to_string(), line: at.row + 1, column: at.column + 1, depth };
        match child.kind() {
            "rule_set" => {
                if let Some(selectors) = child.named_child(0).filter(|c| c.kind() == "selectors") {
                    out.push(symbol(clip(text_of(selectors, source)), SymbolKind::Property));
                }
            }
            "media_statement" | "supports_statement" | "at_rule" => {
                let text = text_of(child, source);
                let header = clip(text.split('{').next().unwrap_or(text));
                out.push(symbol(header.clone(), SymbolKind::Module));
                if let Some(block) = child.named_children(&mut child.walk()).find(|c| c.kind() == "block") {
                    css_symbols(block, source, &header, depth + 1, out);
                }
            }
            "keyframes_statement" => {
                let name = child.named_children(&mut child.walk()).find(|c| c.kind() == "keyframes_name").map(|n| text_of(n, source).to_string()).unwrap_or_default();
                out.push(symbol(format!("@keyframes {name}"), SymbolKind::Function));
            }
            _ => {}
        }
    }
}

fn collect_errors(node: Node, limit: usize, out: &mut Vec<(usize, usize, usize, usize, String)>) {
    if out.len() >= limit || !node.has_error() {
        return;
    }
    if node.is_error() || node.is_missing() {
        let (start, end) = (node.start_position(), node.end_position());
        let message = if node.is_missing() { format!("Missing {}", node.kind()) } else { "Syntax error".to_string() };
        if end.row == start.row {
            out.push((start.row, start.column, end.row, end.column.max(start.column + 1), message));
            return;
        }
        // An error over several lines is where recovery failed: point at an unclosed bracket
        // left directly in it, else at its last line, where the parser gave up.
        let mut cursor = node.walk();
        let children: Vec<Node> = node.children(&mut cursor).collect();
        if let Some(bracket) = children.iter().rev().find(|c| !c.is_named() && matches!(c.kind(), "[" | "{" | "(")) {
            let at = bracket.start_position();
            out.push((at.row, at.column, at.row, at.column + 1, format!("Unclosed '{}'", bracket.kind())));
            return;
        }
        let from = children.iter().map(|c| c.start_position()).find(|p| p.row == end.row).map(|p| p.column).unwrap_or(0);
        out.push((end.row, from, end.row, end.column.max(from + 1), message));
        return;
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        collect_errors(child, limit, out);
    }
}

/// What a declaration-walker does with one syntax node.
enum Visit<'t> {
    /// A declaration; `body` holds its members (walked with the declaration as container).
    Symbol { kind: SymbolKind, name: Node<'t>, body: Option<Node<'t>>, members_are_methods: bool },
    /// A declaration whose name is given as text (Go method receivers, C++ `Type::method`).
    Named { kind: SymbolKind, name: String, at: tree_sitter::Point, container: Option<String> },
    /// Several declarations of the same kind in one node (`const a, b = …`).
    Many { kind: SymbolKind, names: Vec<Node<'t>> },
    /// A container that is not a declaration itself (Rust `impl Type`).
    Scope { name: String, body: Node<'t> },
    /// Walk the children with the current container.
    Descend,
    Skip,
}

fn text_of<'s>(node: Node, source: &'s [u8]) -> &'s str {
    std::str::from_utf8(&source[node.byte_range()]).unwrap_or("")
}

fn walk_declarations(language: Language, node: Node, source: &[u8], containers: &mut Vec<String>, depth: usize, in_type: bool, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    let children: Vec<Node> = node.named_children(&mut cursor).collect();
    for child in children {
        let visit = match language {
            Language::Rust => visit_rust(child, source, in_type),
            Language::Go => visit_go(child, source),
            Language::JavaScript | Language::TypeScript | Language::Tsx => visit_script(child, source, in_type, depth),
            Language::C | Language::Cpp => visit_c(child, source, in_type),
            Language::Python => visit_python(child, source, in_type, depth),
            _ => Visit::Skip,
        };
        let symbol = |name: &str, at: tree_sitter::Point, kind: SymbolKind, container: &str| Symbol {
            name: name.to_string(),
            kind,
            container: container.to_string(),
            line: at.row + 1,
            column: at.column + 1,
            depth,
        };
        match visit {
            Visit::Symbol { kind, name, body, members_are_methods } => {
                let text = text_of(name, source).to_string();
                if text.is_empty() {
                    continue;
                }
                out.push(symbol(&text, name.start_position(), kind, &containers.join(".")));
                if let Some(body) = body {
                    containers.push(text);
                    walk_declarations(language, body, source, containers, depth + 1, members_are_methods, out);
                    containers.pop();
                }
            }
            Visit::Named { kind, name, at, container } => {
                let mut path = containers.clone();
                path.extend(container);
                out.push(symbol(&name, at, kind, &path.join(".")));
            }
            Visit::Many { kind, names } => {
                for name in names {
                    out.push(symbol(text_of(name, source), name.start_position(), kind, &containers.join(".")));
                }
            }
            Visit::Scope { name, body } => {
                containers.push(name);
                walk_declarations(language, body, source, containers, depth + 1, true, out);
                containers.pop();
            }
            Visit::Descend => walk_declarations(language, child, source, containers, depth, in_type, out),
            Visit::Skip => {}
        }
    }
}

fn field<'t>(node: Node<'t>, name: &str) -> Option<Node<'t>> {
    node.child_by_field_name(name)
}

fn symbol_visit<'t>(node: Node<'t>, kind: SymbolKind, body: Option<Node<'t>>, members_are_methods: bool) -> Visit<'t> {
    match field(node, "name") {
        Some(name) => Visit::Symbol { kind, name, body, members_are_methods },
        None => Visit::Skip,
    }
}

fn visit_rust<'t>(node: Node<'t>, source: &[u8], in_type: bool) -> Visit<'t> {
    match node.kind() {
        "function_item" => symbol_visit(node, if in_type { SymbolKind::Method } else { SymbolKind::Function }, None, false),
        "function_signature_item" => symbol_visit(node, SymbolKind::Method, None, false),
        "struct_item" | "union_item" => symbol_visit(node, SymbolKind::Struct, field(node, "body"), false),
        "enum_item" => symbol_visit(node, SymbolKind::Enum, field(node, "body"), false),
        "trait_item" => symbol_visit(node, SymbolKind::Interface, field(node, "body"), true),
        "mod_item" => symbol_visit(node, SymbolKind::Module, field(node, "body"), false),
        "const_item" | "static_item" => symbol_visit(node, SymbolKind::Constant, None, false),
        "type_item" | "associated_type" => symbol_visit(node, SymbolKind::TypeAlias, None, false),
        "macro_definition" => symbol_visit(node, SymbolKind::Function, None, false),
        "field_declaration" => symbol_visit(node, SymbolKind::Field, None, false),
        "enum_variant" => symbol_visit(node, SymbolKind::EnumMember, None, false),
        "impl_item" => match (field(node, "type"), field(node, "body")) {
            (Some(target), Some(body)) => {
                let name = text_of(target, source);
                let name = name.split('<').next().unwrap_or(name).trim().to_string();
                Visit::Scope { name, body }
            }
            _ => Visit::Skip,
        },
        "declaration_list" | "field_declaration_list" | "enum_variant_list" => Visit::Descend,
        _ => Visit::Skip,
    }
}

fn visit_go<'t>(node: Node<'t>, source: &[u8]) -> Visit<'t> {
    match node.kind() {
        "function_declaration" => symbol_visit(node, SymbolKind::Function, None, false),
        "method_declaration" => {
            let Some(name) = field(node, "name") else { return Visit::Skip };
            // The receiver `(s *Server)` names the type the method belongs to.
            let receiver = field(node, "receiver").and_then(|list| {
                let text = text_of(list, source);
                text.trim_matches(|c| c == '(' || c == ')')
                    .split_whitespace()
                    .last()
                    .map(|t| t.trim_start_matches('*').split('[').next().unwrap_or("").to_string())
            });
            Visit::Named { kind: SymbolKind::Method, name: text_of(name, source).to_string(), at: name.start_position(), container: receiver.filter(|r| !r.is_empty()) }
        }
        "type_spec" => {
            let kind = match field(node, "type").map(|t| t.kind()) {
                Some("struct_type") => SymbolKind::Struct,
                Some("interface_type") => SymbolKind::Interface,
                _ => SymbolKind::TypeAlias,
            };
            symbol_visit(node, kind, field(node, "type"), kind == SymbolKind::Interface)
        }
        "type_alias" => symbol_visit(node, SymbolKind::TypeAlias, None, false),
        "const_spec" | "var_spec" | "field_declaration" => {
            let mut cursor = node.walk();
            let names: Vec<Node> = node.children_by_field_name("name", &mut cursor).collect();
            let kind = match node.kind() {
                "const_spec" => SymbolKind::Constant,
                _ => SymbolKind::Field,
            };
            if names.is_empty() { Visit::Skip } else { Visit::Many { kind, names } }
        }
        "method_elem" | "method_spec" => symbol_visit(node, SymbolKind::Method, None, false),
        "type_declaration" | "const_declaration" | "var_declaration" | "struct_type" | "interface_type" | "field_declaration_list" => Visit::Descend,
        _ => Visit::Skip,
    }
}

fn visit_script<'t>(node: Node<'t>, source: &[u8], in_type: bool, depth: usize) -> Visit<'t> {
    match node.kind() {
        "function_declaration" | "generator_function_declaration" => symbol_visit(node, SymbolKind::Function, None, false),
        "class_declaration" | "abstract_class_declaration" | "class" => symbol_visit(node, SymbolKind::Class, field(node, "body"), true),
        "method_definition" | "method_signature" | "abstract_method_signature" => match field(node, "name") {
            Some(name) if text_of(name, source) == "constructor" => Visit::Symbol { kind: SymbolKind::Constructor, name, body: None, members_are_methods: false },
            Some(name) => Visit::Symbol { kind: SymbolKind::Method, name, body: None, members_are_methods: false },
            None => Visit::Skip,
        },
        "field_definition" => match field(node, "property") {
            Some(name) => Visit::Symbol { kind: SymbolKind::Field, name, body: None, members_are_methods: false },
            None => Visit::Skip,
        },
        "public_field_definition" => symbol_visit(node, SymbolKind::Field, None, false),
        "property_signature" => symbol_visit(node, SymbolKind::Property, None, false),
        "interface_declaration" => symbol_visit(node, SymbolKind::Interface, field(node, "body"), true),
        "type_alias_declaration" => symbol_visit(node, SymbolKind::TypeAlias, None, false),
        "enum_declaration" => symbol_visit(node, SymbolKind::Enum, field(node, "body"), false),
        "internal_module" | "module" => symbol_visit(node, SymbolKind::Module, field(node, "body"), false),
        "property_identifier" if !in_type && depth > 0 => Visit::Many { kind: SymbolKind::EnumMember, names: vec![node] },
        "enum_assignment" => symbol_visit(node, SymbolKind::EnumMember, None, false),
        "variable_declarator" if !in_type => {
            let Some(name) = field(node, "name").filter(|n| n.kind() == "identifier") else { return Visit::Skip };
            match field(node, "value").map(|v| v.kind()) {
                Some("arrow_function" | "function_expression" | "function" | "generator_function") => Visit::Symbol { kind: SymbolKind::Function, name, body: None, members_are_methods: false },
                Some("class") => Visit::Symbol { kind: SymbolKind::Class, name, body: None, members_are_methods: false },
                // Top-level SCREAMING_CASE values are constants worth finding.
                _ if depth == 0 && text_of(name, source).chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') => {
                    Visit::Symbol { kind: SymbolKind::Constant, name, body: None, members_are_methods: false }
                }
                _ => Visit::Skip,
            }
        }
        "export_statement" | "ambient_declaration" | "lexical_declaration" | "variable_declaration" | "class_body" | "interface_body" | "object_type"
        | "enum_body" | "statement_block" => Visit::Descend,
        _ => Visit::Skip,
    }
}

/// Follows `declarator` fields down to the declared name (through pointers, references,
/// arrays and function declarators). Also tells whether a function declarator was crossed.
fn c_declarator_name(node: Node) -> Option<(Node, bool)> {
    let mut current = node;
    let mut function = false;
    for _ in 0..16 {
        match current.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "qualified_identifier" | "destructor_name" | "operator_name" => return Some((current, function)),
            "function_declarator" => function = true,
            _ => {}
        }
        current = field(current, "declarator").or_else(|| current.named_child(0))?;
    }
    None
}

fn visit_c<'t>(node: Node<'t>, source: &[u8], in_type: bool) -> Visit<'t> {
    match node.kind() {
        "function_definition" | "declaration" | "field_declaration" => {
            // `struct Point { … };` and `typedef struct { … } Point;` carry a type with a body.
            if let Some(specifier) = field(node, "type").filter(|t| field(*t, "body").is_some() && field(*t, "name").is_some()) {
                if node.kind() != "function_definition" && field(node, "declarator").is_none() {
                    return visit_c(specifier, source, in_type);
                }
            }
            let Some((name, function)) = field(node, "declarator").and_then(c_declarator_name) else { return Visit::Skip };
            let is_definition = node.kind() == "function_definition";
            let kind = match (function, is_definition || in_type) {
                (true, true) => if in_type { SymbolKind::Method } else { SymbolKind::Function },
                (true, false) => return Visit::Skip, // a prototype: the definition is the interesting one
                (false, _) if node.kind() == "field_declaration" => SymbolKind::Field,
                (false, _) => return Visit::Skip, // local or global variable
            };
            let text = text_of(name, source);
            if name.kind() == "qualified_identifier" {
                // `Type::method` defined outside its class.
                let (scope, member) = text.rsplit_once("::").unwrap_or(("", text));
                let at = tree_sitter::Point { row: name.start_position().row, column: name.start_position().column + text.len() - member.len() };
                let container = (!scope.is_empty()).then(|| scope.replace("::", "."));
                return Visit::Named { kind: if container.is_some() { SymbolKind::Method } else { kind }, name: member.to_string(), at, container };
            }
            Visit::Named { kind, name: text.to_string(), at: name.start_position(), container: None }
        }
        "class_specifier" if field(node, "body").is_some() => symbol_visit(node, SymbolKind::Class, field(node, "body"), true),
        "struct_specifier" | "union_specifier" if field(node, "body").is_some() => symbol_visit(node, SymbolKind::Struct, field(node, "body"), true),
        "enum_specifier" if field(node, "body").is_some() => symbol_visit(node, SymbolKind::Enum, field(node, "body"), false),
        "enumerator" => symbol_visit(node, SymbolKind::EnumMember, None, false),
        "namespace_definition" => match field(node, "name") {
            Some(name) => Visit::Symbol { kind: SymbolKind::Module, name, body: field(node, "body"), members_are_methods: false },
            None => field(node, "body").map(|_| Visit::Descend).unwrap_or(Visit::Skip),
        },
        "type_definition" => match field(node, "declarator").and_then(c_declarator_name) {
            Some((name, _)) => Visit::Symbol { kind: SymbolKind::TypeAlias, name, body: None, members_are_methods: false },
            None => Visit::Skip,
        },
        "alias_declaration" => symbol_visit(node, SymbolKind::TypeAlias, None, false),
        "preproc_def" => symbol_visit(node, SymbolKind::Constant, None, false),
        "preproc_function_def" => symbol_visit(node, SymbolKind::Function, None, false),
        "template_declaration" | "linkage_specification" | "declaration_list" | "field_declaration_list" | "enumerator_list" | "preproc_if"
        | "preproc_ifdef" | "preproc_else" | "preproc_elif" | "export_declaration" => Visit::Descend,
        _ => Visit::Skip,
    }
}

fn visit_python<'t>(node: Node<'t>, source: &[u8], in_type: bool, depth: usize) -> Visit<'t> {
    match node.kind() {
        "function_definition" => match field(node, "name") {
            Some(name) if in_type && text_of(name, source) == "__init__" => Visit::Symbol { kind: SymbolKind::Constructor, name, body: None, members_are_methods: false },
            Some(name) => Visit::Symbol { kind: if in_type { SymbolKind::Method } else { SymbolKind::Function }, name, body: None, members_are_methods: false },
            None => Visit::Skip,
        },
        "class_definition" => symbol_visit(node, SymbolKind::Class, field(node, "body"), true),
        "decorated_definition" => Visit::Descend,
        // `NAME = …` at module level (constants) or in a class body (fields).
        "expression_statement" if in_type || depth == 0 => {
            let Some(assignment) = node.named_child(0).filter(|n| n.kind() == "assignment") else { return Visit::Skip };
            let Some(left) = field(assignment, "left").filter(|n| n.kind() == "identifier") else { return Visit::Skip };
            let name = text_of(left, source);
            if in_type {
                Visit::Many { kind: SymbolKind::Field, names: vec![left] }
            } else if name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && name.chars().any(|c| c.is_ascii_uppercase()) {
                Visit::Many { kind: SymbolKind::Constant, names: vec![left] }
            } else {
                Visit::Skip
            }
        }
        _ => Visit::Skip,
    }
}

// ------------------------------------------------------------------------------ SQL

/// SQL keywords (any dialect), lower case: highlighted and offered by the local completion.
pub const SQL_KEYWORDS: &[&str] = &[
    "select", "from", "where", "and", "or", "not", "in", "is", "null", "like", "glob", "between", "exists", "as", "distinct", "all", "order", "by",
    "group", "having", "limit", "offset", "asc", "desc", "insert", "into", "values", "update", "set", "delete", "create", "table", "view", "index",
    "unique", "trigger", "drop", "alter", "add", "column", "rename", "to", "primary", "key", "foreign", "references", "default", "check",
    "constraint", "join", "inner", "left", "right", "full", "outer", "cross", "natural", "on", "using", "union", "intersect", "except", "case",
    "when", "then", "else", "end", "begin", "commit", "rollback", "transaction", "savepoint", "release", "if", "with", "recursive", "returning",
    "conflict", "replace", "ignore", "abort", "fail", "autoincrement", "collate", "nocase", "pragma", "vacuum", "analyze", "attach", "detach",
    "database", "explain", "query", "plan", "temp", "temporary", "virtual", "without", "rowid", "strict", "cascade", "restrict", "action", "no",
    "deferrable", "initially", "deferred", "immediate", "exclusive", "before", "after", "instead", "of", "for", "each", "row", "true", "false",
    "integer", "int", "real", "text", "blob", "numeric", "varchar", "char", "boolean", "date", "datetime", "timestamp", "float", "double",
    "decimal", "bigint", "smallint", "count", "sum", "avg", "min", "max", "coalesce", "ifnull", "nullif", "cast", "upsert", "do", "nothing",
    "over", "partition", "window", "filter", "range", "rows", "unbounded", "preceding", "following", "current", "materialized", "generated",
    "always", "stored", "schema", "grant", "revoke", "truncate", "procedure", "function", "returns", "declare", "go", "top", "identity", "serial",
];

/// Colours SQL with a small lexer: keywords, strings, numbers, comments, quoted identifiers,
/// parameters and operators. Lexes from the start of the file, so block comments and strings
/// opened above the visible window keep their colour (from 256 KB before the window on).
/// The lexed languages' colours. HTTP files and .proto files are read from their start (they
/// are small; a request's headers and body depend on the lines above them).
fn lexed_highlights(language: Language, rope: &Rope, bytes: Range<usize>) -> Vec<(Range<usize>, Token)> {
    let lexer: fn(&str) -> Vec<(Range<usize>, Token)> = match language {
        Language::Proto => super::proto::tokens,
        Language::Http => super::httpfile::tokens,
        Language::Razor => super::razor::tokens,
        Language::FSharp => super::fsharp::tokens,
        Language::VisualBasic => super::langs::vb_tokens,
        Language::Dockerfile => super::langs::dockerfile_tokens,
        Language::GdScript => super::langs::gdscript_tokens,
        Language::Markdown => {
            // Fenced code needs the text from the start; code blocks are coloured in the window only.
            let end = bytes.end.min(rope.len_bytes());
            if end > 4 * 1024 * 1024 {
                return vec![];
            }
            return super::markdown::tokens(&rope.byte_slice(..end).to_string(), bytes.start.min(end)..end);
        }
        _ => return sql_highlights(rope, bytes),
    };
    let end = bytes.end.min(rope.len_bytes());
    if end > 4 * 1024 * 1024 {
        return vec![];
    }
    let text = rope.byte_slice(..end).to_string();
    lexer(&text).into_iter().filter(|(range, _)| range.end > bytes.start && range.start < bytes.end).collect()
}

fn lexed_symbols(language: Language, source: &str) -> Vec<Symbol> {
    match language {
        Language::Proto => super::proto::outline(source).symbols,
        Language::Http => super::httpfile::symbols(source),
        Language::Razor => super::razor::symbols(source),
        Language::FSharp => super::fsharp::symbols(source),
        Language::VisualBasic => super::langs::vb_symbols(source),
        Language::Dockerfile => super::langs::dockerfile_symbols(source),
        Language::GdScript => super::langs::gdscript_symbols(source),
        Language::Markdown => markdown_symbols(source),
        _ => sql_symbols(source),
    }
}

/// The headings of a Markdown file, nested by level (a `###` under a `#` is one level down).
fn markdown_symbols(source: &str) -> Vec<Symbol> {
    let mut open: Vec<u8> = Vec::new();
    super::markdown::headings(source)
        .into_iter()
        .map(|heading| {
            while open.last().is_some_and(|level| *level >= heading.level) {
                open.pop();
            }
            let depth = open.len();
            open.push(heading.level);
            Symbol { name: heading.text, kind: SymbolKind::Heading, container: String::new(), line: heading.line + 1, column: 1, depth }
        })
        .collect()
}

fn sql_highlights(rope: &Rope, bytes: Range<usize>) -> Vec<(Range<usize>, Token)> {
    let end = bytes.end.min(rope.len_bytes());
    let from = rope.line_to_byte(rope.byte_to_line(bytes.start.min(end).saturating_sub(256 * 1024)));
    let text = rope.byte_slice(from..end).to_string();
    sql_tokens(&text).into_iter().map(|(range, token)| (range.start + from..range.end + from, token)).filter(|(range, _)| range.end > bytes.start && range.start < bytes.end).collect()
}

pub fn sql_tokens(text: &str) -> Vec<(Range<usize>, Token)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    let quoted = |i: usize, quote: u8| {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == quote {
                if bytes.get(j + 1) == Some(&quote) {
                    j += 2;
                    continue;
                }
                return j + 1;
            }
            j += 1;
        }
        bytes.len()
    };
    while i < bytes.len() {
        let b = bytes[i];
        let start = i;
        let token = if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
            i = text[i..].find('\n').map(|n| i + n).unwrap_or(bytes.len());
            Some(Token::Comment)
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = text[i + 2..].find("*/").map(|n| i + 2 + n + 2).unwrap_or(bytes.len());
            Some(Token::Comment)
        } else if b == b'\'' {
            i = quoted(i, b'\'');
            Some(Token::String)
        } else if b == b'"' || b == b'`' {
            i = quoted(i, b);
            Some(Token::Property)
        } else if b == b'[' {
            i = text[i..].find(']').map(|n| i + n + 1).unwrap_or(bytes.len());
            Some(Token::Property)
        } else if b.is_ascii_digit() || (b == b'.' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'.') {
                i += 1;
            }
            Some(Token::Number)
        } else if matches!(b, b'?' | b':' | b'@' | b'$') && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_') || b == b'?' {
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            Some(Token::Parameter)
        } else if b.is_ascii_alphabetic() || b == b'_' {
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$') {
                i += 1;
            }
            let word = text[start..i].to_ascii_lowercase();
            let next = text[i..].trim_start().chars().next();
            if SQL_KEYWORDS.contains(&word.as_str()) && !(next == Some('(') && matches!(word.as_str(), "count" | "sum" | "avg" | "min" | "max" | "coalesce" | "ifnull" | "nullif" | "replace")) {
                Some(if matches!(word.as_str(), "null" | "true" | "false") { Token::Constant } else if matches!(word.as_str(), "integer" | "int" | "real" | "text" | "blob" | "numeric" | "varchar" | "char" | "boolean" | "date" | "datetime" | "timestamp" | "float" | "double" | "decimal" | "bigint" | "smallint") { Token::Type } else { Token::Keyword })
            } else if next == Some('(') {
                Some(Token::Function)
            } else {
                None
            }
        } else if matches!(b, b'=' | b'<' | b'>' | b'!' | b'+' | b'-' | b'*' | b'/' | b'%' | b'|' | b'&') {
            i += 1;
            Some(Token::Operator)
        } else {
            i += text[i..].chars().next().map(char::len_utf8).unwrap_or(1);
            None
        };
        if let Some(token) = token {
            out.push((start..i, token));
        }
    }
    out
}

static SQL_DECLARATION: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r#"(?im)^\s*create\s+(?:temp(?:orary)?\s+|unique\s+|virtual\s+|or\s+replace\s+|materialized\s+)*(table|view|index|trigger|procedure|function)\s+(?:if\s+not\s+exists\s+)?((?:["`\[]?\w+["`\]]?\.)?["`\[]?(\w+)["`\]]?)"#).unwrap()
});

/// Tables, views, indexes and triggers created in an SQL script.
fn sql_symbols(source: &str) -> Vec<Symbol> {
    SQL_DECLARATION
        .captures_iter(source)
        .filter_map(|c| {
            let name = c.get(3)?;
            let line = source[..name.start()].matches('\n').count() + 1;
            let column = name.start() - source[..name.start()].rfind('\n').map(|n| n + 1).unwrap_or(0) + 1;
            let kind = match c.get(1)?.as_str().to_ascii_lowercase().as_str() {
                "table" => SymbolKind::Class,
                "view" => SymbolKind::Interface,
                "procedure" | "function" => SymbolKind::Function,
                _ => SymbolKind::Field,
            };
            Some(Symbol { name: name.as_str().to_string(), kind, container: String::new(), line, column, depth: 0 })
        })
        .collect()
}

fn name_of(node: Node, source: &[u8]) -> Option<(String, tree_sitter::Point)> {
    let name = node.child_by_field_name("name")?;
    let text = std::str::from_utf8(&source[name.byte_range()]).ok()?;
    Some((text.to_string(), name.start_position()))
}

fn walk_symbols(node: Node, source: &[u8], containers: &mut Vec<String>, depth: usize, out: &mut Vec<Symbol>) {
    let mut cursor = node.walk();
    let mut pushed_file_scoped = false;
    for child in node.named_children(&mut cursor) {
        let kind = match child.kind() {
            "class_declaration" => Some(SymbolKind::Class),
            "struct_declaration" => Some(SymbolKind::Struct),
            "interface_declaration" => Some(SymbolKind::Interface),
            "enum_declaration" => Some(SymbolKind::Enum),
            "record_declaration" | "record_struct_declaration" => Some(SymbolKind::Record),
            "delegate_declaration" => Some(SymbolKind::Delegate),
            "method_declaration" => Some(SymbolKind::Method),
            "constructor_declaration" => Some(SymbolKind::Constructor),
            "property_declaration" | "indexer_declaration" => Some(SymbolKind::Property),
            "event_declaration" => Some(SymbolKind::Event),
            "enum_member_declaration" => Some(SymbolKind::EnumMember),
            _ => None,
        };
        let push = |name: &str, position: tree_sitter::Point, kind: SymbolKind, containers: &[String], out: &mut Vec<Symbol>| {
            out.push(Symbol { name: name.to_string(), kind, container: containers.join("."), line: position.row + 1, column: position.column + 1, depth });
        };

        match child.kind() {
            "namespace_declaration" => {
                if let Some((name, _)) = name_of(child, source) {
                    containers.push(name);
                    walk_symbols(child, source, containers, depth, out);
                    containers.pop();
                }
            }
            "file_scoped_namespace_declaration" => {
                if let Some((name, _)) = name_of(child, source) {
                    containers.push(name);
                    pushed_file_scoped = true;
                    // Older grammar versions nest the declarations inside the node.
                    walk_symbols(child, source, containers, depth, out);
                }
            }
            "field_declaration" | "event_field_declaration" => {
                let symbol_kind = if child.kind() == "field_declaration" { SymbolKind::Field } else { SymbolKind::Event };
                let mut inner = child.walk();
                for declaration in child.named_children(&mut inner).filter(|n| n.kind() == "variable_declaration") {
                    let mut declarators = declaration.walk();
                    for declarator in declaration.named_children(&mut declarators).filter(|n| n.kind() == "variable_declarator") {
                        let name_node = declarator.child_by_field_name("name").or_else(|| declarator.named_child(0));
                        if let Some(name_node) = name_node {
                            if let Ok(name) = std::str::from_utf8(&source[name_node.byte_range()]) {
                                push(name, name_node.start_position(), symbol_kind, containers, out);
                            }
                        }
                    }
                }
            }
            "declaration_list" | "enum_member_declaration_list" | "global_statement" => walk_symbols(child, source, containers, depth, out),
            _ => {
                if let Some(symbol_kind) = kind {
                    if let Some((name, position)) = name_of(child, source) {
                        push(&name, position, symbol_kind, containers, out);
                        if symbol_kind.is_type() {
                            containers.push(name);
                            walk_symbols(child, source, containers, depth + 1, out);
                            containers.pop();
                        }
                    }
                }
            }
        }
    }
    if pushed_file_scoped {
        containers.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"using System;

namespace App.Services;

/// <summary>Greets people.</summary>
public class UserService : IService
{
    private readonly int _retryCount = 3;
    public string DisplayName { get; set; } = "";
    public event EventHandler? Changed;

    public UserService(int retries) { _retryCount = retries; }

    [Obsolete]
    public void RegisterUser(string name)
    {
        var message = $"Hello {name}"; // greet
        Console.WriteLine(message);
    }

    public enum Mode { Fast, Slow }
}

public record Customer(string Name);
public interface IService { }
"#;

    fn token_at(spans: &[(Range<usize>, Token)], source: &str, needle: &str) -> Option<Token> {
        let start = source.find(needle).unwrap();
        spans.iter().find(|(range, _)| range.start <= start && start < range.end).map(|(_, token)| *token)
    }

    #[test]
    fn csharp_is_highlighted() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());

        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start), "spans must not overlap");
        assert_eq!(token_at(&spans, SOURCE, "using System"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, SOURCE, "public class"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, SOURCE, "UserService : IService"), Some(Token::Type));
        assert_eq!(token_at(&spans, SOURCE, "RegisterUser(string"), Some(Token::Function));
        assert_eq!(token_at(&spans, SOURCE, "WriteLine(message)"), Some(Token::Function));
        assert_eq!(token_at(&spans, SOURCE, "\"\";"), Some(Token::String));
        assert_eq!(token_at(&spans, SOURCE, "3;"), Some(Token::Number));
        assert_eq!(token_at(&spans, SOURCE, "// greet"), Some(Token::Comment));
        assert_eq!(token_at(&spans, SOURCE, "/// <summary>"), Some(Token::Comment));
        assert_eq!(token_at(&spans, SOURCE, "Obsolete]"), Some(Token::Attribute));
        assert_eq!(token_at(&spans, SOURCE, "string name)"), Some(Token::Keyword));
    }

    #[test]
    fn only_the_requested_range_is_highlighted() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let start = SOURCE.find("public void RegisterUser").unwrap();
        let end = start + 40;
        let spans = syntax.highlights(&rope, start..end);
        assert!(!spans.is_empty());
        assert!(spans.iter().all(|(range, _)| range.end > start && range.start < end));
    }

    #[test]
    fn edits_are_reparsed_incrementally() {
        let mut text = String::from("class A { void M() { int x = 1; } }");
        let mut rope = Rope::from_str(&text);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        assert_eq!(syntax.symbols(&rope).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "M"]);

        // Insert a second method before the closing brace.
        let at = text.rfind('}').unwrap();
        let inserted = "void N() { } ";
        text.insert_str(at, inserted);
        rope.insert(at, inserted);
        let point = |byte: usize| tree_sitter::Point { row: 0, column: byte };
        syntax.edit(&InputEdit {
            start_byte: at,
            old_end_byte: at,
            new_end_byte: at + inserted.len(),
            start_position: point(at),
            old_end_position: point(at),
            new_end_position: point(at + inserted.len()),
        });
        syntax.reparse(&rope);
        assert_eq!(syntax.symbols(&rope).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["A", "M", "N"]);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, &text, "N()"), Some(Token::Function));
    }

    #[test]
    fn symbols_carry_kind_container_and_position() {
        let symbols = extract_symbols(Language::CSharp, SOURCE);
        let find = |name: &str| symbols.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} missing: {symbols:?}"));

        let service = find("UserService");
        assert_eq!((service.kind, service.container.as_str(), service.line, service.depth), (SymbolKind::Class, "App.Services", 6, 0));
        let register = find("RegisterUser");
        assert_eq!((register.kind, register.container.as_str(), register.line, register.depth), (SymbolKind::Method, "App.Services.UserService", 15, 1));
        assert_eq!(find("_retryCount").kind, SymbolKind::Field);
        assert_eq!(find("DisplayName").kind, SymbolKind::Property);
        assert_eq!(find("Changed").kind, SymbolKind::Event);
        assert_eq!((find("Fast").kind, find("Fast").container.as_str()), (SymbolKind::EnumMember, "App.Services.UserService.Mode"));
        assert_eq!(find("Customer").kind, SymbolKind::Record);
        assert_eq!(find("IService").kind, SymbolKind::Interface);
        assert!(symbols.iter().any(|s| s.kind == SymbolKind::Constructor && s.name == "UserService"));
    }

    #[test]
    fn html_vue_and_css_are_coloured_and_listed() {
        let html = "<!DOCTYPE html>\n<html>\n<head><style>.title { color: red; }</style></head>\n<body class=\"main\">\n<script>\nfunction greet(name) { return 'hi ' + name; }\n</script>\n</body>\n</html>\n";
        let rope = Rope::from_str(html);
        let mut syntax = Syntax::new(Language::Html).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        let token_of = |needle: &str| spans.iter().find(|(r, _)| &html[r.clone()] == needle).map(|(_, t)| *t);
        assert_eq!(token_of("body"), Some(Token::Tag));
        assert_eq!(token_of("class"), Some(Token::Attribute));
        assert_eq!(token_of("function"), Some(Token::Keyword), "the script is coloured as JavaScript: {spans:?}");
        assert_eq!(token_of("color"), Some(Token::Property), "the style is coloured as CSS");
        let symbols = syntax.symbols(&rope);
        assert_eq!(symbols.iter().map(|s| (s.name.as_str(), s.line)).collect::<Vec<_>>(), vec![("greet", 6)]);

        let vue = "<template>\n  <button @click=\"add\">{{ count }}</button>\n</template>\n<script setup lang=\"ts\">\nconst count = ref(0)\nfunction add(): void { count.value++ }\n</script>\n";
        let rope = Rope::from_str(vue);
        let mut syntax = Syntax::new(Language::Vue).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert!(spans.iter().any(|(r, t)| &vue[r.clone()] == "@click" && *t == Token::Keyword), "{spans:?}");
        assert!(syntax.symbols(&rope).iter().any(|s| s.name == "add" && s.line == 6));

        let css = ".card, #main > p { margin: 0 }\n@media (max-width: 600px) {\n  .card { display: none }\n}\n@keyframes spin { from { opacity: 0 } }\n";
        let names: Vec<(String, usize)> = extract_symbols(Language::Css, css).into_iter().map(|s| (s.name, s.depth)).collect();
        assert_eq!(names, vec![(".card, #main > p".into(), 0), ("@media (max-width: 600px)".into(), 0), (".card".into(), 1), ("@keyframes spin".into(), 0)]);
        assert_eq!(Language::from_path(Path::new("App.vue")), Language::Vue);
        assert_eq!(Language::from_path(Path::new("site.scss")), Language::Css);
    }

    #[test]
    fn structure_details_show_parameters_and_types() {
        let detailed = extract_symbols_with_details(Language::CSharp, SOURCE);
        let detail = |name: &str| detailed.iter().find(|(s, _)| s.name == name).map(|(_, d)| d.clone()).unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(detail("_retryCount"), " : int");
        assert_eq!(detail("UserService"), "", "types have no detail");
        assert!(detail("RegisterUser").starts_with('('), "{}", detail("RegisterUser"));
        assert!(detail("DisplayName").starts_with(" : "), "{}", detail("DisplayName"));
        let python = extract_symbols_with_details(Language::Python, "def area(width: float, height: float) -> float:\n    return width * height\n");
        assert_eq!(python[0].1, "(width: float, height: float) : float");
        let rust = extract_symbols_with_details(Language::Rust, "pub fn add(a: i32, b: i32) -> i32 { a + b }\nstruct P { x: f64 }\n");
        assert_eq!(rust.iter().find(|(s, _)| s.name == "add").map(|(_, d)| d.as_str()), Some("(a: i32, b: i32) : i32"));
    }

    #[test]
    fn enclosing_scopes_are_found_for_sticky_lines() {
        let rope = Rope::from_str(SOURCE);
        let mut syntax = Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let line_of = |needle: &str| SOURCE[..SOURCE.find(needle).unwrap()].matches('\n').count();
        // Inside RegisterUser's body: the class header (not its doc comment) and the method header.
        let inside = line_of("Console.WriteLine(message)");
        let scopes = syntax.scopes_at(&rope, inside);
        let headers: Vec<usize> = scopes.iter().map(|s| s.0).collect();
        assert_eq!(headers, [line_of("public class UserService"), line_of("public void RegisterUser")]);
        assert!(scopes.iter().all(|(start, end)| start < &inside && end >= &inside));
        // At the top level there is nothing to pin.
        assert!(syntax.scopes_at(&rope, 0).is_empty());
    }

    #[test]
    fn json_and_xml_are_highlighted() {
        let json = r#"{ "name": "demo", "count": 3, "ok": true }"#;
        let rope = Rope::from_str(json);
        let mut syntax = Syntax::new(Language::Json).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, json, "\"demo\""), Some(Token::String));
        assert_eq!(token_at(&spans, json, "3,"), Some(Token::Number));

        let xml = r#"<Project Sdk="Microsoft.NET.Sdk"><!-- note --><TargetFramework>net10.0</TargetFramework></Project>"#;
        let rope = Rope::from_str(xml);
        let mut syntax = Syntax::new(Language::Xml).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert_eq!(token_at(&spans, xml, "Project Sdk"), Some(Token::Tag));
        assert_eq!(token_at(&spans, xml, "\"Microsoft.NET.Sdk\""), Some(Token::String));
        assert_eq!(token_at(&spans, xml, "<!-- note"), Some(Token::Comment));

        assert_eq!(Language::from_path(Path::new("App.csproj")), Language::Xml);
        assert_eq!(Language::from_path(Path::new("Program.CS")), Language::CSharp);
        assert_eq!(Language::from_path(Path::new("notes.txt")), Language::Plain);
        assert!(Syntax::new(Language::Plain).is_none());
    }
    const RUST: &str = r#"use std::fmt;

/// A point.
pub struct Point { pub x: i32, y: i32 }

pub enum Shape { Circle(f64), Square }

pub trait Area { fn area(&self) -> f64; }

impl Area for Point {
    fn area(&self) -> f64 { 0.0 }
}

mod geometry {
    pub const ORIGIN: i32 = 0;
    pub fn distance() -> f64 { 1.0 }
}

fn main() {
    let p = Point { x: 1, y: 2 }; // comment
    println!("{}", "text");
}
"#;

    const GO: &str = r#"package main

import "fmt"

const Answer, Other = 42, 43

type Server struct {
	Name string
	port int
}

type Handler interface {
	Serve(s *Server) error
}

func (s *Server) Start() error { return nil }

func main() {
	fmt.Println("hello") // greet
}
"#;

    const TYPESCRIPT: &str = r#"import { x } from "./x";

export interface Shape { area(): number; name: string }

export type Id = string;

export enum Color { Red, Green = 2 }

export class Circle implements Shape {
    radius = 1;
    constructor(public name: string) {}
    area(): number { return 3.14; }
}

export const MAX_SIZE = 10;
const helper = (a: number) => a * 2;
function main(): void { console.log("hi"); }
"#;

    const CPP: &str = r#"#include <vector>
#define MAX_ITEMS 10

namespace app {

class Widget {
public:
    Widget();
    void draw() const;
private:
    int width_;
};

struct Point { int x; int y; };

enum Mode { Fast, Slow };

void Widget::draw() const {
    // paint
}

int helper(int a) { return a * 2; }

}
"#;

    fn names(symbols: &[Symbol]) -> Vec<(String, SymbolKind, String)> {
        symbols.iter().map(|s| (s.name.clone(), s.kind, s.container.clone())).collect()
    }

    fn has(symbols: &[Symbol], name: &str, kind: SymbolKind, container: &str) -> bool {
        symbols.iter().any(|s| s.name == name && s.kind == kind && s.container == container)
    }

    fn highlighted(language: Language, source: &str) -> Vec<(Range<usize>, Token)> {
        let rope = Rope::from_str(source);
        let mut syntax = Syntax::new(language).unwrap_or_else(|| panic!("no grammar for {language:?}"));
        syntax.reparse(&rope);
        syntax.highlights(&rope, 0..rope.len_bytes())
    }

    #[test]
    fn rust_symbols_and_highlights() {
        let symbols = extract_symbols(Language::Rust, RUST);
        let all = names(&symbols);
        assert!(has(&symbols, "Point", SymbolKind::Struct, ""), "{all:?}");
        assert!(has(&symbols, "x", SymbolKind::Field, "Point"), "{all:?}");
        assert!(has(&symbols, "Shape", SymbolKind::Enum, ""), "{all:?}");
        assert!(has(&symbols, "Circle", SymbolKind::EnumMember, "Shape"), "{all:?}");
        assert!(has(&symbols, "Area", SymbolKind::Interface, ""), "{all:?}");
        assert!(has(&symbols, "area", SymbolKind::Method, "Area"), "{all:?}");
        assert!(has(&symbols, "area", SymbolKind::Method, "Point"), "{all:?}");
        assert!(has(&symbols, "geometry", SymbolKind::Module, ""), "{all:?}");
        assert!(has(&symbols, "ORIGIN", SymbolKind::Constant, "geometry"), "{all:?}");
        assert!(has(&symbols, "distance", SymbolKind::Function, "geometry"), "{all:?}");
        assert!(has(&symbols, "main", SymbolKind::Function, ""), "{all:?}");

        let spans = highlighted(Language::Rust, RUST);
        assert_eq!(token_at(&spans, RUST, "pub struct"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, RUST, "\"text\""), Some(Token::String));
        assert_eq!(token_at(&spans, RUST, "// comment"), Some(Token::Comment));
        assert_eq!(token_at(&spans, RUST, "area(&self) -> f64 {"), Some(Token::Function));
    }

    #[test]
    fn go_symbols_and_highlights() {
        let symbols = extract_symbols(Language::Go, GO);
        let all = names(&symbols);
        assert!(has(&symbols, "Answer", SymbolKind::Constant, ""), "{all:?}");
        assert!(has(&symbols, "Other", SymbolKind::Constant, ""), "{all:?}");
        assert!(has(&symbols, "Server", SymbolKind::Struct, ""), "{all:?}");
        assert!(has(&symbols, "Name", SymbolKind::Field, "Server"), "{all:?}");
        assert!(has(&symbols, "Handler", SymbolKind::Interface, ""), "{all:?}");
        assert!(has(&symbols, "Serve", SymbolKind::Method, "Handler"), "{all:?}");
        assert!(has(&symbols, "Start", SymbolKind::Method, "Server"), "{all:?}");
        assert!(has(&symbols, "main", SymbolKind::Function, ""), "{all:?}");

        let spans = highlighted(Language::Go, GO);
        assert_eq!(token_at(&spans, GO, "func main"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, GO, "\"hello\""), Some(Token::String));
        assert_eq!(token_at(&spans, GO, "// greet"), Some(Token::Comment));
    }

    #[test]
    fn typescript_and_javascript_symbols_and_highlights() {
        let symbols = extract_symbols(Language::TypeScript, TYPESCRIPT);
        let all = names(&symbols);
        assert!(has(&symbols, "Shape", SymbolKind::Interface, ""), "{all:?}");
        assert!(has(&symbols, "area", SymbolKind::Method, "Shape"), "{all:?}");
        assert!(has(&symbols, "Id", SymbolKind::TypeAlias, ""), "{all:?}");
        assert!(has(&symbols, "Color", SymbolKind::Enum, ""), "{all:?}");
        assert!(has(&symbols, "Red", SymbolKind::EnumMember, "Color"), "{all:?}");
        assert!(has(&symbols, "Green", SymbolKind::EnumMember, "Color"), "{all:?}");
        assert!(has(&symbols, "Circle", SymbolKind::Class, ""), "{all:?}");
        assert!(has(&symbols, "radius", SymbolKind::Field, "Circle"), "{all:?}");
        assert!(has(&symbols, "constructor", SymbolKind::Constructor, "Circle"), "{all:?}");
        assert!(has(&symbols, "area", SymbolKind::Method, "Circle"), "{all:?}");
        assert!(has(&symbols, "MAX_SIZE", SymbolKind::Constant, ""), "{all:?}");
        assert!(has(&symbols, "helper", SymbolKind::Function, ""), "{all:?}");
        assert!(has(&symbols, "main", SymbolKind::Function, ""), "{all:?}");

        let spans = highlighted(Language::TypeScript, TYPESCRIPT);
        assert_eq!(token_at(&spans, TYPESCRIPT, "export interface"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, TYPESCRIPT, "\"hi\""), Some(Token::String));

        let js = "export class A { run() { return `x`; } }\nconst f = () => 1; // note\n";
        let symbols = extract_symbols(Language::JavaScript, js);
        assert!(has(&symbols, "A", SymbolKind::Class, "") && has(&symbols, "run", SymbolKind::Method, "A") && has(&symbols, "f", SymbolKind::Function, ""), "{:?}", names(&symbols));
        let spans = highlighted(Language::JavaScript, js);
        assert_eq!(token_at(&spans, js, "// note"), Some(Token::Comment));
        assert!(Syntax::new(Language::Tsx).is_some());
    }

    #[test]
    fn cpp_symbols_and_highlights() {
        let symbols = extract_symbols(Language::Cpp, CPP);
        let all = names(&symbols);
        assert!(has(&symbols, "MAX_ITEMS", SymbolKind::Constant, ""), "{all:?}");
        assert!(has(&symbols, "app", SymbolKind::Module, ""), "{all:?}");
        assert!(has(&symbols, "Widget", SymbolKind::Class, "app"), "{all:?}");
        assert!(has(&symbols, "draw", SymbolKind::Method, "app.Widget"), "{all:?}");
        assert!(has(&symbols, "width_", SymbolKind::Field, "app.Widget"), "{all:?}");
        assert!(has(&symbols, "Point", SymbolKind::Struct, "app"), "{all:?}");
        assert!(has(&symbols, "Mode", SymbolKind::Enum, "app"), "{all:?}");
        assert!(has(&symbols, "Fast", SymbolKind::EnumMember, "app.Mode"), "{all:?}");
        assert!(has(&symbols, "helper", SymbolKind::Function, "app"), "{all:?}");

        let spans = highlighted(Language::Cpp, CPP);
        assert_eq!(token_at(&spans, CPP, "class Widget"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, CPP, "// paint"), Some(Token::Comment));
        let c = "#include <stdio.h>\nint main(void) { printf(\"hi\"); return 0; }\n";
        assert!(has(&extract_symbols(Language::C, c), "main", SymbolKind::Function, ""));
        assert_eq!(token_at(&highlighted(Language::C, c), c, "\"hi\""), Some(Token::String));
    }

    #[test]
    fn data_files_are_highlighted_and_report_syntax_errors() {
        let yaml = "name: build\non:\n  push:\n    branches: [main]\nenabled: true # flag\n";
        let spans = highlighted(Language::Yaml, yaml);
        assert_eq!(token_at(&spans, yaml, "name:"), Some(Token::Property));
        assert_eq!(token_at(&spans, yaml, "# flag"), Some(Token::Comment));
        let toml = "[package]\nname = \"demo\"\nversion = 1\n";
        let spans = highlighted(Language::Toml, toml);
        assert_eq!(token_at(&spans, toml, "\"demo\""), Some(Token::String));

        let broken = "{ \"a\": 1, \"b\": }";
        let rope = Rope::from_str(broken);
        let mut syntax = Syntax::new(Language::Json).unwrap();
        syntax.reparse(&rope);
        assert!(!syntax.syntax_errors(10).is_empty());
        let errors = |language: Language, text: &str| {
            let mut syntax = Syntax::new(language).unwrap();
            syntax.reparse(&Rope::from_str(text));
            syntax.syntax_errors(10).into_iter().map(|(row, column, _, _, message)| (row, column, message)).collect::<Vec<_>>()
        };
        // Errors over several lines point where the problem is, not at the top of the file.
        assert_eq!(errors(Language::Yaml, "server:\n  port: 8080\n  hosts:\n    - alpha\n  bad: [unclosed\n"), [(4, 7, "Unclosed '['".to_string())]);
        assert_eq!(errors(Language::Yaml, "a: 1\n b: 2\n"), [(1, 0, "Syntax error".to_string())]);
        let fine = Rope::from_str("{ \"a\": [1, 2] }");
        let mut syntax = Syntax::new(Language::Json).unwrap();
        syntax.reparse(&fine);
        assert!(syntax.syntax_errors(10).is_empty());

        for (file, language) in [
            ("main.rs", Language::Rust),
            ("main.go", Language::Go),
            ("app.jsx", Language::JavaScript),
            ("index.ts", Language::TypeScript),
            ("view.tsx", Language::Tsx),
            ("lib.c", Language::C),
            ("lib.hpp", Language::Cpp),
            ("ci.yml", Language::Yaml),
            ("Cargo.lock", Language::Toml),
            ("tsconfig.json", Language::Json),
            ("app.py", Language::Python),
            ("schema.sql", Language::Sql),
            ("greet.proto", Language::Proto),
            ("Api.http", Language::Http),
            ("calls.rest", Language::Http),
        ] {
            assert_eq!(Language::from_path(Path::new(file)), language, "{file}");
            assert!(Syntax::new(language).is_some(), "{file}");
        }
    }

    const PYTHON: &str = r#"import os

MAX_ITEMS = 10

@dataclass
class Shape(Base):
    sides = 0

    def __init__(self, name: str):
        self.name = name

    @property
    def area(self) -> float:
        return 0.0  # none

def main():
    print("hello")
"#;

    #[test]
    fn python_symbols_and_highlights() {
        let symbols = extract_symbols(Language::Python, PYTHON);
        let all = names(&symbols);
        assert!(has(&symbols, "MAX_ITEMS", SymbolKind::Constant, ""), "{all:?}");
        assert!(has(&symbols, "Shape", SymbolKind::Class, ""), "{all:?}");
        assert!(has(&symbols, "sides", SymbolKind::Field, "Shape"), "{all:?}");
        assert!(has(&symbols, "__init__", SymbolKind::Constructor, "Shape"), "{all:?}");
        assert!(has(&symbols, "area", SymbolKind::Method, "Shape"), "{all:?}");
        assert!(has(&symbols, "main", SymbolKind::Function, ""), "{all:?}");

        let spans = highlighted(Language::Python, PYTHON);
        assert_eq!(token_at(&spans, PYTHON, "import os"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, PYTHON, "class Shape"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, PYTHON, "Shape(Base)"), Some(Token::Type));
        assert_eq!(token_at(&spans, PYTHON, "main():"), Some(Token::Function));
        assert_eq!(token_at(&spans, PYTHON, "\"hello\""), Some(Token::String));
        assert_eq!(token_at(&spans, PYTHON, "# none"), Some(Token::Comment));
        assert_eq!(token_at(&spans, PYTHON, "self, name"), Some(Token::Keyword));
    }

    #[test]
    fn sql_is_coloured_and_its_tables_are_symbols() {
        let sql = "-- users\nCREATE TABLE IF NOT EXISTS \"users\" (id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT 'x');\nCREATE VIEW adults AS SELECT count(*) FROM users WHERE age >= 18 AND name = :name; /* done */\n";
        let spans = highlighted(Language::Sql, sql);
        assert!(spans.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        assert_eq!(token_at(&spans, sql, "-- users"), Some(Token::Comment));
        assert_eq!(token_at(&spans, sql, "CREATE TABLE"), Some(Token::Keyword));
        assert_eq!(token_at(&spans, sql, "\"users\""), Some(Token::Property));
        assert_eq!(token_at(&spans, sql, "INTEGER"), Some(Token::Type));
        assert_eq!(token_at(&spans, sql, "'x'"), Some(Token::String));
        assert_eq!(token_at(&spans, sql, "count(*)"), Some(Token::Function));
        assert_eq!(token_at(&spans, sql, "18"), Some(Token::Number));
        assert_eq!(token_at(&spans, sql, ":name"), Some(Token::Parameter));
        assert_eq!(token_at(&spans, sql, "/* done */"), Some(Token::Comment));
        // A window in the middle still knows it is inside the comment.
        let start = sql.find("done").unwrap();
        let rope = Rope::from_str(sql);
        let window = Syntax::new(Language::Sql).unwrap().highlights(&rope, start..start + 4);
        assert_eq!(window.first().map(|s| s.1), Some(Token::Comment));

        let symbols = extract_symbols(Language::Sql, sql);
        assert!(has(&symbols, "users", SymbolKind::Class, ""), "{:?}", names(&symbols));
        assert!(has(&symbols, "adults", SymbolKind::Interface, ""), "{:?}", names(&symbols));
    }

    #[test]
    fn sticky_scopes_work_in_other_languages() {
        let rope = Rope::from_str(RUST);
        let mut syntax = Syntax::new(Language::Rust).unwrap();
        syntax.reparse(&rope);
        let line_of = |needle: &str| RUST[..RUST.find(needle).unwrap()].matches('\n').count();
        let inside = line_of("println!");
        let headers: Vec<usize> = syntax.scopes_at(&rope, inside).iter().map(|s| s.0).collect();
        assert_eq!(headers, [line_of("fn main")]);
    }
}

