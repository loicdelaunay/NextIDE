//! The JavaScript handlers of .http files (`> {% … %}` after a request, `< {% … %}` before
//! it), with the part of JetBrains' HTTP Client API that people use: `client.global.set/get/
//! clear/clearAll/isEmpty`, `client.test`, `client.assert`, `client.log`, `client.exit`,
//! `response.status`, `response.body` (parsed when JSON), `response.headers.valueOf/valuesOf`,
//! `response.contentType.mimeType/charset`, `request.variables.set/get`,
//! `request.environment.get`, `request.method`, `request.url`, `request.body`,
//! `request.headers`. The API is written in JavaScript (the prelude below) over an embedded
//! engine; values cross as JSON.

use super::httpfile::{HttpResponse, ResolvedRequest};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// `< {% … %}`: before the variables are replaced; `request.variables.set` works.
    PreRequest,
    /// `> {% … %}`: with the response.
    Response,
}

pub struct ScriptInput<'a> {
    pub phase: Phase,
    pub source: &'a str,
    pub globals: &'a [(String, String)],
    pub environment: &'a [(String, String)],
    /// The request: as written before it is sent, resolved after.
    pub request: &'a ResolvedRequest,
    pub response: Option<&'a HttpResponse>,
    pub timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptTest {
    pub name: String,
    pub passed: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptOutput {
    /// `client.global` changes in order: a value set, or `None` for a clear (`*`: all).
    pub globals: Vec<(String, Option<String>)>,
    /// `request.variables.set` in a pre-request script.
    pub request_variables: Vec<(String, String)>,
    pub tests: Vec<ScriptTest>,
    pub logs: Vec<String>,
    /// A syntax error, an exception outside `client.test`, the time limit.
    pub error: Option<String>,
}

impl ScriptOutput {
    /// Adds what a second script did (the response handler after the pre-request script).
    pub fn merge(&mut self, other: ScriptOutput) {
        self.globals.extend(other.globals);
        self.request_variables.extend(other.request_variables);
        self.tests.extend(other.tests);
        self.logs.extend(other.logs);
        if self.error.is_none() {
            self.error = other.error;
        }
    }

    pub fn failed_tests(&self) -> usize {
        self.tests.iter().filter(|t| !t.passed).count()
    }
}

/// The JetBrains API, in JavaScript. `__input` is the JSON of the request, response,
/// environment and globals; the script's effects are gathered in `__out`.
const PRELUDE: &str = r#"
var __in = JSON.parse(__input);
var __out = { globals: [], vars: [], tests: [], logs: [] };
var __g = {};
__in.globals.forEach(function (p) { __g[p[0]] = p[1]; });
var __vars = {};
var __exit = { nextideExit: true };
function __str(v) {
  if (v === undefined) return "undefined";
  if (v === null) return "null";
  if (typeof v === "object") { try { return JSON.stringify(v); } catch (e) { return String(v); } }
  return String(v);
}
function __headers(list) {
  return {
    valueOf: function (name) { var l = name.toLowerCase(); for (var i = 0; i < list.length; i++) if (list[i][0].toLowerCase() === l) return list[i][1]; return null; },
    valuesOf: function (name) { var l = name.toLowerCase(); return list.filter(function (h) { return h[0].toLowerCase() === l; }).map(function (h) { return h[1]; }); },
    findByName: function (name) { var v = this.valueOf(name); return v === null ? null : { name: name, value: v, getRawValue: function () { return v; }, tryGetSubstitutedValue: function () { return v; } }; },
    all: function () { return list.map(function (h) { return { name: h[0], value: h[1], getRawValue: function () { return h[1]; } }; }); }
  };
}
var client = {
  global: {
    set: function (name, value) { var s = __str(value); __g[name] = s; __out.globals.push([String(name), s]); },
    get: function (name) { return Object.prototype.hasOwnProperty.call(__g, name) ? __g[name] : null; },
    isEmpty: function () { return Object.keys(__g).length === 0; },
    clear: function (name) { delete __g[name]; __out.globals.push([String(name), null]); },
    clearAll: function () { __g = {}; __out.globals.push(["*", null]); }
  },
  test: function (name, fn) {
    try { fn(); __out.tests.push([String(name), true, ""]); }
    catch (e) { if (e === __exit) throw e; __out.tests.push([String(name), false, e && e.message !== undefined ? String(e.message) : __str(e)]); }
  },
  assert: function (condition, message) { if (!condition) throw new Error(message === undefined ? "Assertion failed" : __str(message)); },
  log: function () { __out.logs.push(Array.prototype.slice.call(arguments).map(__str).join(" ")); },
  exit: function () { throw __exit; }
};
var console = { log: client.log, info: client.log, warn: client.log, error: client.log, debug: client.log };
var __req = __in.request;
var request = {
  method: __req.method,
  url: { getRaw: function () { return __req.url; }, tryGetSubstituted: function () { return __req.url; }, toString: function () { return __req.url; } },
  body: { getRaw: function () { return __req.body; }, tryGetSubstituted: function () { return __req.body; }, toString: function () { return __req.body; } },
  headers: __headers(__req.headers),
  environment: { get: function (name) { return Object.prototype.hasOwnProperty.call(__in.environment, name) ? __in.environment[name] : null; } },
  variables: {
    set: function (name, value) { var s = __str(value); __vars[name] = s; __out.vars.push([String(name), s]); },
    get: function (name) { return Object.prototype.hasOwnProperty.call(__vars, name) ? __vars[name] : null; }
  }
};
var response = undefined;
if (__in.response) {
  var __r = __in.response;
  var __ct = __r.contentType || "";
  var __mime = __ct.split(";")[0].trim();
  var __charset = (__ct.match(/charset=([^;]+)/i) || [null, "utf-8"])[1].trim();
  var __body = __r.body;
  if (/json/i.test(__mime) || (__mime === "" && /^\s*[\[{]/.test(__body))) { try { __body = JSON.parse(__r.body); } catch (e) {} }
  response = { status: __r.status, body: __body, headers: __headers(__r.headers), contentType: { mimeType: __mime, charset: __charset } };
}
"#;

/// The JSON handed to the prelude.
fn input_json(input: &ScriptInput) -> String {
    let environment: serde_json::Map<String, serde_json::Value> = input.environment.iter().map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone()))).collect();
    let request = serde_json::json!({
        "method": input.request.method,
        "url": input.request.url,
        "body": input.request.body,
        "headers": input.request.headers.iter().map(|(k, v)| [k, v]).collect::<Vec<_>>(),
    });
    let response = input.response.map(|r| {
        let status: u16 = r.status.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
        serde_json::json!({
            "status": status,
            "body": r.body,
            "contentType": r.content_type(),
            "headers": r.headers.iter().map(|(k, v)| [k, v]).collect::<Vec<_>>(),
        })
    });
    serde_json::json!({
        "globals": input.globals.iter().map(|(k, v)| [k, v]).collect::<Vec<_>>(),
        "environment": environment,
        "request": request,
        "response": response,
    })
    .to_string()
}

