//! Colours of a program's console output (the Run tool window), as Rider's console shows it:
//! log levels (ASP.NET Core's `info:` / `warn:` / `fail:`, Serilog's `[12:00:00 INF]`, words
//! such as INFO or ERROR), exceptions and stack traces, timestamps, URLs and file locations
//! (clickable), strings, JSON keys, numbers, GUIDs, keywords and HTTP methods; and the ANSI
//! colours a program writes itself (then nothing else is guessed but the links).

use regex::Regex;
use std::ops::Range;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warning,
    Error,
    Critical,
}

impl Level {
    fn from_word(word: &str) -> Option<Level> {
        Some(match word {
            "trce" | "TRACE" | "VERBOSE" | "VRB" => Level::Trace,
            "dbug" | "DEBUG" | "DBG" | "debug" => Level::Debug,
            "info" | "INFO" | "INFORMATION" | "INF" => Level::Info,
            "warn" | "WARN" | "WARNING" | "WRN" | "warning" => Level::Warning,
            "fail" | "ERROR" | "ERR" | "error" => Level::Error,
            "crit" | "FATAL" | "CRITICAL" | "FTL" => Level::Critical,
            _ => return None,
        })
    }
}

/// A colour written by the program: an xterm palette index or RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnsiColor {
    Index(u8),
    Rgb(u8, u8, u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    /// A log level (`info`, `WRN`, `ERROR`…).
    Level(Level),
    Timestamp,
    /// The logger's category (`Microsoft.Hosting.Lifetime`).
    Category,
    ExceptionType,
    /// The method of a stack frame.
    Method,
    /// Secondary text: `at`, `in`, event ids, `--- End of stack trace ---`.
    Dim,
    Url,
    Location,
    String,
    /// A JSON key.
    Property,
    Number,
    /// `true`, `null`, HTTP methods.
    Keyword,
    /// GUIDs.
    Constant,
    Ansi(AnsiColor),
}

