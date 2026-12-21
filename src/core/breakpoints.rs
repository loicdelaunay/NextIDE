//! Breakpoints of a solution, as in Rider: line breakpoints with a condition, a hit count, a
//! log message (logpoints, which do not stop) and an enabled state; the exception filters
//! chosen and the watch expressions. Saved per solution (JSON in the settings).

use super::dap::Capabilities;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// What the adapter said of a breakpoint it was given.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Verification {
    /// Not sent to an adapter (no session, or disabled).
    #[default]
    Unknown,
    Verified,
    /// The adapter could not bind it: its reason ("No executable code at this line").
    Unverified(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Breakpoint {
    /// 1-based line.
    pub line: usize,
    pub enabled: bool,
    /// Stops only when this expression is true.
    pub condition: String,
    /// Hit count condition, as the adapter understands it ("5", ">= 5", "%2").
    pub hit_condition: String,
    /// Logged when reached, `{expression}` replaced by its value.
    pub log_message: String,
    /// Stop when reached. Unchecked, the breakpoint only logs (a logpoint).
    pub suspend: bool,
    /// Removed at the next stop (run to cursor); never saved.
    #[serde(skip)]
    pub temporary: bool,
    #[serde(skip)]
    pub status: Verification,
    /// The adapter's id for it, to match `breakpoint` events and `hitBreakpointIds`.
    #[serde(skip)]
    pub adapter_id: Option<i64>,
}

impl Default for Breakpoint {
    fn default() -> Self {
        Self { line: 1, enabled: true, condition: String::new(), hit_condition: String::new(), log_message: String::new(), suspend: true, temporary: false, status: Verification::Unknown, adapter_id: None }
    }
}

/// How a breakpoint is drawn in the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Line,
    Conditional,
    Logpoint,
    Disabled,
    /// Sent, but the adapter could not bind it.
    Unverified,
}

impl Breakpoint {
    pub fn at(line: usize) -> Self {
        Self { line, ..Self::default() }
    }

    pub fn is_logpoint(&self) -> bool {
        !self.suspend
    }

    pub fn kind(&self) -> Kind {
        if !self.enabled {
            Kind::Disabled
        } else if matches!(self.status, Verification::Unverified(_)) {
            Kind::Unverified
        } else if self.is_logpoint() {
            Kind::Logpoint
        } else if !self.condition.trim().is_empty() || !self.hit_condition.trim().is_empty() {
            Kind::Conditional
        } else {
            Kind::Line
        }
    }

    /// The message logged when reached: its own, or "Breakpoint reached: Program.cs:12" for
    /// a breakpoint that does not stop and has none.
    pub fn message(&self, path: &Path) -> String {
        if !self.log_message.trim().is_empty() {
            return self.log_message.clone();
        }
        if self.suspend {
            return String::new();
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        escape_braces(&format!("Breakpoint reached: {name}:{}", self.line))
    }

    /// The client logs the message itself on stop: the adapter has no logpoints, or the
    /// breakpoint both stops and logs (a DAP logpoint never stops).
    pub fn logs_locally(&self, path: &Path, caps: &Capabilities) -> bool {
        !self.message(path).is_empty() && (self.suspend || !caps.log_points)
    }

    /// The `SourceBreakpoint` sent in `setBreakpoints`, with only what the adapter supports.
    pub fn to_dap(&self, path: &Path, caps: &Capabilities) -> Value {
        let mut value = json!({ "line": self.line });
        if !self.condition.trim().is_empty() && caps.conditional_breakpoints {
            value["condition"] = json!(self.condition.trim());
        }
        if !self.hit_condition.trim().is_empty() && caps.hit_conditional_breakpoints {
            value["hitCondition"] = json!(self.hit_condition.trim());
        }
        if !self.suspend && caps.log_points {
            value["logMessage"] = json!(self.message(path));
        }
        value
    }

    /// One-line description for lists and tooltips.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if !self.condition.trim().is_empty() {
            parts.push(format!("when {}", self.condition.trim()));
        }
        if !self.hit_condition.trim().is_empty() {
            parts.push(format!("hit count {}", self.hit_condition.trim()));
        }
        if !self.log_message.trim().is_empty() {
            parts.push(format!("log \"{}\"", self.log_message.trim()));
        }
        if !self.suspend {
            parts.push("no suspend".into());
        }
        if !self.enabled {
            parts.push("disabled".into());
        }
        parts.join(" · ")
    }
}

