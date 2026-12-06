//! The HTTP endpoints of a solution, as Rider's Endpoints window lists them: ASP.NET Core
//! controller actions (`[Route]`, `[HttpGet("…")]`, `[controller]` / `[action]` tokens,
//! class and method templates combined), minimal APIs (`app.MapGet("/x", …)`, `MapGroup`
//! prefixes chained or kept in a local variable) and gRPC services (`MapGrpcService<T>` and the
//! rpcs of the solution's .proto files). Found in the source with tree-sitter, no build needed.

use super::project::Project;
use std::path::{Path, PathBuf};
use tree_sitter::Node;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndpointKind {
    Controller,
    MinimalApi,
    Grpc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// GET, POST… "ANY" for `Map` / `[Route]` alone, "GRPC" for an rpc.
    pub method: String,
    /// "/api/items/{id:int}", or "/greet.Greeter/SayHello" for gRPC.
    pub route: String,
    /// "ItemsController.Get", "TodoHandlers.GetAll", "lambda", "GreeterService.SayHello".
    pub handler: String,
    pub file: PathBuf,
    /// 1-based line of the declaration (the action, the Map call, the rpc).
    pub line: usize,
    pub project: PathBuf,
    pub kind: EndpointKind,
}

const HTTP_ATTRIBUTES: [(&str, &str); 7] = [("HttpGet", "GET"), ("HttpPost", "POST"), ("HttpPut", "PUT"), ("HttpDelete", "DELETE"), ("HttpPatch", "PATCH"), ("HttpHead", "HEAD"), ("HttpOptions", "OPTIONS")];
const MAP_METHODS: [(&str, &str); 6] = [("MapGet", "GET"), ("MapPost", "POST"), ("MapPut", "PUT"), ("MapDelete", "DELETE"), ("MapPatch", "PATCH"), ("Map", "ANY")];

fn text<'a>(node: Node, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

/// The value of a string literal (regular, verbatim, raw), or None for anything else.
fn string_value(node: Node, source: &str) -> Option<String> {
    let raw = text(node, source).trim();
    match node.kind() {
        "string_literal" => {
            let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
            Some(inner.replace("\\\"", "\"").replace("\\\\", "\\"))
        }
        "verbatim_string_literal" => Some(raw.strip_prefix("@\"")?.strip_suffix('"')?.replace("\"\"", "\"")),
        "raw_string_literal" => Some(raw.trim_matches('"').trim().to_string()),
        _ => None,
    }
}

/// The last part of a (qualified, generic) name: `Microsoft.AspNetCore.Mvc.HttpGet` → `HttpGet`.
fn short_name(name: &str) -> &str {
    let name = name.split('<').next().unwrap_or(name);
    let name = name.rsplit(['.', ':']).next().unwrap_or(name).trim();
    name.strip_suffix("Attribute").unwrap_or(name)
}

/// An attribute: its short name and its arguments (positional string values first, named ones
/// as "Name=value").
struct Attribute {
    name: String,
    strings: Vec<String>,
    named: Vec<(String, String)>,
}

fn attributes(node: Node, source: &str) -> Vec<Attribute> {
    let mut found = Vec::new();
    let mut cursor = node.walk();
    for list in node.children(&mut cursor).filter(|c| c.kind() == "attribute_list") {
        let mut inner = list.walk();
        for attribute in list.named_children(&mut inner).filter(|c| c.kind() == "attribute") {
            let Some(name) = attribute.child_by_field_name("name") else { continue };
            let mut strings = Vec::new();
            let mut named = Vec::new();
            let mut c = attribute.walk();
            if let Some(arguments) = attribute.named_children(&mut c).find(|n| n.kind() == "attribute_argument_list") {
                let mut c2 = arguments.walk();
                for argument in arguments.named_children(&mut c2).filter(|n| n.kind() == "attribute_argument") {
                    let mut c3 = argument.walk();
                    let expression = argument.named_children(&mut c3).filter(|n| n.kind() != "identifier" || argument.child_by_field_name("name") != Some(*n)).last();
                    let value = expression.and_then(|e| string_value(e, source));
                    match (argument.child_by_field_name("name"), value) {
                        (Some(key), Some(value)) => named.push((text(key, source).to_string(), value)),
                        (None, Some(value)) => strings.push(value),
                        _ => {}
                    }
                }
            }
            found.push(Attribute { name: short_name(text(name, source)).to_string(), strings, named });
        }
    }
    found
}

