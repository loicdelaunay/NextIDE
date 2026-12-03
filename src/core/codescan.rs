//! Security checks of the source: rules for well-known mistakes (secrets in the code, TLS
//! validation turned off, unsafe deserialization, SQL built from strings…) and a review by
//! the AI provider, which answers with findings in JSON.

use super::audit::Severity;
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Rule,
    Ai,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CodeFinding {
    pub file: PathBuf,
    /// 1-based.
    pub line: usize,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub fix: String,
    /// "CWE-89", or the rule id.
    pub reference: String,
    pub source: Source,
    /// The line of code, trimmed.
    pub snippet: String,
}

struct Rule {
    id: &'static str,
    title: &'static str,
    severity: Severity,
    cwe: &'static str,
    /// File extensions the rule applies to; empty: every text file.
    extensions: &'static [&'static str],
    pattern: &'static str,
    detail: &'static str,
    fix: &'static str,
}

const CODE: &[&str] = &["cs", "fs", "vb", "rs", "go", "js", "jsx", "ts", "tsx", "mjs", "cjs", "py", "java", "kt", "c", "cc", "cpp", "h", "hpp"];
const CS: &[&str] = &["cs", "vb", "fs", "cshtml", "razor"];
const JS: &[&str] = &["js", "jsx", "ts", "tsx", "mjs", "cjs", "vue", "svelte"];

