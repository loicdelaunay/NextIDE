//! cURL commands and .http requests: "Paste cURL" reads a command copied from a browser, a
//! README or a terminal (bash or Windows cmd quoting) into a request; "Copy as cURL" writes a
//! request as a command.

use super::httpfile::ResolvedRequest;
use base64::Engine;

/// A request read from a cURL command.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CurlRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    /// The body, files as `< ./path` lines (multipart) or the whole body (`@file`).
    pub body: String,
}

impl CurlRequest {
    fn header(&self, name: &str) -> bool {
        self.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }

    /// The request as a block of an .http file.
    pub fn to_http(&self, title: Option<&str>) -> String {
        let mut text = String::new();
        if let Some(title) = title {
            text.push_str(&format!("### {title}\n"));
        }
        text.push_str(&format!("{} {}\n", self.method, self.url));
        for (key, value) in &self.headers {
            text.push_str(&format!("{key}: {value}\n"));
        }
        if !self.body.is_empty() {
            text.push('\n');
            text.push_str(&self.body);
            text.push('\n');
        }
        text
    }
}

/// Splits a command line into words: bash quoting (`'…'`, `"…"`, `$'…'`, `\` escapes and
/// line continuations) or, when it looks like it, Windows cmd (`^` escapes and continuations).
fn words(command: &str) -> Result<Vec<String>, String> {
    let cmd_style = command.contains("^\"") || command.lines().any(|l| l.trim_end().ends_with(" ^"));
    let text: String = if cmd_style {
        // `^` escapes the next character (a newline: a continuation).
        let mut out = String::new();
        let mut chars = command.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '^' {
                match chars.next() {
                    Some('\r') => {
                        if chars.peek() == Some(&'\n') {
                            chars.next();
                        }
                    }
                    Some('\n') => {}
                    Some(next) => out.push(next),
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        out
    } else {
        command.to_string()
    };
    let mut words = Vec::new();
    let mut current = String::new();
    let mut started = false;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if !cmd_style => {
                match chars.get(i + 1) {
                    Some('\n') => {}
                    Some('\r') if chars.get(i + 2) == Some(&'\n') => i += 1,
                    Some(next) => {
                        current.push(*next);
                        started = true;
                    }
                    None => {}
                }
                i += 2;
                continue;
            }
            '\'' if !cmd_style => {
                let close = chars[i + 1..].iter().position(|c| *c == '\'').ok_or("A single quote is not closed.")?;
                current.extend(&chars[i + 1..i + 1 + close]);
                started = true;
                i += close + 2;
                continue;
            }
            '$' if !cmd_style && chars.get(i + 1) == Some(&'\'') => {
                // ANSI-C quoting: $'line\nnext'.
                i += 2;
                while i < chars.len() && chars[i] != '\'' {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                        current.push(match chars[i] {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        });
                    } else {
                        current.push(chars[i]);
                    }
                    i += 1;
                }
                started = true;
                i += 1;
                continue;
            }
            '"' => {
                i += 1;
                loop {
                    let Some(&inner) = chars.get(i) else { return Err("A double quote is not closed.".into()) };
                    if inner == '"' {
                        break;
                    }
                    if inner == '\\' && matches!(chars.get(i + 1), Some('"' | '\\' | '$' | '`')) {
                        current.push(chars[i + 1]);
                        i += 2;
                        continue;
                    }
                    if inner == '\\' && !cmd_style && chars.get(i + 1) == Some(&'\n') {
                        i += 2;
                        continue;
                    }
                    current.push(inner);
                    i += 1;
                }
                started = true;
                i += 1;
                continue;
            }
            c if c.is_whitespace() => {
                if started {
                    words.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
        i += 1;
    }
    if started {
        words.push(current);
    }
    Ok(words)
}

/// Options that take a value and are not read.
const SKIPPED_WITH_VALUE: [&str; 22] = [
    "-o", "--output", "-m", "--max-time", "--connect-timeout", "-x", "--proxy", "-w", "--write-out", "--retry", "-c", "--cookie-jar", "--cacert", "--cert", "--key", "-E", "-r", "--range", "--limit-rate", "-T", "--upload-file", "--resolve",
];

/// Reads a cURL command.
pub fn parse(command: &str) -> Result<CurlRequest, String> {
    let words = words(command.trim())?;
    let mut iter = words.into_iter().peekable();
    match iter.peek() {
        Some(first) if first == "curl" || first.ends_with("/curl") || first.eq_ignore_ascii_case("curl.exe") => {
            iter.next();
        }
        Some(_) => {}
        None => return Err("The command is empty.".into()),
    }
    let mut request = CurlRequest::default();
    let mut method: Option<String> = None;
    let mut data: Vec<String> = Vec::new();
    let mut form: Vec<String> = Vec::new();
    let (mut get, mut json, mut head) = (false, false, false);
    let mut url: Option<String> = None;
    // Value of an option: attached (`-XPOST`, `--data=x`) or the next word.
    fn value(option: &str, attached: Option<String>, iter: &mut std::iter::Peekable<std::vec::IntoIter<String>>) -> Result<String, String> {
        attached.or_else(|| iter.next()).ok_or(format!("{option} needs a value."))
    }
    while let Some(word) = iter.next() {
        let (option, attached): (String, Option<String>) = if let Some(long) = word.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, v)) => (format!("--{name}"), Some(v.to_string())),
                None => (word.clone(), None),
            }
        } else if word.starts_with('-') && word.len() > 2 && !word.starts_with("--") {
            let letter = &word[..2];
            // `-sSL`: several flags; `-XPOST`, `-HAccept: x`: a flag and its value.
            if matches!(letter, "-X" | "-H" | "-d" | "-u" | "-F" | "-b" | "-A" | "-e" | "-o" | "-m" | "-x" | "-w" | "-c") {
                (letter.to_string(), Some(word[2..].to_string()))
            } else {
                let flags: Vec<char> = word[1..].chars().collect();
                for flag in &flags {
                    match flag {
                        'G' => get = true,
                        'I' => head = true,
                        _ => {}
                    }
                }
                continue;
            }
        } else {
            (word.clone(), None)
        };
        match option.as_str() {
            "-X" | "--request" => method = Some(value(&option, attached, &mut iter)?.to_ascii_uppercase()),
            "-H" | "--header" => {
                let header = value(&option, attached, &mut iter)?;
                if let Some((key, v)) = header.split_once(':') {
                    request.headers.push((key.trim().to_string(), v.trim().to_string()));
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-ascii" | "--data-urlencode" => {
                let v = value(&option, attached, &mut iter)?;
                let v = match (option.as_str(), v.strip_prefix('@')) {
                    ("--data-raw", _) | (_, None) => v,
                    (_, Some(file)) => format!("< {file}"),
                };
                data.push(if option == "--data-urlencode" { urlencode_pair(&v) } else { v });
            }
            "--json" => {
                json = true;
                data.push(value(&option, attached, &mut iter)?);
            }
            "-F" | "--form" | "--form-string" => form.push(value(&option, attached, &mut iter)?),
            "-u" | "--user" => {
                let credentials = value(&option, attached, &mut iter)?;
                request.headers.push(("Authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(credentials.as_bytes()))));
            }
            "-b" | "--cookie" => {
                let cookie = value(&option, attached, &mut iter)?;
                // Without `=` it names a cookie file, which is not read.
                if cookie.contains('=') {
                    request.headers.push(("Cookie".into(), cookie));
                }
            }
            "-A" | "--user-agent" => request.headers.push(("User-Agent".into(), value(&option, attached, &mut iter)?)),
            "-e" | "--referer" => request.headers.push(("Referer".into(), value(&option, attached, &mut iter)?)),
            "--url" => url = Some(value(&option, attached, &mut iter)?),
            "-G" | "--get" => get = true,
            "-I" | "--head" => head = true,
            o if SKIPPED_WITH_VALUE.contains(&o) => {
                value(&option, attached, &mut iter)?;
            }
            o if o.starts_with('-') && o.len() > 1 => {} // --compressed, -s, -k, -L, -v…
            _ => {
                if url.is_none() {
                    url = Some(word);
                }
            }
        }
    }
    let mut url = url.ok_or("No address in the command.")?;
    if !url.contains("://") {
        url = format!("http://{url}");
    }
    if json {
        if !request.header("Content-Type") {
            request.headers.push(("Content-Type".into(), "application/json".into()));
        }
        if !request.header("Accept") {
            request.headers.push(("Accept".into(), "application/json".into()));
        }
    }
    if get && !data.is_empty() {
        let query = data.join("&");
        url = if url.contains('?') { format!("{url}&{query}") } else { format!("{url}?{query}") };
        data.clear();
    }
    if !form.is_empty() {
        let boundary = "WebAppBoundary";
        let mut body = String::new();
        for field in &form {
            let (name, v) = field.split_once('=').unwrap_or((field, ""));
            body.push_str(&format!("--{boundary}\n"));
            match v.strip_prefix('@').or_else(|| v.strip_prefix('<')) {
                Some(file) => {
                    let mut parts = file.split(';');
                    let path = parts.next().unwrap_or("");
                    let content_type = parts.find_map(|p| p.trim().strip_prefix("type=")).unwrap_or("application/octet-stream");
                    let file_name = path.rsplit(['/', '\\']).next().unwrap_or(path);
                    body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"; filename=\"{file_name}\"\nContent-Type: {content_type}\n\n< {path}\n"));
                }
                None => body.push_str(&format!("Content-Disposition: form-data; name=\"{name}\"\n\n{v}\n")),
            }
        }
        body.push_str(&format!("--{boundary}--"));
        request.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-type"));
        request.headers.push(("Content-Type".into(), format!("multipart/form-data; boundary={boundary}")));
        request.body = body;
    } else if !data.is_empty() {
        request.body = data.join("&");
        if !request.header("Content-Type") {
            request.headers.push(("Content-Type".into(), "application/x-www-form-urlencoded".into()));
        }
        // A JSON body is easier to read indented.
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&request.body) {
            if value.is_object() || value.is_array() {
                request.body = serde_json::to_string_pretty(&value).unwrap_or_else(|_| request.body.clone());
            }
        }
    }
    let has_body = !request.body.is_empty();
    request.method = method.unwrap_or_else(|| {
        if head {
            "HEAD".into()
        } else if has_body {
            "POST".into()
        } else {
            "GET".into()
        }
    });
    request.url = url;
    Ok(request)
}

