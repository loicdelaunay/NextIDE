//! `.resx` resource files: parsing, the culture files next to a neutral one
//! (`Strings.resx`, `Strings.fr.resx`, `Strings.de-DE.resx`…) seen as one table, and edits
//! written back without disturbing the rest of the file: the header, the schema, comments and
//! every `<data>` node that was not changed keep their exact bytes, encoding and line endings.

use std::ops::Range;
use std::path::{Path, PathBuf};

/// One `<data>` node.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub name: String,
    pub value: String,
    pub comment: Option<String>,
    /// `type` and `mimetype` attributes: files (`ResXFileRef`), images, binary data.
    pub type_name: Option<String>,
    pub mime_type: Option<String>,
    /// Where the node is in the original text (`None`: added since).
    span: Option<Range<usize>>,
    changed: bool,
}

impl Entry {
    /// A plain string resource (the others are listed read-only).
    pub fn is_string(&self) -> bool {
        self.mime_type.is_none() && self.type_name.as_deref().is_none_or(|t| t.trim_start().starts_with("System.String"))
    }

    /// What a non-string resource holds, for display.
    pub fn describe(&self) -> String {
        if let Some(mime) = &self.mime_type {
            let size = self.value.chars().filter(|c| !c.is_whitespace()).count() * 3 / 4;
            return format!("[binary: {mime}, {}]", super::paths::format_size(size as u64));
        }
        let kind = self.type_name.as_deref().unwrap_or("").split(',').next().unwrap_or("").trim();
        if kind.ends_with("ResXFileRef") {
            // "..\Resources\logo.png;System.Drawing.Bitmap, System.Drawing"
            let mut parts = self.value.split(';');
            let file = parts.next().unwrap_or("").trim();
            let of = parts.next().unwrap_or("").split(',').next().unwrap_or("").trim();
            return format!("[file: {file}{}]", if of.is_empty() { String::new() } else { format!(" as {of}") });
        }
        format!("[{kind}] {}", self.value.trim())
    }
}

/// A parsed `.resx` file and its pending edits.
#[derive(Debug, Clone, PartialEq)]
pub struct ResxFile {
    /// The text as read (without the byte order mark).
    text: String,
    pub bom: bool,
    pub newline: &'static str,
    pub entries: Vec<Entry>,
    /// Spans of the nodes removed since.
    removed: Vec<Range<usize>>,
    indent: String,
}

impl ResxFile {
    pub fn parse(text: &str) -> Result<Self, String> {
        let bom = text.starts_with('\u{feff}');
        let text = text.strip_prefix('\u{feff}').unwrap_or(text).to_string();
        let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
        let document = roxmltree::Document::parse(&text).map_err(|e| format!("Invalid .resx file: {e}"))?;
        let root = document.root_element();
        let mut entries = Vec::new();
        for node in root.children().filter(|n| n.is_element() && n.tag_name().name() == "data") {
            let Some(name) = node.attribute("name") else { continue };
            let child_text = |tag: &str| {
                node.children().find(|c| c.is_element() && c.tag_name().name() == tag).map(|c| c.children().filter(|t| t.is_text()).filter_map(|t| t.text()).collect::<String>())
            };
            entries.push(Entry {
                name: name.to_string(),
                value: child_text("value").unwrap_or_default().replace("\r\n", "\n"),
                comment: child_text("comment").map(|c| c.replace("\r\n", "\n")),
                type_name: node.attribute("type").map(str::to_string),
                mime_type: node.attribute("mimetype").map(str::to_string),
                span: Some(node.range()),
                changed: false,
            });
        }
        let indent = entries
            .first()
            .and_then(|e| e.span.clone())
            .map(|span| {
                let line_start = text[..span.start].rfind('\n').map(|i| i + 1).unwrap_or(0);
                text[line_start..span.start].to_string()
            })
            .filter(|i| !i.is_empty() && i.chars().all(|c| c == ' ' || c == '\t'))
            .unwrap_or_else(|| "  ".to_string());
        Ok(Self { text, bom, newline, entries, removed: vec![], indent })
    }

