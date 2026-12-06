//! "Import OpenAPI…": an .http file with one request per operation of a Swagger 2 / OpenAPI 3
//! document (JSON or YAML, a file or an address), grouped by tag, the server as `{{baseUrl}}`,
//! path, query and header parameters as variables with their example or default value, and a
//! JSON body to fill made from the request's schema.

use serde_json::{Map, Value};

// ----------------------------------------------------------------------------------- YAML

/// A YAML document read into JSON values, with tree-sitter's YAML grammar: mappings,
/// sequences (block and flow), plain / quoted / block scalars. Anchors are not followed.
pub fn yaml_to_json(text: &str) -> Result<Value, String> {
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&tree_sitter_yaml::LANGUAGE.into()).map_err(|e| e.to_string())?;
    let tree = parser.parse(text, None).ok_or("The YAML could not be read.")?;
    let root = tree.root_node();
    // stream > document > block_node | flow_node
    let mut cursor = root.walk();
    let document = root.children(&mut cursor).find(|n| n.kind() == "document").ok_or("The YAML document is empty.")?;
    let mut cursor = document.walk();
    let node = document.named_children(&mut cursor).find(|n| n.kind().ends_with("_node")).ok_or("The YAML document is empty.")?;
    Ok(yaml_value(node, text))
}

fn yaml_value(node: tree_sitter::Node, text: &str) -> Value {
    let source = |n: tree_sitter::Node| text[n.byte_range()].to_string();
    match node.kind() {
        "block_node" | "flow_node" => {
            let mut cursor = node.walk();
            // Skip tags and anchors.
            let inner = node.named_children(&mut cursor).find(|n| !matches!(n.kind(), "tag" | "anchor" | "comment"));
            inner.map(|n| yaml_value(n, text)).unwrap_or(Value::Null)
        }
        "block_mapping" | "flow_mapping" => {
            let mut map = Map::new();
            let mut cursor = node.walk();
            for pair in node.named_children(&mut cursor).filter(|n| matches!(n.kind(), "block_mapping_pair" | "flow_pair")) {
                let key = pair.child_by_field_name("key").map(|k| match yaml_value(k, text) {
                    Value::String(s) => s,
                    other => other.to_string(),
                });
                let value = pair.child_by_field_name("value").map(|v| yaml_value(v, text)).unwrap_or(Value::Null);
                if let Some(key) = key {
                    map.insert(key, value);
                }
            }
            Value::Object(map)
        }
        "block_sequence" => {
            let mut cursor = node.walk();
            let items = node.named_children(&mut cursor).filter(|n| n.kind() == "block_sequence_item").map(|item| {
                let mut c = item.walk();
                let value = item.named_children(&mut c).find(|n| n.kind().ends_with("_node")).map(|n| yaml_value(n, text)).unwrap_or(Value::Null);
                value
            });
            Value::Array(items.collect())
        }
        "flow_sequence" => {
            let mut cursor = node.walk();
            Value::Array(node.named_children(&mut cursor).filter(|n| n.kind().ends_with("_node") || n.kind() == "flow_pair").map(|n| yaml_value(n, text)).collect())
        }
        "plain_scalar" => {
            let mut cursor = node.walk();
            let inner = node.named_children(&mut cursor).next();
            let raw = source(node).trim().to_string();
            match inner.map(|n| n.kind()) {
                Some("integer_scalar") => raw.parse::<i64>().map(Value::from).unwrap_or(Value::String(raw)),
                Some("float_scalar") => raw.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map(Value::Number).unwrap_or(Value::String(raw)),
                Some("boolean_scalar") => Value::Bool(raw.eq_ignore_ascii_case("true")),
                Some("null_scalar") => Value::Null,
                _ => Value::String(raw),
            }
        }
        "double_quote_scalar" => {
            let raw = source(node);
            let inner = raw.trim().trim_start_matches('"').trim_end_matches('"');
            // YAML's escapes are JSON's (mostly).
            serde_json::from_str::<String>(&format!("\"{inner}\"")).map(Value::String).unwrap_or_else(|_| Value::String(inner.to_string()))
        }
        "single_quote_scalar" => {
            let raw = source(node);
            Value::String(raw.trim().trim_start_matches('\'').trim_end_matches('\'').replace("''", "'"))
        }
        "block_scalar" => {
            // `|` keeps the lines, `>` folds them; the indentation goes.
            let raw = source(node);
            let mut lines = raw.lines();
            let header = lines.next().unwrap_or("");
            let body: Vec<&str> = lines.collect();
            let indent = body.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start().len()).min().unwrap_or(0);
            let body: Vec<String> = body.iter().map(|l| l.get(indent..).unwrap_or("").to_string()).collect();
            Value::String(if header.trim_start().starts_with('>') { body.join(" ").trim().to_string() } else { body.join("\n").trim_end().to_string() })
        }
        "alias" => Value::Null,
        _ => Value::String(source(node)),
    }
}