const RULES: &[Rule] = &[
    Rule {
        id: "private-key",
        title: "Private key in the source",
        severity: Severity::Critical,
        cwe: "CWE-798",
        extensions: &[],
        pattern: r"-----BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED )?PRIVATE KEY-----",
        detail: "A private key committed with the code can be read by anyone with access to the repository or its history.",
        fix: "Remove it, revoke and replace the key, and load it from a secret store or an environment variable.",
    },
    Rule {
        id: "cloud-key",
        title: "Cloud or service access key",
        severity: Severity::High,
        cwe: "CWE-798",
        extensions: &[],
        pattern: r"\b(?:AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{36,}|xox[baprs]-[A-Za-z0-9-]{10,}|sk_live_[A-Za-z0-9]{20,}|AIza[0-9A-Za-z_-]{35})\b",
        detail: "This looks like a real access key (AWS, GitHub, Slack, Stripe or Google). Keys in the code leak with every copy of the repository.",
        fix: "Revoke the key, then read it from configuration that is not committed (user secrets, environment, vault).",
    },
    Rule {
        id: "hardcoded-secret",
        title: "Hard-coded password or secret",
        severity: Severity::High,
        cwe: "CWE-798",
        extensions: &[],
        pattern: r#"(?i)\b(?:password|passwd|pwd|secret|api[_-]?key|apikey|access[_-]?token|auth[_-]?token|client[_-]?secret)\b["']?\s*[:=]\s*["']([^"'\s]{6,})["']"#,
        detail: "A credential written in the code is shared with everyone who can read it and cannot be changed without a new build.",
        fix: "Move it to configuration that is not committed (user secrets, environment variables, a vault).",
    },
    Rule {
        id: "connection-string-password",
        title: "Password in a connection string",
        severity: Severity::Medium,
        cwe: "CWE-798",
        extensions: &["cs", "json", "config", "xml", "yml", "yaml", "env", "ini", "properties", "go", "rs", "js", "ts"],
        pattern: r"(?i)\b(?:password|pwd)\s*=\s*([^;'\x22\s]{4,})\s*;",
        detail: "The connection string carries a database password in clear text.",
        fix: "Use integrated authentication or a managed identity, or keep the connection string in user secrets / environment variables.",
    },
    Rule {
        id: "insecure-deserialization",
        title: "Unsafe deserializer",
        severity: Severity::High,
        cwe: "CWE-502",
        extensions: CS,
        pattern: r"\b(?:new\s+(?:BinaryFormatter|NetDataContractSerializer|SoapFormatter|LosFormatter|ObjectStateFormatter)\b|TypeNameHandling\s*=\s*TypeNameHandling\.(?:All|Auto|Objects|Arrays))",
        detail: "These deserializers (or Json.NET with TypeNameHandling) create the types named in the data: crafted input can run code.",
        fix: "Use System.Text.Json or DataContractSerializer with known types, and keep TypeNameHandling.None.",
    },
    Rule {
        id: "tls-validation-off",
        title: "Certificate validation turned off",
        severity: Severity::High,
        cwe: "CWE-295",
        extensions: CODE,
        pattern: r"(?:Certificate\w*ValidationCallback\s*\+?=.*=>\s*true|ServerCertificateCustomValidationCallback\s*=\s*HttpClientHandler\.DangerousAcceptAnyServerCertificateValidator|InsecureSkipVerify\s*:\s*true|rejectUnauthorized\s*:\s*false|NODE_TLS_REJECT_UNAUTHORIZED[^\n]*0|danger_accept_invalid_certs\(\s*true\s*\)|verify\s*=\s*False)",
        detail: "Accepting any certificate lets anyone on the network read and change the traffic (man in the middle).",
        fix: "Keep the validation; trust a specific certificate or CA when a server uses a private one.",
    },
    Rule {
        id: "weak-hash",
        title: "Weak hash algorithm (MD5 / SHA-1)",
        severity: Severity::Medium,
        cwe: "CWE-328",
        extensions: CODE,
        pattern: r#"(?:\b(?:MD5|SHA1)\.Create\(|new\s+(?:MD5|SHA1)(?:CryptoServiceProvider|Managed)\b|\bmd5\.(?:New|Sum)\(|\bsha1\.(?:New|Sum)\(|createHash\(\s*['"](?:md5|sha1)['"]|hashlib\.(?:md5|sha1)\()"#,
        detail: "MD5 and SHA-1 are broken for security uses: collisions can be computed and they are too fast for passwords.",
        fix: "Use SHA-256 or better for integrity, and a password hash (PBKDF2, bcrypt, Argon2) for passwords.",
    },
    Rule {
        id: "sql-concatenation",
        title: "SQL built from strings",
        severity: Severity::High,
        cwe: "CWE-89",
        extensions: CODE,
        pattern: r#"(?i)(?:["'`]\s*(?:select\s[^"'`]*\sfrom|insert\s+into|update\s+\w+\s+set|delete\s+from)\b[^"'`]*["'`]+\s*\+|\$"\s*(?:select\s[^"]*\sfrom|insert\s+into|update\s+\w+\s+set|delete\s+from)\b[^"]*\{|`\s*(?:select\s[^`]*\sfrom|insert\s+into|update\s+\w+\s+set|delete\s+from)\b[^`]*\$\{|(?:Sprintf|format)\(\s*["'](?:select\s[^"']*\sfrom|insert\s+into|update\s+\w+\s+set|delete\s+from)[^"']*%[sdv])"#,
        detail: "Values pasted into SQL text allow SQL injection when they come from users.",
        fix: "Use parameters (SqlParameter, $1 / ? placeholders, an ORM query) instead of building the text.",
    },
    Rule {
        id: "shell-command",
        title: "Command run through a shell",
        severity: Severity::Medium,
        cwe: "CWE-78",
        extensions: CODE,
        pattern: r#"(?:\bexec(?:Sync)?\(\s*(?:`[^`]*\$\{|["'][^"']*["']\s*\+)|Process\.Start\(\s*"(?:cmd(?:\.exe)?|powershell(?:\.exe)?|/bin/(?:ba)?sh)"|exec\.Command\(\s*"(?:sh|bash|cmd)"\s*,\s*"(?:-c|/c)"|shell\s*=\s*True)"#,
        detail: "A command line built from values and run by a shell allows command injection.",
        fix: "Start the program directly with an argument list, and validate the values passed to it.",
    },
    Rule {
        id: "eval",
        title: "Code evaluated from a string",
        severity: Severity::Medium,
        cwe: "CWE-95",
        extensions: JS,
        pattern: r#"(?:\beval\(|\bnew\s+Function\(|setTimeout\(\s*["'`])"#,
        detail: "Evaluating text as code runs whatever an attacker manages to put in it.",
        fix: "Parse data with JSON.parse and call functions directly.",
    },
    Rule {
        id: "html-injection",
        title: "HTML inserted without encoding",
        severity: Severity::Medium,
        cwe: "CWE-79",
        extensions: &["js", "jsx", "ts", "tsx", "mjs", "cjs", "vue", "svelte", "cshtml", "razor"],
        pattern: r"(?:\.innerHTML\s*=|\.outerHTML\s*=|dangerouslySetInnerHTML|document\.write\(|v-html=|@Html\.Raw\(|\(MarkupString\))",
        detail: "Markup built from data is interpreted by the browser: user input there allows cross-site scripting.",
        fix: "Insert text (textContent, normal binding) or sanitize the HTML with a vetted library.",
    },
    Rule {
        id: "cors-any-origin",
        title: "CORS open to every origin",
        severity: Severity::Low,
        cwe: "CWE-942",
        extensions: CODE,
        pattern: r#"(?:\.AllowAnyOrigin\(\)|Access-Control-Allow-Origin["']?\s*[:,]\s*["']\*["']|origin\s*:\s*["']\*["'])"#,
        detail: "Any web site may call this API from a visitor's browser.",
        fix: "List the origins that need access.",
    },
];