    pub fn read(path: &Path) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&String::from_utf8_lossy(&bytes))
    }

    pub fn get(&self, name: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.name == name)
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.name == name)
    }

    /// Sets the value of a string resource, adding it at the end when it is new.
    pub fn set_value(&mut self, name: &str, value: &str) {
        let value = value.replace("\r\n", "\n");
        match self.get_mut(name) {
            Some(entry) if entry.value != value => {
                entry.value = value;
                entry.changed = true;
            }
            Some(_) => {}
            None => self.entries.push(Entry { name: name.to_string(), value, comment: None, type_name: None, mime_type: None, span: None, changed: true }),
        }
    }

    /// Sets (or, empty, removes) the comment of an existing resource.
    pub fn set_comment(&mut self, name: &str, comment: &str) {
        let comment = (!comment.is_empty()).then(|| comment.replace("\r\n", "\n"));
        if let Some(entry) = self.get_mut(name) {
            if entry.comment != comment {
                entry.comment = comment;
                entry.changed = true;
            }
        }
    }

    pub fn rename(&mut self, from: &str, to: &str) {
        if from == to || self.get(to).is_some() {
            return;
        }
        if let Some(entry) = self.get_mut(from) {
            entry.name = to.to_string();
            entry.changed = true;
        }
    }

    pub fn remove(&mut self, name: &str) {
        if let Some(index) = self.entries.iter().position(|e| e.name == name) {
            if let Some(span) = self.entries.remove(index).span {
                self.removed.push(span);
            }
        }
    }

    /// A copy of a resource under another name (added at the end).
    pub fn duplicate(&mut self, name: &str, copy: &str) {
        if self.get(copy).is_some() {
            return;
        }
        if let Some(entry) = self.get(name).cloned() {
            self.entries.push(Entry { name: copy.to_string(), span: None, changed: true, ..entry });
        }
    }

    pub fn is_modified(&self) -> bool {
        !self.removed.is_empty() || self.entries.iter().any(|e| e.changed || e.span.is_none())
    }

    /// The text with the edits applied: untouched nodes and everything around them are copied
    /// as they were, changed nodes are written again in place, new ones after the last node.
    pub fn serialize(&self) -> String {
        let nl = self.newline;
        // (start, end, replacement), non-overlapping.
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        for span in &self.removed {
            // The node's line goes too: the indentation before it and the line break.
            let mut start = span.start;
            while start > 0 && matches!(self.text.as_bytes()[start - 1], b' ' | b'\t') {
                start -= 1;
            }
            if self.text[..start].ends_with("\r\n") {
                start -= 2;
            } else if self.text[..start].ends_with('\n') {
                start -= 1;
            }
            edits.push((start, span.end, String::new()));
        }
        for entry in self.entries.iter().filter(|e| e.changed) {
            if let Some(span) = &entry.span {
                edits.push((span.start, span.end, self.render(entry)));
            }
        }
        let added: Vec<&Entry> = self.entries.iter().filter(|e| e.span.is_none()).collect();
        if !added.is_empty() {
            let last_end = self.entries.iter().filter_map(|e| e.span.as_ref().map(|s| s.end)).chain(self.removed.iter().map(|s| s.end)).max();
            let mut text = String::new();
            match last_end {
                Some(end) => {
                    for entry in &added {
                        text.push_str(nl);
                        text.push_str(&self.indent);
                        text.push_str(&self.render(entry));
                    }
                    edits.push((end, end, text));
                }
                None => {
                    // No node yet: before `</root>`, on lines of their own.
                    let close = self.text.rfind("</root>").unwrap_or(self.text.len());
                    let line_start = self.text[..close].rfind('\n').map(|i| i + 1).unwrap_or(0);
                    let at = if self.text[line_start..close].trim().is_empty() { line_start } else { close };
                    if at == close && !self.text[..close].ends_with('\n') {
                        text.push_str(nl);
                    }
                    for entry in &added {
                        text.push_str(&self.indent);
                        text.push_str(&self.render(entry));
                        text.push_str(nl);
                    }
                    edits.push((at, at, text));
                }
            }
        }
        edits.sort_by_key(|(start, end, _)| (*start, *end));
        let mut out = String::with_capacity(self.text.len() + 256);
        let mut at = 0;
        for (start, end, replacement) in edits {
            let start = start.max(at);
            out.push_str(&self.text[at..start]);
            out.push_str(&replacement);
            at = end.max(start);
        }
        out.push_str(&self.text[at..]);
        out
    }

    /// The bytes written to disk: the byte order mark if the file had one.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut text = self.serialize();
        if self.bom {
            text.insert(0, '\u{feff}');
        }
        text.into_bytes()
    }

    fn render(&self, entry: &Entry) -> String {
        let (nl, indent) = (self.newline, &self.indent);
        let mut out = format!("<data name=\"{}\"", escape_attribute(&entry.name));
        if let Some(type_name) = &entry.type_name {
            out.push_str(&format!(" type=\"{}\"", escape_attribute(type_name)));
        }
        if let Some(mime) = &entry.mime_type {
            out.push_str(&format!(" mimetype=\"{}\"", escape_attribute(mime)));
        }
        if entry.mime_type.is_none() {
            out.push_str(" xml:space=\"preserve\"");
        }
        out.push('>');
        out.push_str(&format!("{nl}{indent}{indent}<value>{}</value>", escape_text(&entry.value).replace('\n', nl)));
        if let Some(comment) = &entry.comment {
            out.push_str(&format!("{nl}{indent}{indent}<comment>{}</comment>", escape_text(comment).replace('\n', nl)));
        }
        out.push_str(&format!("{nl}{indent}</data>"));
        out
    }

    /// A new, empty file with the same header and schema (a new culture of this one).
    pub fn empty_copy(&self) -> ResxFile {
        let mut copy = self.clone();
        let names: Vec<String> = copy.entries.iter().map(|e| e.name.clone()).collect();
        for name in names {
            copy.remove(&name);
        }
        ResxFile::parse(&copy.serialize()).map(|mut f| {
            f.bom = self.bom;
            f
        })
        .unwrap_or(copy)
    }
}