/// Joins route templates: a template starting with `/` or `~/` replaces the prefix.
fn combine(prefix: &str, template: &str) -> String {
    let template = template.trim();
    if let Some(absolute) = template.strip_prefix("~/").or_else(|| template.strip_prefix('/')) {
        return format!("/{absolute}");
    }
    let prefix = prefix.trim().trim_start_matches("~/").trim_matches('/');
    let joined = match (prefix.is_empty(), template.is_empty()) {
        (true, _) => template.to_string(),
        (false, true) => prefix.to_string(),
        (false, false) => format!("{prefix}/{template}"),
    };
    format!("/{}", joined.trim_start_matches('/'))
}

/// Minimal API patterns: a group's prefix and the pattern are always joined.
fn join(prefix: &str, pattern: &str) -> String {
    let joined = format!("{}/{}", prefix.trim().trim_end_matches('/'), pattern.trim().trim_start_matches('/'));
    let joined = format!("/{}", joined.trim_start_matches('/'));
    if joined.len() > 1 { joined.trim_end_matches('/').to_string() } else { joined }
}

/// `[controller]`, `[action]`, `[area]` tokens.
fn replace_tokens(route: &str, controller: &str, action: &str) -> String {
    route.replace("[controller]", controller).replace("[action]", action).replace("[area]", "")
}

fn line_of(node: Node) -> usize {
    node.start_position().row + 1
}

/// Controller actions of a C# file.
fn controller_endpoints(root: Node, source: &str, file: &Path, project: &Path, out: &mut Vec<Endpoint>) {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.kind() != "class_declaration" {
            let mut cursor = node.walk();
            stack.extend(node.named_children(&mut cursor));
            continue;
        }
        let Some(name) = node.child_by_field_name("name").map(|n| text(n, source).to_string()) else { continue };
        let class_attributes = attributes(node, source);
        let bases = {
            let mut cursor = node.walk();
            node.children(&mut cursor).find(|c| c.kind() == "base_list").map(|b| text(b, source).to_string()).unwrap_or_default()
        };
        let is_controller = class_attributes.iter().any(|a| a.name == "ApiController" || a.name == "Route")
            || bases.split([',', ':']).any(|b| matches!(short_name(b.trim()), "ControllerBase" | "Controller" | "ODataController"))
            || name.ends_with("Controller");
        // Nested classes are visited too.
        if let Some(body) = node.child_by_field_name("body") {
            let mut cursor = body.walk();
            stack.extend(body.named_children(&mut cursor).filter(|c| c.kind() == "class_declaration"));
        }
        if !is_controller || class_attributes.iter().any(|a| a.name == "NonController") {
            continue;
        }
        let controller = name.strip_suffix("Controller").unwrap_or(&name).to_string();
        let mut prefixes: Vec<String> = class_attributes.iter().filter(|a| a.name == "Route").map(|a| a.strings.first().cloned().unwrap_or_default()).collect();
        if prefixes.is_empty() {
            prefixes.push(String::new());
        }
        let Some(body) = node.child_by_field_name("body") else { continue };
        let mut cursor = body.walk();
        for method in body.named_children(&mut cursor).filter(|c| c.kind() == "method_declaration") {
            let Some(method_name) = method.child_by_field_name("name").map(|n| text(n, source).to_string()) else { continue };
            let method_attributes = attributes(method, source);
            if method_attributes.iter().any(|a| a.name == "NonAction") {
                continue;
            }
            let action = method_name.strip_suffix("Async").unwrap_or(&method_name).to_string();
            let action = method_attributes.iter().find(|a| a.name == "ActionName").and_then(|a| a.strings.first().cloned()).unwrap_or(action);
            // (verb, template) pairs of the method.
            let mut routes: Vec<(String, Option<String>)> = Vec::new();
            for attribute in &method_attributes {
                if let Some((_, verb)) = HTTP_ATTRIBUTES.iter().find(|(n, _)| *n == attribute.name) {
                    routes.push((verb.to_string(), attribute.strings.first().cloned()));
                } else if attribute.name == "AcceptVerbs" {
                    let template = attribute.named.iter().find(|(k, _)| k == "Route").map(|(_, v)| v.clone());
                    for verb in &attribute.strings {
                        routes.push((verb.to_ascii_uppercase(), template.clone()));
                    }
                }
            }
            let method_routes: Vec<String> = method_attributes.iter().filter(|a| a.name == "Route").filter_map(|a| a.strings.first().cloned()).collect();
            if routes.is_empty() {
                if method_routes.is_empty() {
                    continue;
                }
                routes.extend(method_routes.iter().map(|r| ("ANY".to_string(), Some(r.clone()))));
            } else if !method_routes.is_empty() {
                // `[HttpGet] [Route("x")]`: the verb with the Route's template.
                let verbs: Vec<String> = routes.iter().filter(|(_, t)| t.is_none()).map(|(v, _)| v.clone()).collect();
                routes.retain(|(_, t)| t.is_some());
                for verb in verbs {
                    routes.extend(method_routes.iter().map(|r| (verb.clone(), Some(r.clone()))));
                }
            }
            for (verb, template) in routes {
                for prefix in &prefixes {
                    let route = combine(prefix, template.as_deref().unwrap_or(""));
                    out.push(Endpoint {
                        method: verb.clone(),
                        route: replace_tokens(&route, &controller, &action),
                        handler: format!("{name}.{method_name}"),
                        file: file.to_path_buf(),
                        line: method.child_by_field_name("name").map(line_of).unwrap_or_else(|| line_of(method)),
                        project: project.to_path_buf(),
                        kind: EndpointKind::Controller,
                    });
                }
            }
        }
    }
}