/// Reads `JSON.stringify(__out)` back.
fn read_output(json: &str) -> ScriptOutput {
    let mut output = ScriptOutput::default();
    let Ok(value) = serde_json::from_str::<serde_json::Value>(json) else {
        output.error = Some("The script's results could not be read.".into());
        return output;
    };
    let list = |key: &str| value.get(key).and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let text = |v: &serde_json::Value| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
    for entry in list("globals") {
        if let (Some(name), Some(v)) = (entry.get(0), entry.get(1)) {
            output.globals.push((text(name), if v.is_null() { None } else { Some(text(v)) }));
        }
    }
    for entry in list("vars") {
        if let (Some(name), Some(v)) = (entry.get(0), entry.get(1)) {
            output.request_variables.push((text(name), text(v)));
        }
    }
    for entry in list("tests") {
        if let (Some(name), Some(passed), Some(message)) = (entry.get(0), entry.get(1), entry.get(2)) {
            output.tests.push(ScriptTest { name: text(name), passed: passed.as_bool().unwrap_or(false), message: text(message) });
        }
    }
    output.logs = list("logs").iter().map(text).collect();
    output
}

/// Runs a handler (blocking, at most `input.timeout`).
pub fn run(input: &ScriptInput) -> ScriptOutput {
    engine::run(&input_json(input), input.source, input.timeout)
}