fn escape_text(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn escape_attribute(text: &str) -> String {
    escape_text(text).replace('"', "&quot;")
}

/// A culture name such as `fr`, `de-DE`, `zh-Hans`, `sr-Latn-RS`.
pub fn is_culture(text: &str) -> bool {
    let mut parts = text.split('-');
    let language = parts.next().unwrap_or("");
    let language_ok = match language.len() {
        2 => language.chars().all(|c| c.is_ascii_alphabetic()),
        // Three letters only in lower case ("fil", "haw"): "Bar" in Foo.Bar.resx is a name.
        3 => language.chars().all(|c| c.is_ascii_lowercase()),
        _ => false,
    };
    language_ok && parts.all(|p| (2..=8).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// `Strings.fr-FR.resx` → ("Strings", Some("fr-FR")); `Strings.resx` → ("Strings", None).
pub fn split_name(path: &Path) -> Option<(String, Option<String>)> {
    let name = path.file_name()?.to_str()?;
    let stem = name.strip_suffix(".resx").or_else(|| name.strip_suffix(".RESX"))?;
    if let Some((base, culture)) = stem.rsplit_once('.') {
        if is_culture(culture) && !base.is_empty() {
            return Some((base.to_string(), Some(culture.to_string())));
        }
    }
    Some((stem.to_string(), None))
}

pub fn is_resx(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("resx"))
}

/// The neutral file and the culture files of a resource set, cultures sorted. The neutral
/// file may not exist (only culture files).
pub fn siblings(path: &Path) -> (PathBuf, Vec<(String, PathBuf)>) {
    let dir = path.parent().unwrap_or(Path::new("."));
    let base = split_name(path).map(|(b, _)| b).unwrap_or_default();
    let neutral = dir.join(format!("{base}.resx"));
    let mut cultures: Vec<(String, PathBuf)> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| is_resx(p))
                .filter_map(|p| match split_name(&p) {
                    Some((b, Some(culture))) if b == base => Some((culture, p)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default();
    cultures.sort_by_key(|(c, _)| c.to_ascii_lowercase());
    (neutral, cultures)
}

/// One file of a set: its culture ("" for the neutral one).
#[derive(Debug, Clone, PartialEq)]
pub struct SetFile {
    pub culture: String,
    pub path: PathBuf,
    pub file: ResxFile,
}

/// A neutral file and its cultures, seen as one table: a row per resource name, a column per
/// file. The neutral file holds the comments.
#[derive(Debug, Clone, PartialEq)]
pub struct ResxSet {
    pub base: String,
    pub dir: PathBuf,
    pub files: Vec<SetFile>,
}

impl ResxSet {
    /// Reads the set of `path`; `text_of` gives the text of files already open in the editor.
    pub fn load(path: &Path, text_of: impl Fn(&Path) -> Option<String>) -> Result<Self, String> {
        let (neutral, cultures) = siblings(path);
        let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
        let read = |p: &Path| match text_of(p) {
            Some(text) => ResxFile::parse(&text).map_err(|e| format!("{}: {e}", p.display())),
            None => ResxFile::read(p),
        };
        let mut files = Vec::new();
        if neutral.is_file() || text_of(&neutral).is_some() {
            files.push(SetFile { culture: String::new(), file: read(&neutral)?, path: neutral });
        }
        for (culture, p) in cultures {
            files.push(SetFile { culture, file: read(&p)?, path: p });
        }
        if files.is_empty() {
            return Err(format!("{} could not be read.", path.display()));
        }
        Ok(Self { base: split_name(path).map(|(b, _)| b).unwrap_or_default(), dir, files })
    }

    pub fn index_of(&self, path: &Path) -> Option<usize> {
        self.files.iter().position(|f| super::paths::same_path(&f.path, path))
    }

    pub fn has_neutral(&self) -> bool {
        self.files.first().is_some_and(|f| f.culture.is_empty())
    }

    /// Every resource name: the neutral file's order, then names only cultures have.
    pub fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for file in &self.files {
            for entry in &file.file.entries {
                if seen.insert(entry.name.clone()) {
                    names.push(entry.name.clone());
                }
            }
        }
        names
    }

    pub fn entry(&self, name: &str, file: usize) -> Option<&Entry> {
        self.files.get(file).and_then(|f| f.file.get(name))
    }

    /// The first file that has the resource (the neutral one for normal resources).
    pub fn first_entry(&self, name: &str) -> Option<&Entry> {
        self.files.iter().find_map(|f| f.file.get(name))
    }

    pub fn comment(&self, name: &str) -> String {
        self.files.first().and_then(|f| f.file.get(name)).and_then(|e| e.comment.clone()).unwrap_or_default()
    }

    /// A non-string resource (file, image, binary): not edited here.
    pub fn is_read_only(&self, name: &str) -> bool {
        self.first_entry(name).is_some_and(|e| !e.is_string())
    }

    /// A translation is missing: the neutral value is not empty but the culture has none.
    pub fn is_missing(&self, name: &str, file: usize) -> bool {
        if file == 0 && self.has_neutral() {
            return false;
        }
        let neutral = self.files.first().filter(|f| f.culture.is_empty()).and_then(|f| f.file.get(name));
        let has_source = neutral.is_some_and(|e| e.is_string() && !e.value.is_empty());
        has_source && self.entry(name, file).is_none_or(|e| e.value.is_empty())
    }

    pub fn missing_count(&self, name: &str) -> usize {
        (1..self.files.len()).filter(|f| self.is_missing(name, *f)).count()
    }

    /// Sets a cell. An emptied culture cell removes the translation (the neutral value
    /// applies again); the neutral file keeps empty values.
    pub fn set_value(&mut self, name: &str, file: usize, value: &str) {
        if self.is_read_only(name) {
            return;
        }
        let neutral = file == 0 && self.has_neutral();
        if let Some(f) = self.files.get_mut(file) {
            if value.is_empty() && !neutral {
                f.file.remove(name);
            } else {
                f.file.set_value(name, value);
            }
        }
    }

    pub fn set_comment(&mut self, name: &str, comment: &str) {
        if let Some(f) = self.files.first_mut() {
            if f.file.get(name).is_none() && !comment.is_empty() {
                f.file.set_value(name, "");
            }
            f.file.set_comment(name, comment);
        }
    }

    /// A new resource (in the neutral file, or the first file of the set).
    pub fn add(&mut self, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("The name is empty.".into());
        }
        if self.names().iter().any(|n| n == name) {
            return Err(format!("'{name}' already exists."));
        }
        if let Some(f) = self.files.first_mut() {
            f.file.set_value(name, "");
        }
        Ok(())
    }

    /// Renames a resource in every file.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<(), String> {
        let to = to.trim();
        if to.is_empty() {
            return Err("The name is empty.".into());
        }
        if from != to && self.names().iter().any(|n| n == to) {
            return Err(format!("'{to}' already exists."));
        }
        for f in &mut self.files {
            f.file.rename(from, to);
        }
        Ok(())
    }

    pub fn remove(&mut self, name: &str) {
        for f in &mut self.files {
            f.file.remove(name);
        }
    }

    /// Copies a resource (every culture) under a free name, `Name_Copy`, `Name_Copy2`…
    pub fn duplicate(&mut self, name: &str) -> String {
        let names = self.names();
        let mut copy = format!("{name}_Copy");
        let mut n = 2;
        while names.contains(&copy) {
            copy = format!("{name}_Copy{n}");
            n += 1;
        }
        for f in &mut self.files {
            f.file.duplicate(name, &copy);
        }
        copy
    }

    /// Adds a culture: a new file with the neutral file's header. Returns its index.
    pub fn add_culture(&mut self, culture: &str) -> Result<usize, String> {
        let culture = culture.trim();
        if !is_culture(culture) {
            return Err(format!("'{culture}' is not a culture name (e.g. fr, de-DE, zh-Hans)."));
        }
        if self.files.iter().any(|f| f.culture.eq_ignore_ascii_case(culture)) {
            return Err(format!("The culture {culture} already exists."));
        }
        let path = self.dir.join(format!("{}.{culture}.resx", self.base));
        let template = self.files.first().map(|f| f.file.empty_copy()).unwrap_or_else(|| ResxFile::parse(EMPTY_RESX).expect("valid template"));
        self.files.push(SetFile { culture: culture.to_string(), path, file: template });
        let neutral = usize::from(self.has_neutral());
        self.files[neutral..].sort_by_key(|f| f.culture.to_ascii_lowercase());
        Ok(self.files.iter().position(|f| f.culture == culture).unwrap_or(0))
    }

    /// The files whose content differs from what is on disk (new ones included).
    pub fn modified(&self) -> Vec<usize> {
        (0..self.files.len()).filter(|i| self.files[*i].file.is_modified() || !self.files[*i].path.exists()).collect()
    }

    /// Rows as tab-separated text: name, a value per file, comment (Excel's quoting).
    pub fn to_tsv(&self, names: &[String]) -> String {
        let mut lines = Vec::new();
        for name in names {
            let mut fields = vec![name.clone()];
            for file in 0..self.files.len() {
                fields.push(self.entry(name, file).map(|e| e.value.clone()).unwrap_or_default());
            }
            fields.push(self.comment(name));
            lines.push(fields.iter().map(|f| tsv_field(f)).collect::<Vec<_>>().join("\t"));
        }
        lines.join("\n")
    }

    /// Pastes tab-separated rows (as `to_tsv` writes them): existing names are updated, new
    /// ones added. Returns the names touched.
    pub fn paste_tsv(&mut self, text: &str) -> Vec<String> {
        let mut touched = Vec::new();
        let columns = self.files.len();
        for row in parse_tsv(text) {
            let Some(name) = row.first().map(|n| n.trim().to_string()).filter(|n| !n.is_empty()) else { continue };
            if self.is_read_only(&name) {
                continue;
            }
            if !self.names().contains(&name) {
                let _ = self.add(&name);
            }
            for (file, value) in row.iter().skip(1).take(columns).enumerate() {
                self.set_value(&name, file, value);
            }
            if let Some(comment) = row.get(columns + 1) {
                self.set_comment(&name, comment);
            }
            touched.push(name);
        }
        touched
    }
}

fn tsv_field(text: &str) -> String {
    if text.contains(['\t', '\n', '"']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_string() }
}

/// Tab-separated rows; quoted fields may hold tabs, line breaks and doubled quotes.
pub fn parse_tsv(text: &str) -> Vec<Vec<String>> {
    let text = text.replace("\r\n", "\n");
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    let mut at_start = true;
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if at_start => {
                quoted = true;
                at_start = false;
            }
            '\t' => {
                row.push(std::mem::take(&mut field));
                at_start = true;
            }
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                at_start = true;
            }
            _ => {
                field.push(c);
                at_start = false;
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// A minimal, valid resource file (used when a set has no neutral file to copy).
pub const EMPTY_RESX: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<root>
  <resheader name="resmimetype">
    <value>text/microsoft-resx</value>
  </resheader>
  <resheader name="version">
    <value>2.0</value>
  </resheader>
  <resheader name="reader">
    <value>System.Resources.ResXResourceReader, System.Windows.Forms, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b77a5c561934e089</value>
  </resheader>
  <resheader name="writer">
    <value>System.Resources.ResXResourceWriter, System.Windows.Forms, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b77a5c561934e089</value>
  </resheader>
</root>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    /// The beginning of a file as Visual Studio writes it (comment block and schema).
    const HEADER: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<root>
  <!--
    Microsoft ResX Schema

    Version 2.0

    The primary goals of this format is to allow a simple XML format
    that is mostly human readable.
    -->
  <xsd:schema id="root" xmlns="" xmlns:xsd="http://www.w3.org/2001/XMLSchema" xmlns:msdata="urn:schemas-microsoft-com:xml-msdata">
    <xsd:import namespace="http://www.w3.org/XML/1998/namespace" />
    <xsd:element name="root" msdata:IsDataSet="true">
      <xsd:complexType>
        <xsd:choice maxOccurs="unbounded">
          <xsd:element name="data">
            <xsd:complexType>
              <xsd:sequence>
                <xsd:element name="value" type="xsd:string" minOccurs="0" msdata:Ordinal="1" />
                <xsd:element name="comment" type="xsd:string" minOccurs="0" msdata:Ordinal="2" />
              </xsd:sequence>
              <xsd:attribute name="name" type="xsd:string" use="required" msdata:Ordinal="1" />
              <xsd:attribute name="type" type="xsd:string" msdata:Ordinal="3" />
              <xsd:attribute name="mimetype" type="xsd:string" msdata:Ordinal="4" />
              <xsd:attribute ref="xml:space" />
            </xsd:complexType>
          </xsd:element>
        </xsd:choice>
      </xsd:complexType>
    </xsd:element>
  </xsd:schema>
  <resheader name="resmimetype">
    <value>text/microsoft-resx</value>
  </resheader>
  <resheader name="version">
    <value>2.0</value>
  </resheader>
"#;

    fn sample() -> String {
        format!(
            "{HEADER}  <data name=\"Greeting\" xml:space=\"preserve\">\n    <value>Hello &amp; welcome</value>\n    <comment>Shown on the home page</comment>\n  </data>\n  <!-- keep this comment -->\n  <data name=\"Farewell\" xml:space=\"preserve\">\n    <value>Bye &lt;3</value>\n  </data>\n  <data name=\"Logo\" type=\"System.Resources.ResXFileRef, System.Windows.Forms\">\n    <value>..\\Resources\\logo.png;System.Drawing.Bitmap, System.Drawing, Version=4.0.0.0</value>\n  </data>\n  <data name=\"Multi\" xml:space=\"preserve\">\n    <value>line one\nline two</value>\n  </data>\n</root>"
        )
    }

    #[test]
    fn parses_values_comments_entities_and_kinds() {
        let file = ResxFile::parse(&sample()).unwrap();
        let names: Vec<&str> = file.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Greeting", "Farewell", "Logo", "Multi"]);
        let greeting = file.get("Greeting").unwrap();
        assert_eq!((greeting.value.as_str(), greeting.comment.as_deref()), ("Hello & welcome", Some("Shown on the home page")));
        assert_eq!(file.get("Farewell").unwrap().value, "Bye <3");
        assert_eq!(file.get("Multi").unwrap().value, "line one\nline two");
        let logo = file.get("Logo").unwrap();
        assert!(!logo.is_string());
        assert_eq!(logo.describe(), "[file: ..\\Resources\\logo.png as System.Drawing.Bitmap]");
        assert!(!file.is_modified());
        // Nothing changed: the very same text.
        assert_eq!(file.serialize(), sample());
    }

    #[test]
    fn edits_touch_only_the_changed_nodes() {
        let mut file = ResxFile::parse(&sample()).unwrap();
        file.set_value("Farewell", "See you & soon");
        let out = file.serialize();
        assert!(out.starts_with(HEADER), "header and schema untouched");
        assert!(out.contains("<value>Hello &amp; welcome</value>"));
        assert!(out.contains("<!-- keep this comment -->"));
        assert!(out.contains("  <data name=\"Farewell\" xml:space=\"preserve\">\n    <value>See you &amp; soon</value>\n  </data>\n  <data name=\"Logo\""));
        assert_eq!(ResxFile::parse(&out).unwrap().get("Farewell").unwrap().value, "See you & soon");

        // Removed: its line disappears; added: after the last node, in order.
        let mut file = ResxFile::parse(&out).unwrap();
        file.remove("Greeting");
        file.set_value("New.Key", "a \"quoted\" <b>");
        file.set_comment("New.Key", "note");
        let out = file.serialize();
        assert!(!out.contains("Greeting"));
        assert!(out.contains("</xsd:schema>"));
        assert!(out.ends_with("line two</value>\n  </data>\n  <data name=\"New.Key\" xml:space=\"preserve\">\n    <value>a \"quoted\" &lt;b&gt;</value>\n    <comment>note</comment>\n  </data>\n</root>"), "{out}");
        let again = ResxFile::parse(&out).unwrap();
        assert_eq!(again.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["Farewell", "Logo", "Multi", "New.Key"]);
        assert_eq!(again.get("New.Key").unwrap().value, "a \"quoted\" <b>");
    }

    #[test]
    fn crlf_and_bom_are_kept() {
        let text = format!("\u{feff}{}", sample().replace('\n', "\r\n"));
        let mut file = ResxFile::parse(&text).unwrap();
        assert!(file.bom);
        assert_eq!(file.newline, "\r\n");
        assert_eq!(file.get("Multi").unwrap().value, "line one\nline two", "line breaks of values are normalized");
        assert_eq!(String::from_utf8(file.to_bytes()).unwrap(), text, "untouched round trip");
        file.set_value("Multi", "a\nb");
        file.set_value("Added", "x");
        let bytes = String::from_utf8(file.to_bytes()).unwrap();
        assert!(bytes.starts_with('\u{feff}'));
        assert!(!bytes.replace("\r\n", "").contains('\n'), "every line break is CRLF");
        assert!(bytes.contains("<value>a\r\nb</value>"));
        assert_eq!(ResxFile::parse(&bytes).unwrap().get("Added").unwrap().value, "x");
    }

    #[test]
    fn empty_file_gets_nodes_before_root_end() {
        let mut file = ResxFile::parse(EMPTY_RESX).unwrap();
        file.set_value("First", "1");
        let out = file.serialize();
        assert!(out.ends_with("  </resheader>\n  <data name=\"First\" xml:space=\"preserve\">\n    <value>1</value>\n  </data>\n</root>\n"), "{out}");
        // A culture file copies the header, not the data.
        let neutral = ResxFile::parse(&sample()).unwrap();
        let copy = neutral.empty_copy();
        assert!(copy.entries.is_empty());
        assert!(copy.serialize().contains("<xsd:schema") && !copy.serialize().contains("<data name"));
    }

    #[test]
    fn culture_names_and_siblings() {
        assert!(is_culture("fr") && is_culture("de-DE") && is_culture("zh-Hans") && is_culture("sr-Latn-RS") && is_culture("fil"));
        assert!(!is_culture("Designer") && !is_culture("Bar") && !is_culture("f") && !is_culture("fr-"));
        assert_eq!(split_name(Path::new("/x/Strings.de-DE.resx")), Some(("Strings".into(), Some("de-DE".into()))));
        assert_eq!(split_name(Path::new("/x/Form1.resx")), Some(("Form1".into(), None)));
        assert_eq!(split_name(Path::new("/x/App.Strings.resx")), Some(("App.Strings".into(), None)));

        let dir = TempDir::new();
        let neutral = dir.file("Res/Strings.resx", &sample());
        dir.file("Res/Strings.fr.resx", &format!("{HEADER}  <data name=\"Greeting\" xml:space=\"preserve\">\n    <value>Bonjour</value>\n  </data>\n  <data name=\"OnlyFr\" xml:space=\"preserve\">\n    <value>x</value>\n  </data>\n</root>"));
        dir.file("Res/Strings.de-DE.resx", EMPTY_RESX);
        dir.file("Res/Other.fr.resx", EMPTY_RESX);
        let (found, cultures) = siblings(&dir.0.join("Res/Strings.fr.resx"));
        assert_eq!(found, neutral);
        assert_eq!(cultures.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>(), ["de-DE", "fr"]);

        let set = ResxSet::load(&neutral, |_| None).unwrap();
        assert_eq!(set.files.iter().map(|f| f.culture.as_str()).collect::<Vec<_>>(), ["", "de-DE", "fr"]);
        assert_eq!(set.names(), ["Greeting", "Farewell", "Logo", "Multi", "OnlyFr"]);
        assert!(set.is_missing("Greeting", 1) && !set.is_missing("Greeting", 2));
        assert!(!set.is_missing("Logo", 1), "non-string resources are not translated");
        assert_eq!(set.missing_count("Farewell"), 2);
    }

    #[test]
    fn set_operations_apply_to_every_culture() {
        let dir = TempDir::new();
        let neutral = dir.file("Strings.resx", &sample());
        dir.file("Strings.fr.resx", &format!("{HEADER}  <data name=\"Greeting\" xml:space=\"preserve\">\n    <value>Bonjour</value>\n  </data>\n</root>"));
        let mut set = ResxSet::load(&neutral, |_| None).unwrap();

        set.rename("Greeting", "Hello").unwrap();
        assert!(set.rename("Hello", "Farewell").is_err());
        assert_eq!(set.entry("Hello", 1).unwrap().value, "Bonjour");
        let copy = set.duplicate("Hello");
        assert_eq!(copy, "Hello_Copy");
        assert_eq!(set.entry("Hello_Copy", 1).unwrap().value, "Bonjour");
        set.set_value("Farewell", 1, "Au revoir");
        set.set_value("Hello", 1, "");
        assert!(set.entry("Hello", 1).is_none(), "an emptied translation is removed");
        set.set_value("Logo", 0, "changed");
        assert_eq!(set.entry("Logo", 0).unwrap().value.split(';').next(), Some("..\\Resources\\logo.png"), "read-only");
        set.remove("Multi");
        assert!(set.add("Multi").is_ok());
        assert!(set.add("Multi").is_err());
        set.set_comment("Multi", "again");
        assert_eq!(set.modified(), [0, 1]);

        let index = set.add_culture("de").unwrap();
        assert_eq!(set.files[index].culture, "de");
        assert_eq!(set.files.iter().map(|f| f.culture.as_str()).collect::<Vec<_>>(), ["", "de", "fr"]);
        assert!(set.add_culture("xx-").is_err());

        // Tab-separated copy and paste, with quoting.
        set.set_value("Hello_Copy", 0, "two\nlines\t\"q\"");
        let tsv = set.to_tsv(&["Hello_Copy".to_string()]);
        assert_eq!(parse_tsv(&tsv), [vec!["Hello_Copy".to_string(), "two\nlines\t\"q\"".into(), String::new(), "Bonjour".into(), "Shown on the home page".into()]]);
        let touched = set.paste_tsv("Pasted\tP0\tP-de\tP-fr\tnote\nHello\tH0");
        assert_eq!(touched, ["Pasted", "Hello"]);
        assert_eq!(set.entry("Pasted", 2).unwrap().value, "P-fr");
        assert_eq!(set.comment("Pasted"), "note");
        assert_eq!(set.entry("Hello", 0).unwrap().value, "H0");
    }
}