/// The route prefix a receiver expression stands for: `app` (none), `api` (a local variable
/// made from MapGroup), `app.MapGroup("/api")`, `app.MapGroup("/api").WithTags("x")`.
fn group_prefix(node: Node, source: &str, groups: &[(String, String, usize)], depth: usize) -> String {
    if depth > 16 {
        return String::new();
    }
    match node.kind() {
        "identifier" => {
            let name = text(node, source);
            // The latest declaration before the use.
            groups.iter().rev().find(|(n, _, at)| n == name && *at <= node.start_byte()).map(|(_, p, _)| p.clone()).unwrap_or_default()
        }
        "invocation_expression" => {
            let Some(function) = node.child_by_field_name("function") else { return String::new() };
            if function.kind() != "member_access_expression" {
                return String::new();
            }
            let (Some(receiver), Some(name)) = (function.child_by_field_name("expression"), function.child_by_field_name("name")) else { return String::new() };
            let base = group_prefix(receiver, source, groups, depth + 1);
            if text(name, source) == "MapGroup" {
                let template = first_string_argument(node, source).unwrap_or_default();
                join(&base, &template)
            } else {
                // .WithTags(…), .RequireAuthorization(…): the same group.
                base
            }
        }
        "parenthesized_expression" => {
            let mut cursor = node.walk();
            let inner = node.named_children(&mut cursor).next();
            inner.map(|n| group_prefix(n, source, groups, depth + 1)).unwrap_or_default()
        }
        _ => String::new(),
    }
}

fn arguments(invocation: Node) -> Vec<Node> {
    let Some(list) = invocation.child_by_field_name("arguments") else { return vec![] };
    let mut cursor = list.walk();
    list.named_children(&mut cursor)
        .filter(|n| n.kind() == "argument")
        .filter_map(|argument| {
            let mut c = argument.walk();
            argument.named_children(&mut c).filter(|n| argument.child_by_field_name("name") != Some(*n)).last()
        })
        .collect()
}

fn first_string_argument(invocation: Node, source: &str) -> Option<String> {
    arguments(invocation).first().and_then(|a| string_value(*a, source))
}