mod engine {
    use super::{PRELUDE, ScriptOutput, read_output};
    use rquickjs::{Context, Ctx, Runtime};
    use std::time::{Duration, Instant};

    /// An exception as "TypeError: x is undefined (line 3)"; `offset` lines were added before
    /// the script.
    fn describe(ctx: &Ctx, error: rquickjs::Error, offset: i32) -> String {
        if let rquickjs::Error::Exception = error {
            let exception = ctx.catch();
            if let Some(object) = exception.as_object() {
                let message: Option<String> = object.get("message").ok();
                let name: Option<String> = object.get("name").ok();
                let line: Option<i32> = object.get("lineNumber").ok();
                if let Some(message) = message {
                    let name = name.unwrap_or_else(|| "Error".into());
                    return match line.map(|l| l - offset) {
                        Some(line) if line > 0 => format!("{name}: {message} (line {line})"),
                        _ => format!("{name}: {message}"),
                    };
                }
            }
            if let Some(text) = exception.as_string().and_then(|s| s.to_string().ok()) {
                return text;
            }
            return "The script threw an exception.".into();
        }
        error.to_string()
    }

    pub fn run(input: &str, source: &str, timeout: Duration) -> ScriptOutput {
        let mut output = ScriptOutput::default();
        let runtime = match Runtime::new() {
            Ok(runtime) => runtime,
            Err(error) => {
                output.error = Some(format!("The JavaScript engine could not start: {error}"));
                return output;
            }
        };
        runtime.set_memory_limit(64 * 1024 * 1024);
        runtime.set_max_stack_size(1024 * 1024);
        let started = Instant::now();
        runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() > timeout)));
        let context = match Context::full(&runtime) {
            Ok(context) => context,
            Err(error) => {
                output.error = Some(format!("The JavaScript engine could not start: {error}"));
                return output;
            }
        };
        context.with(|ctx| {
            let globals = ctx.globals();
            if let Err(error) = globals.set("__input", input) {
                output.error = Some(describe(&ctx, error, 0));
                return;
            }
            if let Err(error) = ctx.eval::<(), _>(PRELUDE) {
                output.error = Some(format!("Prelude: {}", describe(&ctx, error, 0)));
                return;
            }
            // The script runs in a function of its own, so `return` and local names work;
            // `client.exit()` ends it quietly.
            let wrapped = format!("(function () {{\ntry {{\n{source}\n}} catch (e) {{ if (e !== __exit) throw e; }}\n}})();");
            let failure = ctx.eval::<(), _>(wrapped).err().map(|error| {
                if started.elapsed() > timeout {
                    format!("The script was stopped after {} s.", timeout.as_secs())
                } else {
                    // The wrapper adds two lines before the script.
                    describe(&ctx, error, 2)
                }
            });
            match ctx.eval::<String, _>("JSON.stringify(__out)") {
                Ok(json) => output = read_output(&json),
                Err(error) => output.error = Some(describe(&ctx, error, 0)),
            }
            if failure.is_some() {
                output.error = failure;
            }
        });
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: &str, content_type: &str, body: &str) -> HttpResponse {
        HttpResponse {
            status: status.into(),
            success: true,
            protocol: "HTTP/1.1".into(),
            headers: vec![("Content-Type".into(), content_type.into()), ("X-Token".into(), "t-1".into()), ("Set-Cookie".into(), "a=1".into()), ("Set-Cookie".into(), "b=2".into())],
            body: body.into(),
            millis: 3,
            size: body.len(),
            binary: None,
        }
    }

    fn run_response(source: &str, response: &HttpResponse, globals: &[(String, String)]) -> ScriptOutput {
        let request = ResolvedRequest { method: "POST".into(), url: "http://localhost/login".into(), headers: vec![("Accept".into(), "application/json".into())], body: "{}".into(), bytes: None };
        run(&ScriptInput { phase: Phase::Response, source, globals, environment: &[("host".into(), "http://localhost".into())], request: &request, response: Some(response), timeout: Duration::from_secs(2) })
    }

    #[test]
    fn response_handlers() {
        let ok = response("200 OK", "application/json; charset=utf-8", r#"{"token":"abc","items":[{"id":7}],"count":2}"#);
        let script = r#"
            client.test("Request executed successfully", function () {
                client.assert(response.status === 200, "Response status is not 200");
            });
            client.test("Content type", () => {
                const type = response.contentType.mimeType;
                client.assert(type === "application/json", `Expected 'application/json' but received '${type}'`);
            });
            client.test("Failing", function () {
                client.assert(response.body.count > 5, "Too few items: " + response.body.count);
            });
            client.global.set("auth_token", response.body.token);
            client.global.set("first", response.body.items[0].id);
            client.log("token", response.body.token, { n: 1 }, response.headers.valueOf("x-token"), response.headers.valuesOf("Set-Cookie").length);
            client.log(request.environment.get("host"), request.method, client.global.get("previous"));
        "#;
        let out = run_response(script, &ok, &[("previous".into(), "p".into())]);
        assert_eq!(out.error, None);
        assert_eq!(out.tests.iter().map(|t| (t.name.as_str(), t.passed)).collect::<Vec<_>>(), [("Request executed successfully", true), ("Content type", true), ("Failing", false)]);
        assert_eq!(out.tests[2].message, "Too few items: 2");
        assert_eq!(out.globals, [("auth_token".to_string(), Some("abc".to_string())), ("first".to_string(), Some("7".to_string()))]);
        assert_eq!(out.logs, ["token abc {\"n\":1} t-1 2", "http://localhost POST p"]);
        assert_eq!(out.failed_tests(), 1);

        // A text body stays text; clear and clearAll; exit ends quietly.
        let text = response("404 Not Found", "text/plain", "nope");
        let out = run_response("client.log(typeof response.body, response.body, response.status); client.global.clear('a'); client.global.clearAll(); client.exit(); client.log('not reached');", &text, &[]);
        assert_eq!((out.error.as_deref(), out.logs.as_slice()), (None, ["string nope 404".to_string()].as_slice()));
        assert_eq!(out.globals, [("a".to_string(), None), ("*".to_string(), None)]);
    }

    #[test]
    fn errors_and_limits() {
        let ok = response("200 OK", "application/json", "{}");
        let out = run_response("client.log('before'); response.body.missing.deeper;", &ok, &[]);
        assert!(out.error.as_deref().is_some_and(|e| e.contains("TypeError")), "{:?}", out.error);
        assert_eq!(out.logs, ["before"], "what ran before the error is kept");
        let out = run_response("this is not javascript", &ok, &[]);
        assert!(out.error.as_deref().is_some_and(|e| e.contains("SyntaxError")), "{:?}", out.error);
        let started = std::time::Instant::now();
        let request = ResolvedRequest::default();
        let out = run(&ScriptInput { phase: Phase::Response, source: "while (true) {}", globals: &[], environment: &[], request: &request, response: Some(&ok), timeout: Duration::from_millis(300) });
        assert!(out.error.as_deref().is_some_and(|e| e.contains("stopped")), "{:?}", out.error);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn pre_request_scripts() {
        let request = ResolvedRequest { method: "GET".into(), url: "{{host}}/users/{{id}}".into(), headers: vec![], body: String::new(), bytes: None };
        let source = "request.variables.set('id', 40 + 2); request.variables.set('when', request.variables.get('id') + '!'); client.global.set('seen', request.url.getRaw());";
        let out = run(&ScriptInput { phase: Phase::PreRequest, source, globals: &[], environment: &[], request: &request, response: None, timeout: Duration::from_secs(2) });
        assert_eq!(out.error, None);
        assert_eq!(out.request_variables, [("id".to_string(), "42".to_string()), ("when".to_string(), "42!".to_string())]);
        assert_eq!(out.globals, [("seen".to_string(), Some("{{host}}/users/{{id}}".to_string()))]);
    }
}