/// `name=value` of `--data-urlencode`: the value encoded.
fn urlencode_pair(text: &str) -> String {
    let encode = |s: &str| url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>();
    match text.split_once('=') {
        Some((name, value)) => format!("{name}={}", encode(value)),
        None => encode(text),
    }
}

/// A word for bash: single quotes when needed.
fn quote(text: &str) -> String {
    if !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c)) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// "Copy as cURL": the request as a bash command, one option per line.
pub fn to_curl(request: &ResolvedRequest) -> String {
    let mut parts = vec![format!("curl -X {} {}", request.method, quote(&request.url))];
    for (key, value) in &request.headers {
        parts.push(format!("-H {}", quote(&format!("{key}: {value}"))));
    }
    if request.bytes.is_some() {
        parts.push("--data-binary @body.bin".into());
    } else if !request.body.is_empty() {
        parts.push(format!("--data-raw {}", quote(&request.body)));
    }
    parts.join(" \\\n  ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bash_commands() {
        // As Chrome copies it (bash).
        let chrome = "curl 'https://api.example.com/v1/items?page=2' \\\n  -H 'accept: application/json' \\\n  -H 'authorization: Bearer abc' \\\n  -H 'content-type: application/json' \\\n  --data-raw '{\"name\":\"Pen\",\"tags\":[\"a\"]}' \\\n  --compressed";
        let request = parse(chrome).unwrap();
        assert_eq!((request.method.as_str(), request.url.as_str()), ("POST", "https://api.example.com/v1/items?page=2"));
        assert_eq!(request.headers.len(), 3);
        assert_eq!(request.body, "{\n  \"name\": \"Pen\",\n  \"tags\": [\n    \"a\"\n  ]\n}");
        assert!(request.to_http(Some("Items")).starts_with("### Items\nPOST https://api.example.com/v1/items?page=2\naccept: application/json\n"));

        let request = parse("curl -sSL -XPUT -u ada:secret \"http://localhost:5000/users/1\" -d \"name=Ada Lovelace\" -d 'x=1'").unwrap();
        assert_eq!((request.method.as_str(), request.body.as_str()), ("PUT", "name=Ada Lovelace&x=1"));
        assert!(request.headers.contains(&("Authorization".into(), "Basic YWRhOnNlY3JldA==".into())));
        assert!(request.headers.contains(&("Content-Type".into(), "application/x-www-form-urlencoded".into())));

        let request = parse("curl -G https://x.dev/search --data-urlencode 'q=a b' -d limit=5 -b 'session=1; theme=dark' -A NextIDE").unwrap();
        assert_eq!((request.method.as_str(), request.url.as_str(), request.body.as_str()), ("GET", "https://x.dev/search?q=a+b&limit=5", ""));
        assert!(request.headers.contains(&("Cookie".into(), "session=1; theme=dark".into())) && request.headers.contains(&("User-Agent".into(), "NextIDE".into())));

        let request = parse("curl --json '{\"a\":1}' --url localhost:8080/api -o out.json").unwrap();
        assert_eq!((request.method.as_str(), request.url.as_str()), ("POST", "http://localhost:8080/api"));
        assert!(request.headers.contains(&("Content-Type".into(), "application/json".into())) && request.headers.contains(&("Accept".into(), "application/json".into())));

        let request = parse("curl -F 'title=Report' -F 'file=@./docs/r.pdf;type=application/pdf' https://x.dev/upload").unwrap();
        assert_eq!(request.method, "POST");
        assert!(request.headers.contains(&("Content-Type".into(), "multipart/form-data; boundary=WebAppBoundary".into())));
        assert!(request.body.contains("name=\"file\"; filename=\"r.pdf\"\nContent-Type: application/pdf\n\n< ./docs/r.pdf\n"), "{}", request.body);
        assert!(request.body.ends_with("--WebAppBoundary--"));

        let request = parse("curl -d @payload.json -H 'Content-Type: application/json' http://x/y").unwrap();
        assert_eq!(request.body, "< payload.json");
        assert_eq!(parse("curl -I https://x").unwrap().method, "HEAD");
        assert!(parse("curl -H 'x").is_err() && parse("curl -s").is_err());
        assert_eq!(words("echo $'a\\nb' \"c \\\"d\\\"\" e\\ f").unwrap(), ["echo", "a\nb", "c \"d\"", "e f"]);
    }

    #[test]
    fn reads_windows_commands() {
        // As Chrome copies it (cmd).
        let cmd = "curl ^\"https://api.example.com/items^\" ^\n  -H ^\"accept: */*^\" ^\n  -H ^\"content-type: application/json^\" ^\n  --data-raw ^\"^{^\\^\"name^\\^\":^\\^\"Pen^\\^\"^}^\"";
        let request = parse(cmd).unwrap();
        assert_eq!((request.method.as_str(), request.url.as_str()), ("POST", "https://api.example.com/items"));
        assert_eq!(request.headers[0], ("accept".to_string(), "*/*".to_string()));
        assert_eq!(request.body, "{\n  \"name\": \"Pen\"\n}");
    }

    #[test]
    fn writes_commands() {
        let request = ResolvedRequest { method: "POST".into(), url: "http://localhost:5000/items?a=1&b=2".into(), headers: vec![("Content-Type".into(), "application/json".into())], body: "{\"n\":\"it's\"}".into(), bytes: None };
        let command = to_curl(&request);
        assert_eq!(command, "curl -X POST 'http://localhost:5000/items?a=1&b=2' \\\n  -H 'Content-Type: application/json' \\\n  --data-raw '{\"n\":\"it'\\''s\"}'");
        // And back.
        let back = parse(&command).unwrap();
        assert_eq!((back.method.as_str(), back.url.as_str(), back.headers.clone()), ("POST", request.url.as_str(), request.headers.clone()));
        assert_eq!(serde_json::from_str::<serde_json::Value>(&back.body).unwrap(), serde_json::json!({"n": "it's"}));
    }
}