fn compiled() -> &'static Vec<(&'static Rule, Regex)> {
    static COMPILED: OnceLock<Vec<(&'static Rule, Regex)>> = OnceLock::new();
    COMPILED.get_or_init(|| RULES.iter().filter_map(|rule| Regex::new(rule.pattern).ok().map(|regex| (rule, regex))).collect())
}

/// Text files worth checking (code and configuration, not lock files or minified bundles).
pub fn is_checked(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    if matches!(name.as_str(), "package-lock.json" | "yarn.lock" | "pnpm-lock.yaml" | "cargo.lock" | "go.sum" | "project.assets.json") || name.contains(".min.") || name.ends_with(".designer.cs") {
        return false;
    }
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    CODE.contains(&extension.as_str())
        || CS.contains(&extension.as_str())
        || JS.contains(&extension.as_str())
        || matches!(extension.as_str(), "json" | "config" | "xml" | "yml" | "yaml" | "toml" | "env" | "ini" | "properties" | "sh" | "ps1" | "sql" | "tf")
        || name.starts_with(".env")
}

fn is_test_path(path: &Path) -> bool {
    let text = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    text.contains("/test/") || text.contains("/tests/") || text.contains(".tests/") || text.contains("_test.") || text.contains(".test.") || text.contains(".spec.") || text.contains("/__tests__/")
}

/// Values that are obviously not real secrets.
fn is_placeholder(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    let only = |c: char| value.chars().all(|x| x == c);
    only('*') || only('x') || only('X') || lower.contains("example") || lower.contains("changeme") || lower.contains("your") || lower.contains("placeholder") || lower.contains("dummy") || lower.contains("<") || lower.starts_with('$') || lower.starts_with("{{") || lower.starts_with("%") || lower == "password" || lower == "secret" || lower.starts_with("env:")
}

/// Checks one file's text with the rules.
pub fn check_text(path: &Path, text: &str) -> Vec<CodeFinding> {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let in_tests = is_test_path(path);
    let mut findings = Vec::new();
    for (rule, regex) in compiled() {
        if !rule.extensions.is_empty() && !rule.extensions.contains(&extension.as_str()) {
            continue;
        }
        for (index, line) in text.lines().enumerate() {
            if line.len() > 2000 {
                continue;
            }
            let Some(captures) = regex.captures(line) else { continue };
            if let Some(value) = captures.get(1) {
                if is_placeholder(value.as_str()) {
                    continue;
                }
            }
            // Secrets in tests are usually fixtures: still shown, one level lower.
            let severity = if in_tests && rule.cwe == "CWE-798" { lower(rule.severity) } else { rule.severity };
            findings.push(CodeFinding {
                file: path.to_path_buf(),
                line: index + 1,
                severity,
                title: rule.title.to_string(),
                detail: rule.detail.to_string(),
                fix: rule.fix.to_string(),
                reference: format!("{} · {}", rule.cwe, rule.id),
                source: Source::Rule,
                snippet: line.trim().chars().take(200).collect(),
            });
        }
    }
    findings
}

fn lower(severity: Severity) -> Severity {
    match severity {
        Severity::Critical => Severity::High,
        Severity::High => Severity::Medium,
        _ => Severity::Low,
    }
}

/// Checks the files with the rules (files over 1 MB are skipped).
pub fn check_files(files: &[PathBuf]) -> Vec<CodeFinding> {
    let mut findings = Vec::new();
    for path in files.iter().filter(|p| is_checked(p)) {
        if std::fs::metadata(path).map(|m| m.len() > 1024 * 1024).unwrap_or(true) {
            continue;
        }
        if let Ok(text) = std::fs::read_to_string(path) {
            findings.extend(check_text(path, &text));
        }
    }
    findings.sort_by(|a, b| a.severity.cmp(&b.severity).then(a.file.cmp(&b.file)).then(a.line.cmp(&b.line)));
    findings
}

// ------------------------------------------------------------------------------ AI review

/// One request to the AI provider: a few files, numbered.
#[derive(Debug, Clone)]
pub struct ReviewChunk {
    /// (absolute path, path as shown to the model)
    pub files: Vec<(PathBuf, String)>,
    pub prompt: String,
}

pub const REVIEW_INSTRUCTIONS: &str = "You are an application security reviewer inside an IDE. Review the source files the user sends \
(lines are numbered `N| code`) for real security vulnerabilities: injection (SQL, command, path, LDAP, XPath), cross-site scripting, \
broken authentication or authorization, insecure deserialization, secrets in code, weak or misused cryptography, disabled TLS validation, \
SSRF, open redirects, unsafe file handling, race conditions with security impact, unsafe memory use. Report only issues with evidence in \
the given code that an attacker could exploit; no style remarks, no speculation about code you cannot see. \
Answer with ONLY a JSON array, no prose and no markdown fences. Each item: \
{\"file\": \"<path exactly as given>\", \"line\": <number>, \"severity\": \"critical|high|medium|low\", \"title\": \"<short title>\", \
\"cwe\": \"CWE-<n>\", \"description\": \"<why it is exploitable, 1-3 sentences>\", \"fix\": \"<how to fix, 1-2 sentences>\"}. \
Answer [] when there is nothing to report.";

const RISK_WORDS: &[&str] = &[
    "sql", "query", "exec", "process", "command", "shell", "password", "secret", "token", "auth", "login", "jwt", "cookie", "session", "crypt", "hash", "cipher", "random",
    "deserial", "serialize", "upload", "download", "file", "path", "url", "redirect", "request", "http", "html", "cors", "admin", "role", "permission", "unsafe", "eval",
];

fn is_reviewable(path: &Path) -> bool {
    let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    (CODE.contains(&extension.as_str()) || matches!(extension.as_str(), "cshtml" | "razor" | "vue" | "svelte")) && !name.ends_with(".designer.cs") && !name.contains(".min.") && !name.ends_with(".g.cs")
}

/// How much a file deserves the review: risky words, rule findings, less for tests.
fn risk(path: &Path, text: &str) -> usize {
    let lower = text.to_ascii_lowercase();
    let words: usize = RISK_WORDS.iter().map(|w| lower.matches(w).count().min(20)).sum();
    let rules = check_text(path, text).len() * 25;
    let score = words + rules + 1;
    if is_test_path(path) { score / 5 } else { score }
}

/// Splits the files into requests of at most `chunk_chars`, the riskiest first, up to
/// `budget_chars` in all.
pub fn plan_review(root: &Path, files: &[PathBuf], budget_chars: usize, chunk_chars: usize) -> Vec<ReviewChunk> {
    let mut candidates: Vec<(usize, PathBuf, String)> = files
        .iter()
        .filter(|p| is_reviewable(p))
        .filter(|p| std::fs::metadata(p).map(|m| m.len() < 512 * 1024).unwrap_or(false))
        .filter_map(|p| std::fs::read_to_string(p).ok().map(|t| (risk(p, &t), p.clone(), t)))
        .filter(|(_, _, t)| !t.trim().is_empty())
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut chunks: Vec<ReviewChunk> = Vec::new();
    let mut used = 0;
    let mut current = ReviewChunk { files: vec![], prompt: String::new() };
    for (_, path, text) in candidates {
        if used >= budget_chars {
            break;
        }
        let shown = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        let mut numbered = String::new();
        for (index, line) in text.lines().enumerate() {
            let entry = format!("{:>4}| {}\n", index + 1, line);
            if numbered.len() + entry.len() > chunk_chars {
                numbered.push_str("     (truncated)\n");
                break;
            }
            numbered.push_str(&entry);
        }
        let block = format!("=== FILE: {shown} ===\n{numbered}\n");
        if !current.files.is_empty() && current.prompt.len() + block.len() > chunk_chars {
            chunks.push(std::mem::replace(&mut current, ReviewChunk { files: vec![], prompt: String::new() }));
        }
        used += block.len();
        current.prompt.push_str(&block);
        current.files.push((path, shown));
    }
    if !current.files.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// Reads the model's answer: a JSON array, possibly wrapped in prose or a code fence.
pub fn parse_review(answer: &str, chunk: &ReviewChunk) -> Result<Vec<CodeFinding>, String> {
    let start = answer.find('[');
    let end = answer.rfind(']');
    let (Some(start), Some(end)) = (start, end) else {
        return if answer.trim().is_empty() { Ok(vec![]) } else { Err(format!("The model did not answer with a list of findings: {}", answer.chars().take(200).collect::<String>())) };
    };
    if end < start {
        return Err("The model's answer could not be read.".into());
    }
    let items: Vec<serde_json::Value> = serde_json::from_str(&answer[start..=end]).map_err(|e| format!("The model's answer could not be read: {e}"))?;
    let mut findings = Vec::new();
    for item in items {
        let text = |key: &str| item.get(key).and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
        let shown = text("file").replace('\\', "/");
        let Some((path, _)) = chunk.files.iter().find(|(_, s)| *s == shown || shown.ends_with(s.as_str()) || s.ends_with(shown.as_str()) && !shown.is_empty()) else { continue };
        let line = item.get("line").and_then(|l| l.as_u64().or_else(|| l.as_str().and_then(|s| s.trim().parse().ok()))).unwrap_or(1).max(1) as usize;
        let title = text("title");
        if title.is_empty() {
            continue;
        }
        let snippet = std::fs::read_to_string(path).ok().and_then(|t| t.lines().nth(line - 1).map(|l| l.trim().chars().take(200).collect())).unwrap_or_default();
        findings.push(CodeFinding {
            file: path.clone(),
            line,
            severity: Severity::from_text(&text("severity")).unwrap_or(Severity::Medium),
            title,
            detail: text("description"),
            fix: text("fix"),
            reference: text("cwe"),
            source: Source::Ai,
            snippet,
        });
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_find_common_mistakes() {
        let cs = "var key = \"-----BEGIN RSA PRIVATE KEY-----\";\nvar password = \"hunter2secret\";\nvar placeholder = \"your-password-here\";\nvar f = new BinaryFormatter();\nvar sql = \"SELECT * FROM users WHERE name = '\" + name + \"'\";\nvar h = MD5.Create();\nhandler.ServerCertificateCustomValidationCallback = (a, b, c, d) => true;\n";
        let findings = check_text(Path::new("/p/src/Store.cs"), cs);
        let ids: Vec<&str> = findings.iter().map(|f| f.reference.split(" · ").nth(1).unwrap_or("")).collect();
        for expected in ["private-key", "hardcoded-secret", "insecure-deserialization", "sql-concatenation", "weak-hash", "tls-validation-off"] {
            assert!(ids.contains(&expected), "{expected} not in {ids:?}");
        }
        assert!(!findings.iter().any(|f| f.line == 3), "placeholder reported: {findings:?}");
        // Secrets in tests are one level lower.
        let test = check_text(Path::new("/p/tests/LoginTests.cs"), "var password = \"hunter2secret\";");
        assert_eq!(test[0].severity, Severity::Medium);
        let js = check_text(Path::new("/p/src/view.js"), "el.innerHTML = data;\nexec(`ls ${dir}`);\nconst q = `SELECT * FROM t WHERE id = ${id}`;\n");
        assert_eq!(js.len(), 3, "{js:?}");
        let go = check_text(Path::new("/p/main.go"), "tls.Config{InsecureSkipVerify: true}\nq := fmt.Sprintf(\"SELECT * FROM t WHERE id = %s\", id)\n");
        assert_eq!(go.len(), 2, "{go:?}");
        assert!(check_text(Path::new("/p/a.cs"), "var x = 1;").is_empty());
    }

    #[test]
    fn plans_and_reads_a_review() {
        let dir = std::env::temp_dir().join(format!("nextide-review-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/Db.cs"), "class Db {\n  void Find(string name) {\n    var sql = \"SELECT * FROM users WHERE name = '\" + name + \"'\";\n  }\n}\n").unwrap();
        std::fs::write(dir.join("src/Plain.cs"), "class Plain { }\n").unwrap();
        let files = vec![dir.join("src/Plain.cs"), dir.join("src/Db.cs")];
        let chunks = plan_review(&dir, &files, 100_000, 30_000);
        assert_eq!(chunks.len(), 1);
        // The riskiest file first.
        assert_eq!(chunks[0].files[0].1, "src/Db.cs");
        assert!(chunks[0].prompt.contains("   3|     var sql"));
        let answer = "Here you go:\n```json\n[{\"file\": \"src/Db.cs\", \"line\": 3, \"severity\": \"high\", \"title\": \"SQL injection\", \"cwe\": \"CWE-89\", \"description\": \"name is concatenated\", \"fix\": \"Use a parameter\"}, {\"file\": \"elsewhere.cs\", \"line\": 1, \"title\": \"x\"}]\n```";
        let findings = parse_review(answer, &chunks[0]).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!((findings[0].line, findings[0].severity, findings[0].source), (3, Severity::High, Source::Ai));
        assert!(findings[0].snippet.starts_with("var sql"));
        assert_eq!(parse_review("[]", &chunks[0]).unwrap().len(), 0);
        assert!(parse_review("I cannot help", &chunks[0]).is_err());
        // Small chunks: one file per request.
        assert_eq!(plan_review(&dir, &files, 100_000, 120).len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
