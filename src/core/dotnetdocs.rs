//! Documentation of the .NET framework (System.*, Microsoft.AspNetCore.*…) read from the
//! XML files of the reference packs installed with the SDK, as Rider and VS Code show it: on
//! hover before the language server answers (or without it), to complete a server answer
//! that has no text, and with the link to its page on Microsoft Learn.
//!
//! The type summaries are indexed once in the background; a member's documentation is read
//! on demand from the file of its type.

use super::docs::{CardKind, DocCard};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemberDoc {
    pub summary: String,
    pub params: Vec<(String, String)>,
    pub returns: String,
    pub remarks: String,
}

#[derive(Debug, Clone)]
pub struct TypeDoc {
    /// "System.Collections.Generic.List`1".
    pub full: String,
    pub file: PathBuf,
    pub summary: String,
}

#[derive(Default)]
pub struct Index {
    /// By simple name ("DateTime", "List").
    types: HashMap<String, Vec<TypeDoc>>,
}

enum State {
    Idle,
    Loading,
    Ready(Arc<Index>),
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::Idle));

/// The folders of XML documentation of the newest reference packs under `dotnet_root`.
pub fn reference_dirs(dotnet_root: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for pack in ["Microsoft.NETCore.App.Ref", "Microsoft.AspNetCore.App.Ref", "Microsoft.WindowsDesktop.App.Ref"] {
        let Ok(versions) = std::fs::read_dir(dotnet_root.join("packs").join(pack)) else { continue };
        let version_key = |p: &PathBuf| -> Vec<u64> { p.file_name().and_then(|n| n.to_str()).unwrap_or("").split(['.', '-']).map(|s| s.parse().unwrap_or(0)).collect() };
        let Some(newest) = versions.flatten().map(|e| e.path()).filter(|p| p.is_dir()).max_by_key(version_key) else { continue };
        let Ok(frameworks) = std::fs::read_dir(newest.join("ref")) else { continue };
        if let Some(tfm) = frameworks.flatten().map(|e| e.path()).filter(|p| p.is_dir()).max_by_key(version_key) {
            dirs.push(tfm);
        }
    }
    dirs
}

/// Starts indexing (once) the documentation of the framework installed at `dotnet_root`.
pub fn load_in_background(dotnet_roots: Vec<PathBuf>) {
    {
        let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
        if !matches!(*state, State::Idle) {
            return;
        }
        *state = State::Loading;
    }
    std::thread::spawn(move || {
        let dirs: Vec<PathBuf> = dotnet_roots.iter().flat_map(|r| reference_dirs(r)).collect();
        let index = build_index(&dirs);
        *STATE.lock().unwrap_or_else(|p| p.into_inner()) = State::Ready(Arc::new(index));
    });
}

pub fn index() -> Option<Arc<Index>> {
    match &*STATE.lock().unwrap_or_else(|p| p.into_inner()) {
        State::Ready(index) => Some(index.clone()),
        _ => None,
    }
}

static MEMBER: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?s)<member name="([TMPFE]):([^"]+)">(.*?)</member>"#).unwrap());

pub fn build_index(dirs: &[PathBuf]) -> Index {
    let mut index = Index::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else { continue };
        for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "xml")) {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            for captures in MEMBER.captures_iter(&text) {
                if &captures[1] != "T" {
                    continue;
                }
                let full = captures[2].to_string();
                let simple = simple_name(&full);
                let summary = section(&captures[3], "summary");
                index.types.entry(simple).or_default().push(TypeDoc { full, file: path.clone(), summary });
            }
        }
    }
    // The System namespaces first, then the shortest ones.
    for list in index.types.values_mut() {
        list.sort_by_key(|t| (!t.full.starts_with("System."), t.full.matches('.').count(), t.full.len()));
    }
    index
}

/// "System.Collections.Generic.List`1" → "List".
fn simple_name(full: &str) -> String {
    let last = full.rsplit(['.', '+']).next().unwrap_or(full);
    last.split('`').next().unwrap_or(last).to_string()
}

/// The text of `<tag>…</tag>` in a member's XML, as plain text with `code` marks.
fn section(xml: &str, tag: &str) -> String {
    let Some(start) = xml.find(&format!("<{tag}>")) else { return String::new() };
    let rest = &xml[start + tag.len() + 2..];
    let end = rest.find(&format!("</{tag}>")).unwrap_or(rest.len());
    plain(&rest[..end])
}