fn escape_braces(text: &str) -> String {
    text.replace('{', "{{").replace('}', "}}")
}

/// A piece of a log message.
#[derive(Debug, Clone, PartialEq)]
pub enum Segment {
    Text(String),
    /// `{expression}`: replaced by its value.
    Expression(String),
}

/// Splits a log message into text and `{expressions}`; `{{` and `}}` are literal braces, and
/// braces inside an expression nest (`{new { a = 1 }}`, `{d["k"]}`).
pub fn parse_log_message(message: &str) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut text = String::new();
    let mut chars = message.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                text.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                text.push('}');
            }
            '{' => {
                let mut depth = 1;
                let mut expression = String::new();
                let mut quote: Option<char> = None;
                for ch in chars.by_ref() {
                    match (quote, ch) {
                        (Some(q), c) if c == q => quote = None,
                        (Some(_), _) => {}
                        (None, '"' | '\'') => quote = Some(ch),
                        (None, '{') => depth += 1,
                        (None, '}') => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    expression.push(ch);
                }
                if !text.is_empty() {
                    segments.push(Segment::Text(std::mem::take(&mut text)));
                }
                if depth == 0 && !expression.trim().is_empty() {
                    segments.push(Segment::Expression(expression.trim().to_string()));
                } else {
                    // Unclosed or empty: kept as typed.
                    segments.push(Segment::Text(format!("{{{expression}{}", if depth == 0 { "}" } else { "" })));
                }
            }
            other => text.push(other),
        }
    }
    if !text.is_empty() {
        segments.push(Segment::Text(text));
    }
    segments
}

/// The expressions of a log message, in order.
pub fn log_expressions(segments: &[Segment]) -> Vec<String> {
    segments.iter().filter_map(|s| if let Segment::Expression(e) = s { Some(e.clone()) } else { None }).collect()
}

/// The message with each expression replaced by its value (in the order of `log_expressions`).
pub fn format_log_message(segments: &[Segment], values: &[String]) -> String {
    let mut values = values.iter();
    segments
        .iter()
        .map(|segment| match segment {
            Segment::Text(text) => text.clone(),
            Segment::Expression(expression) => values.next().cloned().unwrap_or_else(|| format!("{{{expression}}}")),
        })
        .collect()
}

/// The breakpoints of a solution, by file, sorted by line.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Breakpoints {
    pub files: BTreeMap<PathBuf, Vec<Breakpoint>>,
}