/// Minimal API endpoints and `MapGrpcService<T>()` calls of a C# file. gRPC services are
/// returned as (service class name, line).
fn minimal_endpoints(root: Node, source: &str, file: &Path, project: &Path, out: &mut Vec<Endpoint>, grpc: &mut Vec<(String, usize)>) {
    // Local variables holding a group: (name, prefix, byte where it is declared).
    let mut groups: Vec<(String, String, usize)> = Vec::new();
    let mut invocations: Vec<Node> = Vec::new();
    let mut stack = vec![root];
    let mut ordered: Vec<Node> = Vec::new();
    while let Some(node) = stack.pop() {
        ordered.push(node);
        let mut cursor = node.walk();
        let children: Vec<Node> = node.named_children(&mut cursor).collect();
        stack.extend(children.into_iter().rev());
    }
    // Source order: declarations come before their uses.
    for node in ordered {
        match node.kind() {
            "variable_declarator" => {
                let name = node.child_by_field_name("name").map(|n| text(n, source).to_string());
                let mut cursor = node.walk();
                let value = node.named_children(&mut cursor).filter(|n| Some(*n) != node.child_by_field_name("name")).last();
                if let (Some(name), Some(value)) = (name, value) {
                    if text(value, source).contains("MapGroup") {
                        let prefix = group_prefix(value, source, &groups, 0);
                        groups.push((name, prefix, node.end_byte()));
                    }
                }
            }
            "assignment_expression" => {
                let (left, right) = (node.child_by_field_name("left"), node.child_by_field_name("right"));
                if let (Some(left), Some(right)) = (left, right) {
                    if left.kind() == "identifier" && text(right, source).contains("MapGroup") {
                        let prefix = group_prefix(right, source, &groups, 0);
                        groups.push((text(left, source).to_string(), prefix, node.end_byte()));
                    }
                }
            }
            "invocation_expression" => invocations.push(node),
            _ => {}
        }
    }
    for invocation in invocations {
        let Some(function) = invocation.child_by_field_name("function") else { continue };
        if function.kind() != "member_access_expression" {
            continue;
        }
        let (Some(receiver), Some(name_node)) = (function.child_by_field_name("expression"), function.child_by_field_name("name")) else { continue };
        let name = text(name_node, source);
        if name_node.kind() == "generic_name" && name.starts_with("MapGrpcService") {
            let service = name.split_once('<').map(|(_, t)| t.trim_end_matches('>').trim()).unwrap_or("");
            grpc.push((short_name(service).to_string(), line_of(invocation)));
            continue;
        }
        let args = arguments(invocation);
        let methods: Vec<String> = if name == "MapMethods" {
            // MapMethods("/x", new[] { "GET", "HEAD" }, handler)
            let Some(list) = args.get(1) else { continue };
            let mut verbs = Vec::new();
            let mut stack = vec![*list];
            while let Some(node) = stack.pop() {
                if let Some(value) = string_value(node, source) {
                    verbs.push(value.to_ascii_uppercase());
                }
                let mut cursor = node.walk();
                stack.extend(node.named_children(&mut cursor));
            }
            verbs.reverse();
            verbs
        } else {
            match MAP_METHODS.iter().find(|(n, _)| *n == name) {
                Some((_, verb)) => vec![verb.to_string()],
                None => continue,
            }
        };
        let Some(template) = args.first().and_then(|a| string_value(*a, source)) else { continue };
        let prefix = group_prefix(receiver, source, &groups, 0);
        let handler_node = args.last().filter(|_| args.len() >= 2);
        let handler = match handler_node.map(|h| (h.kind(), *h)) {
            Some(("identifier" | "member_access_expression", node)) => text(node, source).to_string(),
            Some(("lambda_expression" | "anonymous_method_expression", _)) => "lambda".to_string(),
            Some((_, node)) => text(node, source).chars().take(40).collect(),
            None => String::new(),
        };
        for method in methods {
            out.push(Endpoint {
                method,
                route: join(&prefix, &template),
                handler: handler.clone(),
                file: file.to_path_buf(),
                line: line_of(invocation),
                project: project.to_path_buf(),
                kind: EndpointKind::MinimalApi,
            });
        }
    }
}