static CREF: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"<see(?:also)? cref="(?:([A-Z]):)?([^"]+)"\s*/>"#).unwrap());
static LANGWORD: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"<see langword="([^"]+)"\s*/>"#).unwrap());
static PARAMREF: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"<(?:type)?paramref name="([^"]+)"\s*/>"#).unwrap());
static TAG: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"<[^>]+>").unwrap());

/// XML doc markup to Markdown-ish text: references by their short name in code marks.
fn plain(xml: &str) -> String {
    let text = CREF.replace_all(xml, |c: &regex::Captures| {
        let target = c[2].split('(').next().unwrap_or(&c[2]);
        let mut parts: Vec<&str> = target.rsplit('.').take(2).collect();
        parts.reverse();
        // A member keeps its type (`DateTime.Now`), a type is named alone (`DateTime`).
        let member = matches!(c.get(1).map(|m| m.as_str()), Some("M" | "P" | "F" | "E"));
        let short = if member && parts.len() == 2 { parts.join(".") } else { parts.last().copied().unwrap_or(target).to_string() };
        format!("`{}`", short.split('`').next().unwrap_or(&short))
    });
    let text = LANGWORD.replace_all(&text, "`$1`");
    let text = PARAMREF.replace_all(&text, "`$1`");
    let text = text.replace("<c>", "`").replace("</c>", "`").replace("<para>", "\n\n").replace("</para>", "\n\n");
    let text = TAG.replace_all(&text, "");
    let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&");
    // Collapse the XML indentation, keep paragraph breaks.
    text.split("\n\n").map(|p| p.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("\n\n")
}

fn member_doc(xml: &str) -> MemberDoc {
    static PARAM: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?s)<param name="([^"]+)">(.*?)</param>"#).unwrap());
    MemberDoc {
        summary: section(xml, "summary"),
        params: PARAM.captures_iter(xml).map(|c| (c[1].to_string(), plain(&c[2]))).collect(),
        returns: section(xml, "returns"),
        remarks: section(xml, "remarks"),
    }
}

/// Page of a type or member on Microsoft Learn ("System.DateTime.UtcNow" →
/// …/api/system.datetime.utcnow, "List`1" → list-1).
pub fn learn_url(full: &str) -> String {
    let path = full.split('(').next().unwrap_or(full).replace('`', "-").replace('+', ".").to_lowercase();
    format!("https://learn.microsoft.com/dotnet/api/{path}")
}

impl Index {
    pub fn type_doc(&self, simple: &str) -> Option<&TypeDoc> {
        self.types.get(simple).and_then(|list| list.first())
    }

    /// A member of a framework type: the first overload documented, with the number of
    /// overloads.
    pub fn member(&self, type_simple: &str, member: &str) -> Option<(String, MemberDoc, usize)> {
        let owner = self.type_doc(type_simple)?;
        let text = std::fs::read_to_string(&owner.file).ok()?;
        let prefix = format!("{}.{member}", owner.full);
        let mut found: Option<(String, MemberDoc)> = None;
        let mut overloads = 0;
        for captures in MEMBER.captures_iter(&text) {
            let id = &captures[2];
            let Some(rest) = id.strip_prefix(&prefix) else { continue };
            if !(rest.is_empty() || rest.starts_with('(') || rest.starts_with('`')) || &captures[1] == "T" {
                continue;
            }
            overloads += 1;
            if found.is_none() {
                found = Some((id.to_string(), member_doc(&captures[3])));
            }
        }
        found.map(|(id, doc)| (id, doc, overloads))
    }

    /// The card of a type.
    pub fn type_card(&self, simple: &str) -> Option<DocCard> {
        let doc = self.type_doc(simple)?;
        let namespace = doc.full.rsplit_once('.').map(|(ns, _)| ns.to_string()).unwrap_or_default();
        let mut card = DocCard::new(CardKind::Symbol(super::syntax::SymbolKind::Class), simple_name(&doc.full), format!("type · {namespace}"), ".NET reference");
        card.body = super::docs::parse_markdown(&doc.summary, super::syntax::Language::CSharp);
        card.link = Some(learn_url(&doc.full));
        Some(card)
    }

    /// The card of `Type.Member`.
    pub fn member_card(&self, type_simple: &str, member: &str) -> Option<DocCard> {
        let (id, doc, overloads) = self.member(type_simple, member)?;
        let owner = simple_name(id.split('(').next().unwrap_or(&id).rsplit_once('.').map(|(t, _)| t).unwrap_or(""));
        let subtitle = if overloads > 1 { format!("member · {owner} · {overloads} overloads") } else { format!("member · {owner}") };
        let mut card = DocCard::new(CardKind::Info, member, subtitle, ".NET reference");
        card.body = super::docs::parse_markdown(&markdown(&doc), super::syntax::Language::CSharp);
        card.link = Some(learn_url(&id));
        Some(card)
    }

    /// For a server answer without text: the documentation of the symbol its signature names
    /// ("readonly struct System.DateTime", "DateTime DateTime.UtcNow { get; }").
    pub fn for_signature(&self, signature: &str) -> Option<(String, String)> {
        static MEMBER_SIGNATURE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"([A-Za-z_][\w]*)(?:<[^>]*>)?\.([A-Za-z_]\w*)\s*(?:[(<{\[]|$)").unwrap());
        let first = signature.lines().next().unwrap_or("");
        if let Some(c) = MEMBER_SIGNATURE.captures(first) {
            if let Some((id, doc, _)) = self.member(&c[1], &c[2]) {
                return Some((markdown(&doc), learn_url(&id)));
            }
        }
        // A type: its last dotted name.
        let name = first.split(['(', '{', ':', '<']).next().unwrap_or(first).split_whitespace().last().unwrap_or("");
        let doc = self.type_doc(&simple_name(name))?;
        (!doc.summary.is_empty()).then(|| (doc.summary.clone(), learn_url(&doc.full)))
    }
}