impl Breakpoints {
    pub fn of(&self, path: &Path) -> &[Breakpoint] {
        self.files.get(path).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn get(&self, path: &Path, line: usize) -> Option<&Breakpoint> {
        self.of(path).iter().find(|b| b.line == line)
    }

    pub fn get_mut(&mut self, path: &Path, line: usize) -> Option<&mut Breakpoint> {
        self.files.get_mut(path)?.iter_mut().find(|b| b.line == line)
    }

    /// Adds or replaces the breakpoint of its line.
    pub fn set(&mut self, path: &Path, breakpoint: Breakpoint) {
        let list = self.files.entry(path.to_path_buf()).or_default();
        list.retain(|b| b.line != breakpoint.line);
        list.push(breakpoint);
        list.sort_by_key(|b| b.line);
    }

    /// A click in the gutter: removes the line's breakpoint, or adds a plain one. True when added.
    pub fn toggle(&mut self, path: &Path, line: usize) -> bool {
        if self.remove(path, line) {
            false
        } else {
            self.set(path, Breakpoint::at(line));
            true
        }
    }

    pub fn remove(&mut self, path: &Path, line: usize) -> bool {
        let Some(list) = self.files.get_mut(path) else { return false };
        let before = list.len();
        list.retain(|b| b.line != line);
        let removed = list.len() != before;
        if list.is_empty() {
            self.files.remove(path);
        }
        removed
    }

    pub fn clear(&mut self) {
        self.files.clear();
    }

    pub fn count(&self) -> usize {
        self.files.values().map(Vec::len).sum()
    }

    /// Every breakpoint, file by file, line by line.
    pub fn all(&self) -> Vec<(PathBuf, Breakpoint)> {
        self.files.iter().flat_map(|(path, list)| list.iter().map(move |b| (path.clone(), b.clone()))).collect()
    }

    /// The `setBreakpoints` payload of a file: its enabled breakpoints, in the order the
    /// adapter answers them.
    pub fn dap_breakpoints(&self, path: &Path, caps: &Capabilities) -> Vec<Value> {
        self.of(path).iter().filter(|b| b.enabled).map(|b| b.to_dap(path, caps)).collect()
    }

    /// Reads the `setBreakpoints` answer: one breakpoint object per enabled breakpoint sent.
    pub fn apply_response(&mut self, path: &Path, body: &Value) {
        let answers: Vec<Value> = body.get("breakpoints").and_then(Value::as_array).cloned().unwrap_or_default();
        let Some(list) = self.files.get_mut(path) else { return };
        let mut answers = answers.into_iter();
        for breakpoint in list.iter_mut() {
            if !breakpoint.enabled {
                breakpoint.status = Verification::Unknown;
                breakpoint.adapter_id = None;
                continue;
            }
            match answers.next() {
                Some(answer) => apply(breakpoint, &answer),
                None => breakpoint.status = Verification::Unknown,
            }
        }
    }

    /// A `breakpoint` event: the adapter verified (or moved) a breakpoint later.
    pub fn apply_event(&mut self, answer: &Value) {
        let Some(id) = answer.get("id").and_then(Value::as_i64) else { return };
        for breakpoint in self.files.values_mut().flatten() {
            if breakpoint.adapter_id == Some(id) {
                apply(breakpoint, answer);
            }
        }
    }

    /// Forgets what the last adapter said (the session ended).
    pub fn reset_status(&mut self) {
        for breakpoint in self.files.values_mut().flatten() {
            breakpoint.status = Verification::Unknown;
            breakpoint.adapter_id = None;
        }
    }

    /// The breakpoint an adapter id refers to.
    pub fn by_adapter_id(&self, id: i64) -> Option<(PathBuf, Breakpoint)> {
        self.files.iter().find_map(|(path, list)| list.iter().find(|b| b.adapter_id == Some(id)).map(|b| (path.clone(), b.clone())))
    }

    /// Removes the temporary breakpoints (run to cursor). Returns the files that had one.
    pub fn remove_temporary(&mut self) -> Vec<PathBuf> {
        let mut touched = Vec::new();
        for (path, list) in self.files.iter_mut() {
            let before = list.len();
            list.retain(|b| !b.temporary);
            if list.len() != before {
                touched.push(path.clone());
            }
        }
        self.files.retain(|_, list| !list.is_empty());
        touched
    }
}

fn apply(breakpoint: &mut Breakpoint, answer: &Value) {
    if let Some(id) = answer.get("id").and_then(Value::as_i64) {
        breakpoint.adapter_id = Some(id);
    }
    let verified = answer.get("verified").and_then(Value::as_bool).unwrap_or(false);
    breakpoint.status = if verified {
        Verification::Verified
    } else {
        let message = answer.get("message").and_then(Value::as_str).unwrap_or("").to_string();
        Verification::Unverified(if message.is_empty() { "The debugger could not bind this breakpoint yet.".into() } else { message })
    };
}

/// A saved line breakpoint: a bare line number (plain breakpoint) or the whole object.
#[derive(Deserialize)]
#[serde(untagged)]
enum Saved {
    Line(usize),
    Full(Breakpoint),
}

/// What is saved per solution: breakpoints (paths relative to the solution folder when
/// inside it), exception filters chosen, watch expressions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DebugState {
    #[serde(skip)]
    pub breakpoints: Breakpoints,
    /// Exception filter id → on/off, as chosen; filters not listed use the adapter's default.
    pub exception_filters: BTreeMap<String, bool>,
    pub watches: Vec<String>,
    /// The filters the last adapter offered (id, label, default), listed before a session.
    pub known_filters: Vec<(String, String, bool)>,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct SavedState {
    breakpoints: BTreeMap<String, Vec<Value>>,
    exception_filters: BTreeMap<String, bool>,
    watches: Vec<String>,
    known_filters: Vec<(String, String, bool)>,
}

impl DebugState {
    /// Reads the saved JSON; unreadable parts are skipped (a newer or damaged format).
    pub fn from_json(text: &str, root: &Path) -> Self {
        let Ok(saved) = serde_json::from_str::<SavedState>(text) else { return Self::default() };
        let mut breakpoints = Breakpoints::default();
        for (file, list) in saved.breakpoints {
            let path = if Path::new(&file).is_absolute() { PathBuf::from(&file) } else { root.join(&file) };
            for value in list {
                let breakpoint = match serde_json::from_value::<Saved>(value) {
                    Ok(Saved::Line(line)) => Breakpoint::at(line),
                    Ok(Saved::Full(breakpoint)) => breakpoint,
                    Err(_) => continue,
                };
                if breakpoint.line > 0 {
                    breakpoints.set(&path, breakpoint);
                }
            }
        }
        Self { breakpoints, exception_filters: saved.exception_filters, watches: saved.watches, known_filters: saved.known_filters }
    }