/// The endpoints of one C# source; gRPC services are given back as class names.
pub fn scan_csharp(source: &str, file: &Path, project: &Path) -> (Vec<Endpoint>, Vec<(String, usize)>) {
    let mut parser = tree_sitter::Parser::new();
    if parser.set_language(&tree_sitter_c_sharp::LANGUAGE.into()).is_err() {
        return (vec![], vec![]);
    }
    let Some(tree) = parser.parse(source, None) else { return (vec![], vec![]) };
    let mut endpoints = Vec::new();
    let mut grpc = Vec::new();
    // Cheap checks first: most files have neither.
    if source.contains("Controller") || source.contains("[Route") || source.contains("[Http") {
        controller_endpoints(tree.root_node(), source, file, project, &mut endpoints);
    }
    if source.contains(".Map") {
        minimal_endpoints(tree.root_node(), source, file, project, &mut endpoints, &mut grpc);
    }
    (endpoints, grpc)
}

/// The base class a gRPC service class derives from (`Greeter.GreeterBase` → `Greeter`), found
/// in the project's sources.
fn grpc_service_base(sources: &[(PathBuf, String)], class: &str) -> Option<String> {
    let pattern = format!("class {class}");
    for (_, source) in sources {
        let Some(at) = source.find(&pattern) else { continue };
        let rest = &source[at + pattern.len()..];
        let header = rest.split('{').next().unwrap_or("");
        if let Some((_, bases)) = header.split_once(':') {
            for base in bases.split(',') {
                let base = base.trim();
                if let Some(service) = base.strip_suffix("Base").and_then(|b| b.rsplit_once('.')).map(|(service, _)| service.trim()) {
                    return Some(service.rsplit('.').next().unwrap_or(service).to_string());
                }
            }
        }
    }
    None
}

/// The endpoints of a project: its C# sources, and the rpcs of the gRPC services it maps.
pub fn scan_project(project: &Project) -> Vec<Endpoint> {
    let dir = project.dir();
    let files = super::index::source_files(dir);
    let mut sources: Vec<(PathBuf, String)> = Vec::new();
    for file in files.iter().filter(|f| f.extension().is_some_and(|e| e == "cs")) {
        if let Ok(text) = std::fs::read_to_string(file) {
            sources.push((file.clone(), text));
        }
    }
    let mut endpoints = Vec::new();
    let mut grpc_services: Vec<(String, PathBuf, usize)> = Vec::new();
    for (file, source) in &sources {
        let (found, grpc) = scan_csharp(source, file, &project.path);
        endpoints.extend(found);
        grpc_services.extend(grpc.into_iter().map(|(class, line)| (class, file.clone(), line)));
    }
    if !grpc_services.is_empty() {
        let protos: Vec<(PathBuf, super::proto::Outline, String)> = files
            .iter()
            .filter(|f| f.extension().is_some_and(|e| e == "proto"))
            .filter_map(|f| std::fs::read_to_string(f).ok().map(|text| (f.clone(), super::proto::outline(&text), text)))
            .collect();
        for (class, file, line) in grpc_services {
            let service = grpc_service_base(&sources, &class).unwrap_or_else(|| class.trim_end_matches("Service").to_string());
            for (proto_file, outline, _) in &protos {
                for (proto_service, method, _, proto_line) in outline.methods.iter().filter(|(s, ..)| *s == service) {
                    let full = match &outline.package {
                        Some(package) => format!("{package}.{proto_service}"),
                        None => proto_service.clone(),
                    };
                    let _ = (&file, line);
                    endpoints.push(Endpoint {
                        method: "GRPC".into(),
                        route: format!("/{full}/{method}"),
                        handler: format!("{class}.{method}"),
                        file: proto_file.clone(),
                        line: proto_line + 1,
                        project: project.path.clone(),
                        kind: EndpointKind::Grpc,
                    });
                }
            }
        }
    }
    endpoints.sort_by(|a, b| a.route.cmp(&b.route).then_with(|| method_order(&a.method).cmp(&method_order(&b.method))));
    endpoints
}