fn markdown(doc: &MemberDoc) -> String {
    let mut text = doc.summary.clone();
    if !doc.params.is_empty() {
        text.push_str("\n\n**Parameters**");
        for (name, description) in &doc.params {
            text.push_str(&format!("\n\n`{name}` — {description}"));
        }
    }
    if !doc.returns.is_empty() {
        text.push_str(&format!("\n\n**Returns** — {}", doc.returns));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn reads_reference_docs() {
        let dir = TempDir::new();
        let pack = dir.0.join("packs").join("Microsoft.NETCore.App.Ref");
        let old = pack.join("9.0.1").join("ref").join("net9.0");
        let new = pack.join("10.0.15").join("ref").join("net10.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(
            new.join("System.Runtime.xml"),
            r#"<?xml version="1.0"?><doc><members>
            <member name="T:System.DateTime"><summary>Represents an instant in time, typically expressed as a date and time of day.</summary></member>
            <member name="P:System.DateTime.UtcNow"><summary>Gets a <see cref="T:System.DateTime" /> object that is set to the current date and time, expressed as UTC.</summary><returns>An object whose value is the current UTC date and time.</returns></member>
            <member name="M:System.DateTime.AddDays(System.Double)"><summary>Returns a new <see cref="T:System.DateTime" /> that adds the specified number of days.</summary><param name="value">A number of whole and fractional days. Can be <see langword="null" />.</param></member>
            <member name="M:System.DateTime.AddDaysUtc"><summary>Other.</summary></member>
            <member name="T:System.Collections.Generic.List`1"><summary>Represents a strongly typed list of objects.</summary></member>
            </members></doc>"#,
        )
        .unwrap();
        assert_eq!(reference_dirs(&dir.0), vec![new.clone()]);
        let index = build_index(&reference_dirs(&dir.0));
        assert_eq!(index.type_doc("List").map(|t| t.full.as_str()), Some("System.Collections.Generic.List`1"));
        let card = index.type_card("DateTime").unwrap();
        assert_eq!(card.link.as_deref(), Some("https://learn.microsoft.com/dotnet/api/system.datetime"));
        let (id, doc, overloads) = index.member("DateTime", "AddDays").unwrap();
        assert_eq!((id.as_str(), overloads), ("System.DateTime.AddDays(System.Double)", 1));
        assert_eq!(doc.params, vec![("value".to_string(), "A number of whole and fractional days. Can be `null`.".to_string())]);
        assert_eq!(index.member("DateTime", "UtcNow").unwrap().1.summary, "Gets a `DateTime` object that is set to the current date and time, expressed as UTC.");
        let (text, link) = index.for_signature("DateTime DateTime.UtcNow { get; }").unwrap();
        assert!(text.contains("expressed as UTC") && text.contains("**Returns**"), "{text}");
        assert_eq!(link, "https://learn.microsoft.com/dotnet/api/system.datetime.utcnow");
        assert!(index.for_signature("readonly struct System.DateTime").unwrap().0.starts_with("Represents an instant"));
        assert_eq!(learn_url("System.Collections.Generic.List`1"), "https://learn.microsoft.com/dotnet/api/system.collections.generic.list-1");
    }
}