/// What a click on a span opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Url(String),
    /// A file, 1-based line and column (0 when not given).
    File { path: String, line: usize, column: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Span {
    /// Bytes of the text without escapes.
    pub range: Range<usize>,
    pub style: Style,
    pub link: Option<Link>,
}

/// Lines longer than this are shown without colours (they would cost too much per frame).
const LONGEST: usize = 4000;

/// The line without its ANSI escapes and its coloured spans, in order and not overlapping.
pub fn highlight(line: &str) -> (String, Vec<Span>) {
    let (text, ansi) = parse_ansi(line);
    if text.len() > LONGEST {
        return (text, ansi);
    }
    let mut spans = Spans { taken: ansi };
    let coloured = !spans.taken.is_empty();
    links(&text, &mut spans);
    if !coloured {
        guess(&text, &mut spans);
    }
    let mut spans = spans.taken;
    spans.sort_by_key(|s| s.range.start);
    (text, spans)
}

/// The text without ANSI escapes (to copy it).
pub fn strip(line: &str) -> String {
    parse_ansi(line).0
}

struct Spans {
    taken: Vec<Span>,
}

impl Spans {
    /// Adds a span unless it overlaps one already there; true when added.
    fn add(&mut self, range: Range<usize>, style: Style, link: Option<Link>) -> bool {
        if range.is_empty() || self.taken.iter().any(|s| s.range.start < range.end && range.start < s.range.end) {
            return false;
        }
        self.taken.push(Span { range, style, link });
        true
    }
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid pattern"))
}

/// URLs and file locations, which a click opens.
fn links(text: &str, spans: &mut Spans) {
    static FRAME_FILE: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    static MSBUILD: OnceLock<Regex> = OnceLock::new();
    static COLON: OnceLock<Regex> = OnceLock::new();
    // A stack frame's file: everything between " in " and ":line N" (paths may hold spaces).
    if let Some(c) = regex(&FRAME_FILE, r"^\s+at .+? in (.+?):line (\d+)\s*$").captures(text) {
        let (path, line) = (c.get(1).unwrap(), c.get(2).unwrap());
        spans.add(path.start()..line.end(), Style::Location, Some(Link::File { path: path.as_str().to_string(), line: line.as_str().parse().unwrap_or(1), column: 0 }));
    }
    for m in regex(&URL, r#"\b(?:https?|wss?)://[^\s"'<>()\[\]{}]+"#).find_iter(text) {
        let url = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
        spans.add(m.start()..m.start() + url.len(), Style::Url, Some(Link::Url(url.to_string())));
    }
    // MSBuild's `path(line,column)` and `path:line:column`.
    for c in regex(&MSBUILD, r#"((?:[A-Za-z]:)?[^\s:()"'<>|]*[\\/][^\s:()"'<>|]+\.\w+)\((\d+)(?:,(\d+))?\)"#).captures_iter(text) {
        let whole = c.get(0).unwrap();
        let column = c.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        spans.add(whole.range(), Style::Location, Some(Link::File { path: c[1].to_string(), line: c[2].parse().unwrap_or(1), column }));
    }
    let pattern = r#"((?:[A-Za-z]:)?[^\s:()"'<>|]*?[^\s:()"'<>|/\\]+\.(?:cs|fs|vb|razor|cshtml|csproj|ts|tsx|js|py|rs|go|cpp|cc|c|h|hpp|java|kt|json|xml|ya?ml|proto|sql|http)):(\d+)(?::(\d+))?"#;
    for c in regex(&COLON, pattern).captures_iter(text) {
        let whole = c.get(0).unwrap();
        let column = c.get(3).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        spans.add(whole.range(), Style::Location, Some(Link::File { path: c[1].to_string(), line: c[2].parse().unwrap_or(1), column }));
    }
}

/// The colours guessed from what the text looks like, the most specific first.
fn guess(text: &str, spans: &mut Spans) {
    static ASPNET: OnceLock<Regex> = OnceLock::new();
    static SERILOG: OnceLock<Regex> = OnceLock::new();
    static DIM_LINE: OnceLock<Regex> = OnceLock::new();
    static FRAME: OnceLock<Regex> = OnceLock::new();
    static TIMESTAMP: OnceLock<Regex> = OnceLock::new();
    static EXCEPTION: OnceLock<Regex> = OnceLock::new();
    static LEVEL: OnceLock<Regex> = OnceLock::new();
    static LEVEL_START: OnceLock<Regex> = OnceLock::new();
    static JSON_KEY: OnceLock<Regex> = OnceLock::new();
    static STRING: OnceLock<Regex> = OnceLock::new();
    static GUID: OnceLock<Regex> = OnceLock::new();
    static KEYWORD: OnceLock<Regex> = OnceLock::new();
    static NUMBER: OnceLock<Regex> = OnceLock::new();

    // ASP.NET Core's console logger: `info: Category[event id]`.
    if let Some(c) = regex(&ASPNET, r"^(trce|dbug|info|warn|fail|crit): ([^\[\s]+)(\[\d+\])?").captures(text) {
        let level = c.get(1).unwrap();
        spans.add(level.range(), Style::Level(Level::from_word(level.as_str()).unwrap_or(Level::Info)), None);
        spans.add(c.get(2).unwrap().range(), Style::Category, None);
        if let Some(id) = c.get(3) {
            spans.add(id.range(), Style::Dim, None);
        }
    }
    // Serilog's console sink: `[12:00:00 INF] …`.
    if let Some(c) = regex(&SERILOG, r"^\[(\d{1,2}:\d{2}:\d{2}(?:\.\d+)?) (VRB|DBG|INF|WRN|ERR|FTL)\]").captures(text) {
        spans.add(c.get(1).unwrap().range(), Style::Timestamp, None);
        let level = c.get(2).unwrap();
        spans.add(level.range(), Style::Level(Level::from_word(level.as_str()).unwrap_or(Level::Info)), None);
    }
    if regex(&DIM_LINE, r"^\s*--- .* ---\s*$").is_match(text) {
        spans.add(0..text.len(), Style::Dim, None);
        return;
    }
    // A stack frame: `   at Namespace.Type.Method(args) in path:line N`.
    if let Some(c) = regex(&FRAME, r"^(\s+)(at) ([^\s(]+)(\([^)]*\))?( in )?").captures(text) {
        spans.add(c.get(2).unwrap().range(), Style::Dim, None);
        spans.add(c.get(3).unwrap().range(), Style::Method, None);
        if let Some(arguments) = c.get(4) {
            spans.add(arguments.range(), Style::Dim, None);
        }
        if let Some(word) = c.get(5) {
            spans.add(word.range(), Style::Dim, None);
        }
    }
    for m in regex(&TIMESTAMP, r"\b\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:[.,]\d+)?(?:Z|[+-]\d{2}:?\d{2})?|\b\d{1,2}:\d{2}:\d{2}(?:[.,]\d+)?\b").find_iter(text) {
        spans.add(m.range(), Style::Timestamp, None);
    }
    for m in regex(&EXCEPTION, r"\b(?:[A-Za-z_]\w*\.)*[A-Za-z_]\w*Exception\b|\bUnhandled exception\b").find_iter(text) {
        spans.add(m.range(), Style::ExceptionType, None);
    }
    // Level words, near the start where loggers write them.
    if let Some(c) = regex(&LEVEL_START, r"^(error|warning|debug)\b").captures(text) {
        let word = c.get(1).unwrap();
        spans.add(word.range(), Style::Level(Level::from_word(word.as_str()).unwrap_or(Level::Info)), None);
    }
    for m in regex(&LEVEL, r"\b(?:TRACE|VERBOSE|DEBUG|INFO|INFORMATION|WARN|WARNING|ERROR|FATAL|CRITICAL|VRB|DBG|INF|WRN|ERR|FTL)\b").find_iter(text) {
        if m.start() > 80 {
            break;
        }
        if let Some(level) = Level::from_word(m.as_str()) {
            spans.add(m.range(), Style::Level(level), None);
        }
    }
    for c in regex(&JSON_KEY, r#"("(?:[^"\\]|\\.)*")\s*:"#).captures_iter(text) {
        spans.add(c.get(1).unwrap().range(), Style::Property, None);
    }
    for m in regex(&STRING, r#""(?:[^"\\]|\\.)*""#).find_iter(text) {
        spans.add(m.range(), Style::String, None);
    }
    for m in regex(&GUID, r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b").find_iter(text) {
        spans.add(m.range(), Style::Constant, None);
    }
    for m in regex(&KEYWORD, r"\b(?:true|false|null|True|False|GET|POST|PUT|PATCH|DELETE|HEAD|OPTIONS)\b").find_iter(text) {
        spans.add(m.range(), Style::Keyword, None);
    }
    for m in regex(&NUMBER, r"\b\d+(?:\.\d+)?(?:ms|s|KB|MB|GB|kB)?\b").find_iter(text) {
        // Not a part of a name or a version (`net8.0`, `1.2.3`).
        let before = text[..m.start()].chars().next_back();
        let mut after = text[m.end()..].chars();
        let version = after.next() == Some('.') && after.next().is_some_and(|c| c.is_alphanumeric());
        if before.is_some_and(|c| c == '.' || c == '_' || c.is_alphanumeric()) || version {
            continue;
        }
        spans.add(m.range(), Style::Number, None);
    }
}

/// The text without escapes, and the spans of the foreground colours they set.
fn parse_ansi(line: &str) -> (String, Vec<Span>) {
    if !line.contains('\u{1b}') && !line.contains('\r') {
        return (line.to_string(), Vec::new());
    }
    let mut text = String::with_capacity(line.len());
    let mut spans = Vec::new();
    let mut color: Option<AnsiColor> = None;
    let mut start = 0;
    let mut chars = line.char_indices().peekable();
    let close = |text: &str, spans: &mut Vec<Span>, color: Option<AnsiColor>, start: usize| {
        if let Some(color) = color {
            if start < text.len() {
                spans.push(Span { range: start..text.len(), style: Style::Ansi(color), link: None });
            }
        }
    };
    while let Some((_, ch)) = chars.next() {
        match ch {
            '\r' => {}
            '\u{1b}' => match chars.peek().map(|(_, c)| *c) {
                Some('[') => {
                    chars.next();
                    let mut params = String::new();
                    let mut last = None;
                    for (_, c) in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            last = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    if last == Some('m') {
                        let next = sgr(&params, color);
                        if next != color {
                            close(&text, &mut spans, color, start);
                            color = next;
                            start = text.len();
                        }
                    }
                }
                Some(']') => {
                    // An operating system command (window title…): up to BEL or ESC \.
                    chars.next();
                    while let Some((_, c)) = chars.next() {
                        if c == '\u{7}' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(' | ')') => {
                    chars.next();
                    chars.next();
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            _ => text.push(ch),
        }
    }
    close(&text, &mut spans, color, start);
    (text, spans)
}

/// The foreground colour after a Select Graphic Rendition sequence.
fn sgr(params: &str, mut color: Option<AnsiColor>) -> Option<AnsiColor> {
    let values: Vec<u16> = if params.is_empty() { vec![0] } else { params.split(';').map(|p| p.parse().unwrap_or(0)).collect() };
    let mut i = 0;
    while i < values.len() {
        match values[i] {
            0 | 39 => color = None,
            v @ 30..=37 => color = Some(AnsiColor::Index((v - 30) as u8)),
            v @ 90..=97 => color = Some(AnsiColor::Index((v - 90 + 8) as u8)),
            38 | 48 => {
                let foreground = values[i] == 38;
                match values.get(i + 1) {
                    Some(5) => {
                        if foreground {
                            color = values.get(i + 2).map(|v| AnsiColor::Index(*v as u8));
                        }
                        i += 2;
                    }
                    Some(2) => {
                        if foreground {
                            let channel = |k: usize| values.get(i + k).copied().unwrap_or(0) as u8;
                            color = Some(AnsiColor::Rgb(channel(2), channel(3), channel(4)));
                        }
                        i += 4;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }
    color
}

/// The RGB of an xterm palette index (16 to 255; the first 16 follow the theme).
pub fn xterm_rgb(index: u8) -> (u8, u8, u8) {
    match index {
        16..=231 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            (level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = 8 + (index - 232) * 10;
            (v, v, v)
        }
        _ => (192, 192, 192),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styled(line: &str) -> Vec<(String, Style)> {
        let (text, spans) = highlight(line);
        spans.iter().map(|s| (text[s.range.clone()].to_string(), s.style)).collect()
    }

    fn links_of(line: &str) -> Vec<Link> {
        highlight(line).1.into_iter().filter_map(|s| s.link).collect()
    }

    #[test]
    fn aspnet_log_lines() {
        let spans = styled("info: Microsoft.Hosting.Lifetime[14]");
        assert_eq!(spans[0], ("info".into(), Style::Level(Level::Info)));
        assert_eq!(spans[1], ("Microsoft.Hosting.Lifetime".into(), Style::Category));
        assert_eq!(spans[2], ("[14]".into(), Style::Dim));
        assert_eq!(styled("fail: Microsoft.AspNetCore.Server.Kestrel[13]")[0].1, Style::Level(Level::Error));
        assert_eq!(links_of("      Now listening on: http://localhost:5000."), [Link::Url("http://localhost:5000".into())]);
    }

    #[test]
    fn exceptions_and_stack_frames() {
        let spans = styled("System.InvalidOperationException: Sequence contains no elements");
        assert_eq!(spans[0], ("System.InvalidOperationException".into(), Style::ExceptionType));
        let frame = r"   at Demo.Program.Main(String[] args) in C:\Users\Jane Doe\Demo\Program.cs:line 42";
        let spans = styled(frame);
        assert!(spans.contains(&("at".into(), Style::Dim)));
        assert!(spans.contains(&("Demo.Program.Main".into(), Style::Method)));
        assert_eq!(links_of(frame), [Link::File { path: r"C:\Users\Jane Doe\Demo\Program.cs".into(), line: 42, column: 0 }]);
        assert_eq!(styled("   --- End of stack trace from previous location ---")[0].1, Style::Dim);
    }

    #[test]
    fn serilog_levels_values_and_locations() {
        let spans = styled("[12:01:02 WRN] Slow request GET /api/orders took 1250ms for 3fa85f64-5717-4562-b3fc-2c963f66afa6");
        assert_eq!(spans[0], ("12:01:02".into(), Style::Timestamp));
        assert_eq!(spans[1], ("WRN".into(), Style::Level(Level::Warning)));
        assert!(spans.contains(&("GET".into(), Style::Keyword)));
        assert!(spans.contains(&("1250ms".into(), Style::Number)));
        assert!(spans.contains(&("3fa85f64-5717-4562-b3fc-2c963f66afa6".into(), Style::Constant)));
        let json = styled(r#"{"name": "Ada", "active": true, "count": 3}"#);
        assert!(json.contains(&("\"name\"".into(), Style::Property)));
        assert!(json.contains(&("\"Ada\"".into(), Style::String)));
        assert!(json.contains(&("true".into(), Style::Keyword)));
        assert_eq!(links_of("src/Api/Startup.cs(12,5): warning CS0168"), [Link::File { path: "src/Api/Startup.cs".into(), line: 12, column: 5 }]);
        assert_eq!(links_of("see tests/test_api.py:31 for details"), [Link::File { path: "tests/test_api.py".into(), line: 31, column: 0 }]);
        assert!(styled("Version net8.0, 1.2.3 and v2 are not numbers here").iter().all(|(_, s)| *s != Style::Number));
    }

    #[test]
    fn ansi_colours_are_kept_and_escapes_removed() {
        let (text, spans) = highlight("\u{1b}[32mOK\u{1b}[0m done \u{1b}[38;2;255;0;0mred\u{1b}[39m\r");
        assert_eq!(text, "OK done red");
        assert_eq!(spans[0], Span { range: 0..2, style: Style::Ansi(AnsiColor::Index(2)), link: None });
        assert_eq!(spans[1], Span { range: 8..11, style: Style::Ansi(AnsiColor::Rgb(255, 0, 0)), link: None });
        assert_eq!(strip("\u{1b}]0;title\u{7}\u{1b}[1;94mready\u{1b}[m"), "ready");
        assert_eq!(xterm_rgb(196), (255, 0, 0));
        assert_eq!(xterm_rgb(244), (128, 128, 128));
    }
}