    pub fn to_json(&self, root: &Path) -> String {
        let mut saved = SavedState { exception_filters: self.exception_filters.clone(), watches: self.watches.clone(), known_filters: self.known_filters.clone(), ..Default::default() };
        for (path, list) in &self.breakpoints.files {
            let key = path.strip_prefix(root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| path.to_string_lossy().to_string());
            let values: Vec<Value> = list
                .iter()
                .filter(|b| !b.temporary)
                .map(|b| {
                    // A plain breakpoint is saved as its line number.
                    let plain = b.enabled && b.suspend && b.condition.is_empty() && b.hit_condition.is_empty() && b.log_message.is_empty();
                    if plain { json!(b.line) } else { serde_json::to_value(b).unwrap_or(Value::Null) }
                })
                .collect();
            if !values.is_empty() {
                saved.breakpoints.insert(key, values);
            }
        }
        serde_json::to_string(&saved).unwrap_or_default()
    }

    /// The exception filters to send: the ones chosen on, and the adapter's defaults not
    /// chosen either way.
    pub fn enabled_filters(&self, caps: &Capabilities) -> Vec<String> {
        caps.exception_filters.iter().filter(|f| self.exception_filters.get(&f.id).copied().unwrap_or(f.default)).map(|f| f.id.clone()).collect()
    }
}

/// Values of the expressions of a log message, gathered as the answers come.
#[derive(Debug, Clone, Default)]
pub struct PendingLog {
    pub segments: Vec<Segment>,
    pub values: HashMap<usize, String>,
    pub expected: usize,
}

impl PendingLog {
    pub fn new(message: &str) -> Self {
        let segments = parse_log_message(message);
        let expected = log_expressions(&segments).len();
        Self { segments, values: HashMap::new(), expected }
    }

    pub fn complete(&self) -> bool {
        self.values.len() >= self.expected
    }