/// A document read as JSON, or as YAML when it is not JSON.
pub fn read_document(text: &str) -> Result<Value, String> {
    let trimmed = text.trim_start_matches('\u{feff}').trim_start();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(|e| format!("The JSON could not be read: {e}"));
    }
    yaml_to_json(trimmed)
}

// -------------------------------------------------------------------------------- import

const METHODS: [&str; 8] = ["get", "post", "put", "patch", "delete", "head", "options", "trace"];

/// `#/components/schemas/Pet` → the schema.
fn resolve_ref<'a>(document: &'a Value, value: &'a Value) -> &'a Value {
    let mut current = value;
    for _ in 0..8 {
        let Some(reference) = current.get("$ref").and_then(|r| r.as_str()) else { break };
        let Some(path) = reference.strip_prefix("#/") else { break };
        let mut target = document;
        for part in path.split('/') {
            let part = part.replace("~1", "/").replace("~0", "~");
            match target.get(&part) {
                Some(next) => target = next,
                None => return current,
            }
        }
        current = target;
    }
    current
}

/// An example value for a schema: its example, default or first enum value, otherwise one of
/// its type (objects with their properties, arrays with one item).
pub fn example(document: &Value, schema: &Value, depth: usize) -> Value {
    let schema = resolve_ref(document, schema);
    for key in ["example", "default"] {
        if let Some(value) = schema.get(key) {
            return value.clone();
        }
    }
    if let Some(first) = schema.get("examples").and_then(|e| e.as_array()).and_then(|a| a.first()) {
        return first.clone();
    }
    if let Some(first) = schema.get("enum").and_then(|e| e.as_array()).and_then(|a| a.first()) {
        return first.clone();
    }
    if depth > 6 {
        return Value::Null;
    }
    if let Some(all) = schema.get("allOf").and_then(|a| a.as_array()) {
        let mut merged = Map::new();
        for part in all {
            if let Value::Object(object) = example(document, part, depth + 1) {
                merged.extend(object);
            }
        }
        return Value::Object(merged);
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(first) = schema.get(key).and_then(|a| a.as_array()).and_then(|a| a.first()) {
            return example(document, first, depth + 1);
        }
    }
    let kind = match schema.get("type") {
        Some(Value::String(kind)) => kind.as_str(),
        // OpenAPI 3.1: ["string", "null"].
        Some(Value::Array(kinds)) => kinds.iter().filter_map(|k| k.as_str()).find(|k| *k != "null").unwrap_or("string"),
        _ if schema.get("properties").is_some() => "object",
        _ if schema.get("items").is_some() => "array",
        _ => "",
    };
    match kind {
        "object" => {
            let mut object = Map::new();
            if let Some(properties) = schema.get("properties").and_then(|p| p.as_object()) {
                for (name, property) in properties {
                    let property = resolve_ref(document, property);
                    if property.get("readOnly").and_then(|r| r.as_bool()) == Some(true) {
                        continue;
                    }
                    object.insert(name.clone(), example(document, property, depth + 1));
                }
            }
            Value::Object(object)
        }
        "array" => Value::Array(schema.get("items").map(|items| vec![example(document, items, depth + 1)]).unwrap_or_default()),
        "integer" => Value::from(0),
        "number" => serde_json::json!(0.0),
        "boolean" => Value::Bool(false),
        "string" => Value::String(
            match schema.get("format").and_then(|f| f.as_str()).unwrap_or("") {
                "date-time" => "2024-01-01T00:00:00Z",
                "date" => "2024-01-01",
                "uuid" => "00000000-0000-0000-0000-000000000000",
                "email" => "user@example.com",
                "uri" | "url" => "https://example.com",
                "binary" | "byte" => "",
                _ => "string",
            }
            .to_string(),
        ),
        _ => Value::Null,
    }
}