fn method_order(method: &str) -> usize {
    ["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "ANY", "GRPC"].iter().position(|m| *m == method).unwrap_or(9)
}

/// The route as an .http address: `{id:int}` → `{{id}}`, `{*path}` → `{{path}}`, optional
/// `{id?}` → `{{id}}`; the variables met, with a sample value from their constraint.
pub fn route_to_http(route: &str) -> (String, Vec<(String, String)>) {
    let mut out = String::new();
    let mut variables = Vec::new();
    let mut rest = route;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let inside = &after[..close];
        let name = inside.trim_start_matches('*').split([':', '=', '?']).next().unwrap_or(inside).trim().to_string();
        let constraint = inside.split_once(':').map(|(_, c)| c).unwrap_or("");
        let default = inside.split_once('=').map(|(_, d)| d.to_string());
        let sample = default.unwrap_or_else(|| {
            if constraint.starts_with("int") || constraint.starts_with("long") || constraint.starts_with("min") || constraint.starts_with("range") {
                "1".into()
            } else if constraint.starts_with("guid") {
                "00000000-0000-0000-0000-000000000000".into()
            } else if constraint.starts_with("bool") {
                "true".into()
            } else {
                String::new()
            }
        });
        out.push_str(&format!("{{{{{name}}}}}"));
        if !variables.iter().any(|(n, _): &(String, String)| *n == name) {
            variables.push((name, sample));
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    (out, variables)
}

/// A request block for an endpoint, against `base` (`http://localhost:5080`).
pub fn request_block(endpoint: &Endpoint, base: &str) -> String {
    let (path, variables) = route_to_http(&endpoint.route);
    let mut block = format!("### {} {}\n", endpoint.method, endpoint.route);
    for (name, value) in &variables {
        block.push_str(&format!("@{name} = {value}\n"));
    }
    let base = base.trim_end_matches('/');
    match endpoint.kind {
        EndpointKind::Grpc => {
            let address = base.trim_start_matches("http://").to_string();
            let address = match address.strip_prefix("https://") {
                Some(rest) => format!("grpcs://{rest}"),
                None => address,
            };
            block.push_str(&format!("GRPC {address}{}\n\n{{}}\n", endpoint.route));
        }
        _ => {
            let method = if endpoint.method == "ANY" { "GET" } else { endpoint.method.as_str() };
            block.push_str(&format!("{method} {base}{path}\nAccept: application/json\n"));
            if matches!(method, "POST" | "PUT" | "PATCH") {
                block.push_str("Content-Type: application/json\n\n{\n}\n");
            }
        }
    }
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROLLER: &str = r#"
using Microsoft.AspNetCore.Mvc;

namespace Shop.Api.Controllers;

[ApiController]
[Route("api/[controller]")]
public class ProductsController : ControllerBase
{
    [HttpGet]
    public IEnumerable<Product> GetAll() => _repo.All();

    [HttpGet("{id:int}", Name = "GetProduct")]
    public ActionResult<Product> Get(int id) => Ok();

    [HttpPost]
    public async Task<IActionResult> CreateAsync([FromBody] Product product) { return Ok(); }

    [HttpPut("{id}")]
    [HttpPatch("{id}")]
    public IActionResult Update(int id, Product product) => NoContent();

    [HttpDelete("/admin/products/{id}")]
    public IActionResult Delete(int id) => NoContent();

    [Route("[action]")]
    [HttpGet]
    public IActionResult Search(string q) => Ok();

    [AcceptVerbs("GET", "HEAD", Route = "ping")]
    public IActionResult Ping() => Ok();

    [NonAction]
    [HttpGet("hidden")]
    public void Hidden() { }

    private void Helper() { }
}

public class HomeController : Controller
{
    [HttpGet("~/")]
    public IActionResult Index() => View();

    public IActionResult Conventional() => View();
}

[Route("v{version:apiVersion}/orders")]
[Route("orders")]
public class OrdersApi : ControllerBase
{
    [HttpGet("{id:guid}")]
    public Order Get(Guid id) => null;
}
"#;

    const MINIMAL: &str = r#"
var builder = WebApplication.CreateBuilder(args);
builder.Services.AddGrpc();
var app = builder.Build();

app.MapGet("/", () => "Hello World!");
app.MapGet("/weatherforecast", GetForecast).WithName("GetWeatherForecast");
app.MapPost("/items", async (Item item, Db db) => { db.Add(item); return Results.Created($"/items/{item.Id}", item); });

var api = app.MapGroup("/api").WithTags("api");
api.MapGet("/todos", TodoHandlers.GetAll);
api.MapDelete("/todos/{id:int}", (int id) => Results.NoContent());
var admin = api.MapGroup("admin");
admin.MapPut("/users/{id}", (int id) => Results.Ok());

app.MapGroup("/v2").MapGroup("/reports").MapGet("/daily", () => "x");
app.MapMethods("/ping", new[] { "GET", "HEAD" }, () => "pong");
app.Map("/any", () => "any");
app.MapGrpcService<GreeterService>();
app.MapHealthChecks("/health");

app.Run();

static class TodoRoutes
{
    public static void MapTodoRoutes(this IEndpointRouteBuilder routes)
    {
        var group = routes.MapGroup("/todos2");
        group.MapGet("/", () => "list");
    }
}
"#;

    #[test]
    fn controllers() {
        let (found, _) = scan_csharp(CONTROLLER, Path::new("/p/Controllers/ProductsController.cs"), Path::new("/p/Shop.Api.csproj"));
        let list: Vec<(String, String, String)> = found.iter().map(|e| (e.method.clone(), e.route.clone(), e.handler.clone())).collect();
        let expect = |method: &str, route: &str, handler: &str| (method.to_string(), route.to_string(), handler.to_string());
        for wanted in [
            expect("GET", "/api/Products", "ProductsController.GetAll"),
            expect("GET", "/api/Products/{id:int}", "ProductsController.Get"),
            expect("POST", "/api/Products", "ProductsController.CreateAsync"),
            expect("PUT", "/api/Products/{id}", "ProductsController.Update"),
            expect("PATCH", "/api/Products/{id}", "ProductsController.Update"),
            expect("DELETE", "/admin/products/{id}", "ProductsController.Delete"),
            expect("GET", "/api/Products/Search", "ProductsController.Search"),
            expect("GET", "/api/Products/ping", "ProductsController.Ping"),
            expect("HEAD", "/api/Products/ping", "ProductsController.Ping"),
            expect("GET", "/", "HomeController.Index"),
            expect("GET", "/v{version:apiVersion}/orders/{id:guid}", "OrdersApi.Get"),
            expect("GET", "/orders/{id:guid}", "OrdersApi.Get"),
        ] {
            assert!(list.contains(&wanted), "{wanted:?} not in {list:#?}");
        }
        assert_eq!(list.len(), 12, "{list:#?}");
        let get = found.iter().find(|e| e.handler == "ProductsController.Get").unwrap();
        assert_eq!((get.line, get.kind), (14, EndpointKind::Controller));
    }

    #[test]
    fn minimal_apis() {
        let (found, grpc) = scan_csharp(MINIMAL, Path::new("/p/Program.cs"), Path::new("/p/Api.csproj"));
        let list: Vec<(String, String, String)> = found.iter().map(|e| (e.method.clone(), e.route.clone(), e.handler.clone())).collect();
        let expect = |method: &str, route: &str, handler: &str| (method.to_string(), route.to_string(), handler.to_string());
        for wanted in [
            expect("GET", "/", "lambda"),
            expect("GET", "/weatherforecast", "GetForecast"),
            expect("POST", "/items", "lambda"),
            expect("GET", "/api/todos", "TodoHandlers.GetAll"),
            expect("DELETE", "/api/todos/{id:int}", "lambda"),
            expect("PUT", "/api/admin/users/{id}", "lambda"),
            expect("GET", "/v2/reports/daily", "lambda"),
            expect("GET", "/ping", "lambda"),
            expect("HEAD", "/ping", "lambda"),
            expect("ANY", "/any", "lambda"),
            expect("GET", "/todos2", "lambda"),
        ] {
            assert!(list.contains(&wanted), "{wanted:?} not in {list:#?}");
        }
        assert_eq!(list.len(), 11, "{list:#?}");
        assert_eq!(grpc, [("GreeterService".to_string(), 19)]);
        assert_eq!(found.iter().find(|e| e.route == "/weatherforecast").map(|e| e.line), Some(7));
    }

    #[test]
    fn routes_and_requests() {
        assert_eq!(combine("api/[controller]", "{id}"), "/api/[controller]/{id}");
        assert_eq!(combine("api", "/x"), "/x");
        assert_eq!(combine("", ""), "/");
        assert_eq!(combine("/api/", ""), "/api");
        assert_eq!((join("/api", "/todos"), join("/api/", "admin"), join("", "/"), join("/todos2", "/")), ("/api/todos".to_string(), "/api/admin".to_string(), "/".to_string(), "/todos2".to_string()));
        let (path, variables) = route_to_http("/api/items/{id:int}/files/{*path}/{slug?}/{page=2}");
        assert_eq!(path, "/api/items/{{id}}/files/{{path}}/{{slug}}/{{page}}");
        assert_eq!(variables, [("id".to_string(), "1".to_string()), ("path".to_string(), String::new()), ("slug".to_string(), String::new()), ("page".to_string(), "2".to_string())]);
        let endpoint = Endpoint { method: "POST".into(), route: "/api/items/{id:int}".into(), handler: "x".into(), file: PathBuf::new(), line: 1, project: PathBuf::new(), kind: EndpointKind::Controller };
        let block = request_block(&endpoint, "http://localhost:5080/");
        assert_eq!(block, "### POST /api/items/{id:int}\n@id = 1\nPOST http://localhost:5080/api/items/{{id}}\nAccept: application/json\nContent-Type: application/json\n\n{\n}\n");
        let parsed = super::super::httpfile::parse(&block);
        assert_eq!((parsed.requests.len(), parsed.variables.len()), (1, 1));
        let grpc = Endpoint { method: "GRPC".into(), route: "/greet.Greeter/SayHello".into(), kind: EndpointKind::Grpc, ..endpoint };
        assert!(request_block(&grpc, "https://localhost:7080").contains("GRPC grpcs://localhost:7080/greet.Greeter/SayHello\n"));
    }

    #[test]
    fn grpc_services_of_a_project() {
        let dir = std::env::temp_dir().join(format!("nextide-endpoints-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Protos")).unwrap();
        std::fs::create_dir_all(dir.join("Services")).unwrap();
        std::fs::write(dir.join("Svc.csproj"), "<Project Sdk=\"Microsoft.NET.Sdk.Web\"></Project>").unwrap();
        std::fs::write(dir.join("Program.cs"), "var app = WebApplication.Create();\napp.MapGrpcService<GreeterService>();\napp.MapGet(\"/\", () => \"gRPC only\");\napp.Run();\n").unwrap();
        std::fs::write(dir.join("Services/GreeterService.cs"), "namespace Svc;\npublic class GreeterService : Greeter.GreeterBase\n{\n}\n").unwrap();
        std::fs::write(dir.join("Protos/greet.proto"), "syntax = \"proto3\";\npackage greet;\nservice Greeter {\n  rpc SayHello (HelloRequest) returns (HelloReply);\n  rpc SayBye (HelloRequest) returns (HelloReply);\n}\nmessage HelloRequest { string name = 1; }\nmessage HelloReply { string message = 1; }\n").unwrap();
        let project = super::super::project::read_project(&dir.join("Svc.csproj"), "");
        let endpoints = scan_project(&project);
        let list: Vec<(&str, &str)> = endpoints.iter().map(|e| (e.method.as_str(), e.route.as_str())).collect();
        assert_eq!(list, [("GET", "/"), ("GRPC", "/greet.Greeter/SayBye"), ("GRPC", "/greet.Greeter/SayHello")]);
        let hello = endpoints.iter().find(|e| e.route.ends_with("SayHello")).unwrap();
        assert_eq!((hello.line, hello.handler.as_str(), hello.file.file_name().and_then(|n| n.to_str())), (4, "GreeterService.SayHello", Some("greet.proto")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