    pub fn text(&self) -> String {
        let values: Vec<String> = (0..self.expected).map(|i| self.values.get(&i).cloned().unwrap_or_default()).collect();
        format_log_message(&self.segments, &values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(conditional: bool, hit: bool, logs: bool) -> Capabilities {
        Capabilities { conditional_breakpoints: conditional, hit_conditional_breakpoints: hit, log_points: logs, ..Default::default() }
    }

    #[test]
    fn log_messages_are_split_into_text_and_expressions() {
        assert_eq!(parse_log_message("total = {total}, items: {len(stock.items)}!"), vec![
            Segment::Text("total = ".into()),
            Segment::Expression("total".into()),
            Segment::Text(", items: ".into()),
            Segment::Expression("len(stock.items)".into()),
            Segment::Text("!".into()),
        ]);
        assert_eq!(parse_log_message("{{literal}} {x}"), vec![Segment::Text("{literal} ".into()), Segment::Expression("x".into())]);
        assert_eq!(parse_log_message("{new { a = 1 }} {d[\"}\"]}"), vec![Segment::Expression("new { a = 1 }".into()), Segment::Text(" ".into()), Segment::Expression("d[\"}\"]".into())]);
        assert_eq!(parse_log_message("open {x"), vec![Segment::Text("open ".into()), Segment::Text("{x".into())]);
        assert_eq!(parse_log_message("{} {  }"), vec![Segment::Text("{}".into()), Segment::Text(" ".into()), Segment::Text("{  }".into())]);
        let segments = parse_log_message("a={a} b={b}");
        assert_eq!(log_expressions(&segments), ["a", "b"]);
        assert_eq!(format_log_message(&segments, &["1".into(), "\"two\"".into()]), "a=1 b=\"two\"");
        assert_eq!(format_log_message(&segments, &["1".into()]), "a=1 b={b}");
        let mut pending = PendingLog::new("n={n}");
        assert!(!pending.complete());
        pending.values.insert(0, "3".into());
        assert!(pending.complete());
        assert_eq!(pending.text(), "n=3");
    }

    #[test]
    fn breakpoints_follow_the_adapter_capabilities() {
        let path = Path::new("/src/Program.cs");
        let mut b = Breakpoint { line: 12, condition: "i > 3".into(), hit_condition: ">= 2".into(), ..Breakpoint::default() };
        assert_eq!(b.kind(), Kind::Conditional);
        assert_eq!(b.to_dap(path, &caps(true, true, true)), json!({ "line": 12, "condition": "i > 3", "hitCondition": ">= 2" }));
        assert_eq!(b.to_dap(path, &caps(false, false, true)), json!({ "line": 12 }));
        assert!(!b.logs_locally(path, &caps(true, true, true)));

        // A logpoint: the adapter logs it, or the client does when the adapter cannot.
        b.suspend = false;
        b.log_message = "i = {i}".into();
        assert_eq!(b.kind(), Kind::Logpoint);
        assert_eq!(b.to_dap(path, &caps(true, true, true))["logMessage"], "i = {i}");
        assert!(!b.logs_locally(path, &caps(true, true, true)));
        assert!(b.to_dap(path, &caps(true, true, false)).get("logMessage").is_none());
        assert!(b.logs_locally(path, &caps(true, true, false)));
        // No message and no suspend: a default message.
        b.log_message.clear();
        assert_eq!(b.message(path), "Breakpoint reached: Program.cs:12");
        // Stops and logs: the client logs (a DAP logpoint never stops).
        let both = Breakpoint { line: 3, log_message: "here".into(), ..Breakpoint::default() };
        assert!(both.logs_locally(path, &caps(true, true, true)));
        assert!(both.to_dap(path, &caps(true, true, true)).get("logMessage").is_none());

        b.enabled = false;
        assert_eq!(b.kind(), Kind::Disabled);
        assert_eq!(Breakpoint { status: Verification::Unverified("no code".into()), ..Breakpoint::at(4) }.kind(), Kind::Unverified);
    }

    #[test]
    fn the_store_tracks_verification_and_temporary_breakpoints() {
        let path = PathBuf::from("/src/Program.cs");
        let mut store = Breakpoints::default();
        assert!(store.toggle(&path, 9));
        assert!(store.toggle(&path, 4));
        store.set(&path, Breakpoint { line: 7, enabled: false, ..Breakpoint::default() });
        assert_eq!(store.of(&path).iter().map(|b| b.line).collect::<Vec<_>>(), [4, 7, 9]);
        assert_eq!(store.dap_breakpoints(&path, &Capabilities::default()), [json!({ "line": 4 }), json!({ "line": 9 })]);

        store.apply_response(&path, &json!({ "breakpoints": [{ "id": 1, "verified": true, "line": 4 }, { "id": 2, "verified": false, "message": "No code at line 9" }] }));
        assert_eq!(store.get(&path, 4).unwrap().status, Verification::Verified);
        assert_eq!(store.get(&path, 9).unwrap().status, Verification::Unverified("No code at line 9".into()));
        assert_eq!(store.get(&path, 7).unwrap().status, Verification::Unknown);
        store.apply_event(&json!({ "id": 2, "verified": true }));
        assert_eq!(store.get(&path, 9).unwrap().status, Verification::Verified);
        assert_eq!(store.by_adapter_id(1).map(|(_, b)| b.line), Some(4));

        store.set(&path, Breakpoint { line: 20, temporary: true, ..Breakpoint::default() });
        assert_eq!(store.remove_temporary(), std::slice::from_ref(&path));
        assert!(store.get(&path, 20).is_none());
        assert!(!store.toggle(&path, 4));
        assert_eq!(store.count(), 2);
        store.reset_status();
        assert!(store.all().iter().all(|(_, b)| b.status == Verification::Unknown));
    }

    #[test]
    fn the_debug_state_round_trips_and_reads_plain_lines() {
        let root = Path::new("/work/Demo");
        let mut state = DebugState { watches: vec!["stock.total()".into()], known_filters: vec![("all".into(), "All exceptions".into(), false)], ..Default::default() };
        state.exception_filters.insert("all".into(), true);
        state.breakpoints.toggle(&root.join("App/Program.cs"), 5);
        state.breakpoints.set(&root.join("App/Program.cs"), Breakpoint { line: 9, condition: "x == 2".into(), ..Breakpoint::default() });
        state.breakpoints.set(Path::new("/elsewhere/Lib.cs"), Breakpoint { line: 3, suspend: false, log_message: "x={x}".into(), ..Breakpoint::default() });
        state.breakpoints.set(&root.join("App/Program.cs"), Breakpoint { line: 30, temporary: true, ..Breakpoint::default() });
        let json = state.to_json(root);
        assert!(json.contains("\"App/Program.cs\":[5,{"), "{json}");
        let read = DebugState::from_json(&json, root);
        assert_eq!((&read.watches, &read.known_filters), (&state.watches, &state.known_filters));
        assert_eq!(read.exception_filters, state.exception_filters);
        assert_eq!(read.breakpoints.of(&root.join("App/Program.cs")).iter().map(|b| (b.line, b.condition.as_str())).collect::<Vec<_>>(), [(5, ""), (9, "x == 2")]);
        assert_eq!(read.breakpoints.get(Path::new("/elsewhere/Lib.cs"), 3).map(|b| (b.suspend, b.log_message.as_str())), Some((false, "x={x}")));

        // Plain line numbers, unknown fields and damaged entries.
        let read = DebugState::from_json(r#"{"breakpoints":{"a.py":[3,"bad",{"line":8,"enabled":false,"future":1}]},"other":true}"#, root);
        assert_eq!(read.breakpoints.of(&root.join("a.py")).iter().map(|b| (b.line, b.enabled)).collect::<Vec<_>>(), [(3, true), (8, false)]);
        assert_eq!(DebugState::from_json("not json", root), DebugState::default());

        let caps = Capabilities { exception_filters: vec![
            crate::core::dap::ExceptionFilter { id: "all".into(), label: "All".into(), description: String::new(), default: false },
            crate::core::dap::ExceptionFilter { id: "user-unhandled".into(), label: "User-unhandled".into(), description: String::new(), default: true },
            crate::core::dap::ExceptionFilter { id: "raised".into(), label: "Raised".into(), description: String::new(), default: false },
        ], ..Default::default() };
        let mut state = DebugState::default();
        assert_eq!(state.enabled_filters(&caps), ["user-unhandled"]);
        state.exception_filters.insert("user-unhandled".into(), false);
        state.exception_filters.insert("all".into(), true);
        assert_eq!(state.enabled_filters(&caps), ["all"]);
    }
}