/// A parameter's value as text, for its `@name = value` line.
fn parameter_value(document: &Value, parameter: &Value) -> String {
    let value = parameter
        .get("example")
        .cloned()
        .or_else(|| parameter.get("examples").and_then(|e| e.as_object()).and_then(|e| e.values().next()).and_then(|e| resolve_ref(document, e).get("value").cloned()))
        .or_else(|| parameter.get("default").cloned())
        .unwrap_or_else(|| match parameter.get("schema") {
            Some(schema) => example(document, schema, 0),
            // Swagger 2 puts the type on the parameter.
            None => example(document, parameter, 0),
        });
    match value {
        Value::String(s) if s == "string" => String::new(),
        Value::String(s) => s,
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// A variable name from a parameter name: `pet-id` → `petId`, `api.key` → `apiKey`.
fn variable_name(name: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in name.chars() {
        if c.is_alphanumeric() || c == '_' {
            if upper {
                out.extend(c.to_uppercase());
            } else {
                out.push(c);
            }
            upper = false;
        } else {
            upper = !out.is_empty();
        }
    }
    if out.is_empty() { "value".into() } else { out }
}

/// The server address: OpenAPI 3 `servers[0]` (its variables replaced by their defaults),
/// Swagger 2 `schemes` + `host` + `basePath`. A relative address is taken from `source` (the
/// document's address) when it is one.
pub fn base_url(document: &Value, source: Option<&str>) -> String {
    let mut url = if let Some(server) = document.get("servers").and_then(|s| s.as_array()).and_then(|s| s.first()) {
        let mut url = server.get("url").and_then(|u| u.as_str()).unwrap_or("/").to_string();
        if let Some(variables) = server.get("variables").and_then(|v| v.as_object()) {
            for (name, variable) in variables {
                let value = variable.get("default").and_then(|d| d.as_str()).unwrap_or("");
                url = url.replace(&format!("{{{name}}}"), value);
            }
        }
        url
    } else if let Some(host) = document.get("host").and_then(|h| h.as_str()) {
        let scheme = document.get("schemes").and_then(|s| s.as_array()).and_then(|s| s.iter().filter_map(|v| v.as_str()).find(|v| *v == "https").or_else(|| s.first().and_then(|v| v.as_str()))).unwrap_or("https");
        format!("{scheme}://{host}{}", document.get("basePath").and_then(|b| b.as_str()).unwrap_or(""))
    } else {
        document.get("basePath").and_then(|b| b.as_str()).unwrap_or("").to_string()
    };
    if !url.contains("://") {
        let origin = source.filter(|s| s.contains("://")).and_then(|s| url::Url::parse(s).ok()).map(|u| u.origin().ascii_serialization()).unwrap_or_else(|| "http://localhost:5000".into());
        url = format!("{origin}{}{}", if url.starts_with('/') || url.is_empty() { "" } else { "/" }, url);
    }
    url.trim_end_matches('/').to_string()
}

/// The .http file of a document. `source`: its address, for a relative server.
pub fn to_http(document: &Value, source: Option<&str>) -> Result<String, String> {
    let paths = document.get("paths").and_then(|p| p.as_object()).ok_or("The document has no paths: is it an OpenAPI or Swagger document?")?;
    let swagger2 = document.get("swagger").is_some();
    let title = document.pointer("/info/title").and_then(|t| t.as_str()).unwrap_or("API");
    let version = document.pointer("/info/version").and_then(|t| t.as_str()).unwrap_or("");
    // Bearer authentication declared anywhere: an Authorization header with {{token}}.
    let bearer_schemes: Vec<String> = document
        .pointer("/components/securitySchemes")
        .or_else(|| document.get("securityDefinitions"))
        .and_then(|s| s.as_object())
        .map(|schemes| {
            schemes
                .iter()
                .filter(|(_, s)| {
                    let s = resolve_ref(document, s);
                    s.get("scheme").and_then(|v| v.as_str()).is_some_and(|v| v.eq_ignore_ascii_case("bearer")) || s.get("type").and_then(|v| v.as_str()) == Some("oauth2")
                })
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default();
    let uses_bearer = |operation: &Value| -> bool {
        let security = operation.get("security").or_else(|| document.get("security"));
        security.and_then(|s| s.as_array()).is_some_and(|list| list.iter().any(|requirement| requirement.as_object().is_some_and(|r| r.keys().any(|k| bearer_schemes.contains(k)))))
    };

    struct Operation {
        tag: String,
        block: String,
    }
    let mut operations: Vec<Operation> = Vec::new();
    // Variables: name → value, in the order met.
    let mut variables: Vec<(String, String)> = Vec::new();
    let mut needs_token = false;
    for (path, item) in paths {
        let item = resolve_ref(document, item);
        let shared: Vec<Value> = item.get("parameters").and_then(|p| p.as_array()).cloned().unwrap_or_default();
        for method in METHODS {
            let Some(operation) = item.get(method) else { continue };
            let mut parameters: Vec<Value> = shared.iter().map(|p| resolve_ref(document, p).clone()).collect();
            for parameter in operation.get("parameters").and_then(|p| p.as_array()).into_iter().flatten() {
                let parameter = resolve_ref(document, parameter).clone();
                let key = |p: &Value| (p.get("name").cloned(), p.get("in").cloned());
                parameters.retain(|p| key(p) != key(&parameter));
                parameters.push(parameter);
            }
            let mut url = format!("{{{{baseUrl}}}}{path}");
            let mut query: Vec<String> = Vec::new();
            let mut headers: Vec<(String, String)> = Vec::new();
            let mut form: Vec<(String, String)> = Vec::new();
            let mut body: Option<(String, String)> = None; // (content type, text)
            let mut remember = |name: &str, value: String| {
                let variable = variable_name(name);
                if !variables.iter().any(|(n, _)| *n == variable) {
                    variables.push((variable.clone(), value));
                }
                variable
            };
            for parameter in &parameters {
                let name = parameter.get("name").and_then(|n| n.as_str()).unwrap_or("");
                let place = parameter.get("in").and_then(|n| n.as_str()).unwrap_or("");
                let required = parameter.get("required").and_then(|r| r.as_bool()).unwrap_or(false);
                match place {
                    "path" => {
                        let variable = remember(name, parameter_value(document, parameter));
                        url = url.replace(&format!("{{{name}}}"), &format!("{{{{{variable}}}}}"));
                    }
                    "query" => {
                        let value = parameter_value(document, parameter);
                        if required || !value.is_empty() {
                            let variable = remember(name, value);
                            query.push(format!("{name}={{{{{variable}}}}}"));
                        }
                    }
                    "header" if !name.eq_ignore_ascii_case("authorization") => {
                        let variable = remember(name, parameter_value(document, parameter));
                        headers.push((name.to_string(), format!("{{{{{variable}}}}}")));
                    }
                    "body" if swagger2 => {
                        let schema = parameter.get("schema").cloned().unwrap_or(Value::Null);
                        let value = example(document, &schema, 0);
                        body = Some(("application/json".into(), serde_json::to_string_pretty(&value).unwrap_or_default()));
                    }
                    "formData" if swagger2 => {
                        let variable = remember(name, parameter_value(document, parameter));
                        form.push((name.to_string(), format!("{{{{{variable}}}}}")));
                    }
                    _ => {}
                }
            }
            if let Some(request_body) = operation.get("requestBody").map(|b| resolve_ref(document, b)) {
                if let Some(content) = request_body.get("content").and_then(|c| c.as_object()) {
                    let pick = content.keys().find(|k| k.contains("json")).or_else(|| content.keys().next()).cloned();
                    if let Some(content_type) = pick {
                        let media = &content[&content_type];
                        let value = media.get("example").cloned().unwrap_or_else(|| media.get("schema").map(|s| example(document, s, 0)).unwrap_or(Value::Null));
                        let text = if content_type.contains("json") {
                            serde_json::to_string_pretty(&value).unwrap_or_default()
                        } else if content_type == "application/x-www-form-urlencoded" {
                            value.as_object().map(|o| o.iter().map(|(k, v)| format!("{k}={}", v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect::<Vec<_>>().join("&")).unwrap_or_default()
                        } else {
                            value.as_str().map(str::to_string).unwrap_or_default()
                        };
                        body = Some((content_type, text));
                    }
                }
            }
            if !form.is_empty() && body.is_none() {
                body = Some(("application/x-www-form-urlencoded".into(), form.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")));
            }
            if !query.is_empty() {
                url = format!("{url}?{}", query.join("&"));
            }
            let produces_json = operation
                .get("responses")
                .and_then(|r| r.as_object())
                .is_some_and(|responses| responses.values().any(|r| resolve_ref(document, r).get("content").and_then(|c| c.as_object()).is_some_and(|c| c.keys().any(|k| k.contains("json"))) || resolve_ref(document, r).get("schema").is_some()));
            let summary = operation.get("summary").and_then(|s| s.as_str()).map(|s| s.lines().next().unwrap_or(s).trim().to_string()).filter(|s| !s.is_empty());
            let operation_id = operation.get("operationId").and_then(|s| s.as_str());
            let mut block = format!("### {}\n", summary.clone().or_else(|| operation_id.map(str::to_string)).unwrap_or_else(|| format!("{} {path}", method.to_ascii_uppercase())));
            if let Some(id) = operation_id.filter(|id| id.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '-')) {
                block.push_str(&format!("# @name {id}\n"));
            }
            if operation.get("deprecated").and_then(|d| d.as_bool()) == Some(true) {
                block.push_str("# Deprecated\n");
            }
            block.push_str(&format!("{} {url}\n", method.to_ascii_uppercase()));
            if produces_json {
                block.push_str("Accept: application/json\n");
            }
            if uses_bearer(operation) {
                needs_token = true;
                block.push_str("Authorization: Bearer {{token}}\n");
            }
            for (name, value) in &headers {
                block.push_str(&format!("{name}: {value}\n"));
            }
            if let Some((content_type, text)) = &body {
                block.push_str(&format!("Content-Type: {content_type}\n\n{text}\n"));
            }
            let tag = operation.get("tags").and_then(|t| t.as_array()).and_then(|t| t.first()).and_then(|t| t.as_str()).unwrap_or("").to_string();
            operations.push(Operation { tag, block });
        }
    }
    if operations.is_empty() {
        return Err("The document has no operation.".into());
    }
    // Grouped by tag, in the order the tags are declared (then met).
    let mut tags: Vec<String> = document.get("tags").and_then(|t| t.as_array()).into_iter().flatten().filter_map(|t| t.get("name").and_then(|n| n.as_str()).map(str::to_string)).collect();
    for operation in &operations {
        if !tags.contains(&operation.tag) {
            tags.push(operation.tag.clone());
        }
    }
    let mut out = format!("# {title}{}\n# Generated from the OpenAPI document by NextIDE.\n\n@baseUrl = {}\n", if version.is_empty() { String::new() } else { format!(" {version}") }, base_url(document, source));
    if needs_token {
        out.push_str("@token = \n");
    }
    for (name, value) in &variables {
        out.push_str(&format!("@{name} = {value}\n"));
    }
    for tag in &tags {
        let group: Vec<&Operation> = operations.iter().filter(|o| &o.tag == tag).collect();
        if group.is_empty() {
            continue;
        }
        out.push_str(&format!("\n# ----- {} -----\n", if tag.is_empty() { "Other" } else { tag }));
        for operation in group {
            out.push('\n');
            out.push_str(&operation.block);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PETSTORE_YAML: &str = r#"openapi: 3.0.3
info:
  title: Petstore
  version: "1.2"
servers:
  - url: https://{region}.petstore.example.com/v1
    variables:
      region:
        default: eu
tags:
  - name: pets
    description: |
      Everything about pets.
      Second line.
paths:
  /pets:
    get:
      summary: List all pets
      operationId: listPets
      tags: [pets]
      parameters:
        - name: limit
          in: query
          required: false
          schema: { type: integer, default: 20 }
      responses:
        '200':
          description: A list
          content:
            application/json:
              schema:
                type: array
                items: { $ref: '#/components/schemas/Pet' }
    post:
      summary: Create a pet
      operationId: createPet
      tags: [pets]
      security:
        - bearerAuth: []
      requestBody:
        content:
          application/json:
            schema: { $ref: '#/components/schemas/NewPet' }
      responses:
        '201': { description: Created }
  /pets/{petId}:
    parameters:
      - name: petId
        in: path
        required: true
        schema: { type: string, example: "42" }
    get:
      summary: Info for a pet
      operationId: showPetById
      tags: [pets]
      parameters:
        - name: X-Request-Id
          in: header
          schema: { type: string, format: uuid }
      responses:
        default: { description: error }
  /health:
    get:
      responses:
        '200': { description: ok }
components:
  securitySchemes:
    bearerAuth: { type: http, scheme: bearer }
  schemas:
    Pet:
      allOf:
        - $ref: '#/components/schemas/NewPet'
        - type: object
          properties:
            id: { type: integer, format: int64, readOnly: true }
    NewPet:
      type: object
      required: [name]
      properties:
        name: { type: string, example: Rex }
        tag: { type: string }
        born: { type: string, format: date }
        kind: { type: string, enum: [dog, cat] }
        weight: { type: number }
        vaccinated: { type: boolean }
        owners:
          type: array
          items: { type: string, format: email }
"#;

    #[test]
    fn yaml_is_read() {
        let value = yaml_to_json(PETSTORE_YAML).unwrap();
        assert_eq!(value["info"]["version"], "1.2");
        assert_eq!(value["servers"][0]["variables"]["region"]["default"], "eu");
        assert_eq!(value["tags"][0]["description"], "Everything about pets.\nSecond line.");
        assert_eq!(value["paths"]["/pets"]["get"]["tags"], serde_json::json!(["pets"]));
        assert_eq!(value["paths"]["/pets"]["get"]["parameters"][0]["required"], false);
        assert_eq!(value["paths"]["/pets"]["get"]["parameters"][0]["schema"]["default"], 20);
        assert_eq!(value["paths"]["/pets"]["get"]["responses"]["200"]["content"]["application/json"]["schema"]["items"]["$ref"], "#/components/schemas/Pet");
        assert_eq!(value["components"]["schemas"]["NewPet"]["required"], serde_json::json!(["name"]));
        let value = yaml_to_json("a: 'it''s'\nb: \"x\\ty\"\nc: >\n  folded\n  text\nd: ~\ne: 1.5\n").unwrap();
        assert_eq!(value, serde_json::json!({"a": "it's", "b": "x\ty", "c": "folded text", "d": null, "e": 1.5}));
    }

    #[test]
    fn openapi_3_is_imported() {
        let document = read_document(PETSTORE_YAML).unwrap();
        let http = to_http(&document, None).unwrap();
        assert!(http.contains("@baseUrl = https://eu.petstore.example.com/v1\n"), "{http}");
        assert!(http.contains("@token = \n@limit = 20\n@petId = 42\n@XRequestId = 00000000-0000-0000-0000-000000000000\n"), "{http}");
        assert!(http.contains("# ----- pets -----\n\n### List all pets\n# @name listPets\nGET {{baseUrl}}/pets?limit={{limit}}\nAccept: application/json\n"), "{http}");
        assert!(http.contains("### Create a pet\n# @name createPet\nPOST {{baseUrl}}/pets\nAuthorization: Bearer {{token}}\nContent-Type: application/json\n\n{\n  \"name\": \"Rex\",\n  \"tag\": \"string\",\n  \"born\": \"2024-01-01\",\n  \"kind\": \"dog\",\n  \"weight\": 0.0,\n  \"vaccinated\": false,\n  \"owners\": [\n    \"user@example.com\"\n  ]\n}\n"), "{http}");
        assert!(http.contains("GET {{baseUrl}}/pets/{{petId}}\nX-Request-Id: {{XRequestId}}\n"), "{http}");
        assert!(http.contains("# ----- Other -----\n\n### GET /health\nGET {{baseUrl}}/health\n"), "{http}");
        // The generated file reads back as requests.
        let file = super::super::httpfile::parse(&http);
        assert_eq!(file.requests.len(), 4);
        assert_eq!(file.requests[1].name.as_deref(), Some("createPet"));
        let pet = example(&document, &serde_json::json!({"$ref": "#/components/schemas/Pet"}), 0);
        assert!(pet.get("id").is_none() && pet.get("name").is_some(), "read-only properties are left out: {pet}");
    }

    #[test]
    fn swagger_2_is_imported() {
        let document = read_document(r##"{
          "swagger": "2.0", "info": { "title": "Old", "version": "1" },
          "host": "api.example.com", "basePath": "/v2", "schemes": ["http", "https"],
          "paths": {
            "/users/{id}": {
              "put": {
                "operationId": "updateUser", "tags": ["users"],
                "parameters": [
                  { "name": "id", "in": "path", "required": true, "type": "integer" },
                  { "name": "body", "in": "body", "schema": { "$ref": "#/definitions/User" } }
                ],
                "responses": { "200": { "description": "ok", "schema": { "$ref": "#/definitions/User" } } }
              }
            },
            "/login": { "post": { "parameters": [ { "name": "user", "in": "formData", "type": "string", "default": "ada" } ], "responses": {} } }
          },
          "definitions": { "User": { "type": "object", "properties": { "name": { "type": "string" }, "age": { "type": "integer" } } } }
        }"##)
        .unwrap();
        let http = to_http(&document, None).unwrap();
        assert!(http.contains("@baseUrl = https://api.example.com/v2\n@id = 0\n@user = ada\n"), "{http}");
        assert!(http.contains("### updateUser\n# @name updateUser\nPUT {{baseUrl}}/users/{{id}}\nAccept: application/json\nContent-Type: application/json\n\n{\n  \"name\": \"string\",\n  \"age\": 0\n}\n"), "{http}");
        assert!(http.contains("POST {{baseUrl}}/login\nContent-Type: application/x-www-form-urlencoded\n\nuser={{user}}\n"), "{http}");
        // A relative server takes the document's address.
        let relative = serde_json::json!({ "openapi": "3.0.0", "servers": [{ "url": "/api/v3" }], "paths": {} });
        assert_eq!(base_url(&relative, Some("https://petstore3.swagger.io/api/v3/openapi.json")), "https://petstore3.swagger.io/api/v3");
        assert_eq!(base_url(&relative, None), "http://localhost:5000/api/v3");
        assert!(to_http(&serde_json::json!({"openapi": "3.0.0"}), None).is_err());
    }
}
