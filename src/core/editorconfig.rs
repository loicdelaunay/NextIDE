//! `.editorconfig` (https://editorconfig.org): the files from the folder of a file up to the
//! one marked `root = true` (or the top of the disk), the sections whose glob matches the
//! file, the nearest file and the last section winning. Read on open; the editor follows the
//! indentation, line endings, final newline, trailing whitespace and charset it gives.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndentStyle {
    Space,
    Tab,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditorConfig {
    pub indent_style: Option<IndentStyle>,
    /// Columns per indentation level (`indent_size = tab` takes `tab_width`).
    pub indent_size: Option<usize>,
    pub tab_width: Option<usize>,
    /// "\n", "\r\n" or "\r".
    pub end_of_line: Option<&'static str>,
    pub insert_final_newline: Option<bool>,
    pub trim_trailing_whitespace: Option<bool>,
    /// "utf-8", "utf-8-bom", "latin1"…
    pub charset: Option<String>,
    pub max_line_length: Option<usize>,
    /// The `.editorconfig` files that apply, nearest last.
    pub files: Vec<PathBuf>,
}

impl EditorConfig {
    /// What one indentation level inserts.
    pub fn indent_unit(&self) -> String {
        match self.indent_style {
            Some(IndentStyle::Tab) => "\t".to_string(),
            _ => " ".repeat(self.indent_size.or(self.tab_width).unwrap_or(4).clamp(1, 16)),
        }
    }

    /// Width of a tab character, in columns.
    pub fn tab_width(&self) -> usize {
        self.tab_width.or(self.indent_size).unwrap_or(4).clamp(1, 16)
    }

    pub fn uses_tabs(&self) -> bool {
        self.indent_style == Some(IndentStyle::Tab)
    }

    fn set(&mut self, key: &str, value: &str) {
        let value = value.trim().to_ascii_lowercase();
        let number = || value.parse::<usize>().ok();
        let flag = || match value.as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        // "unset" removes a value set by a less specific section.
        let unset = value == "unset";
        match key.trim().to_ascii_lowercase().as_str() {
            "indent_style" => {
                self.indent_style = match value.as_str() {
                    "tab" => Some(IndentStyle::Tab),
                    "space" => Some(IndentStyle::Space),
                    _ => None,
                }
            }
            "indent_size" if value == "tab" => self.indent_size = None,
            "indent_size" => self.indent_size = if unset { None } else { number() },
            "tab_width" => self.tab_width = if unset { None } else { number() },
            "end_of_line" => {
                self.end_of_line = match value.as_str() {
                    "lf" => Some("\n"),
                    "crlf" => Some("\r\n"),
                    "cr" => Some("\r"),
                    _ => None,
                }
            }
            "insert_final_newline" => self.insert_final_newline = flag(),
            "trim_trailing_whitespace" => self.trim_trailing_whitespace = flag(),
            "charset" => self.charset = (!unset).then_some(value),
            "max_line_length" => self.max_line_length = number(),
            _ => {}
        }
    }
}

/// One parsed `.editorconfig`: `root = true`, and its sections (glob, properties).
pub struct ConfigFile {
    pub root: bool,
    pub sections: Vec<(String, Vec<(String, String)>)>,
}

pub fn parse(text: &str) -> ConfigFile {
    let mut file = ConfigFile { root: false, sections: Vec::new() };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            file.sections.push((line[1..line.len() - 1].to_string(), Vec::new()));
            continue;
        }
        let Some((key, value)) = line.split_once('=').or_else(|| line.split_once(':')) else { continue };
        // Comments after a value (`indent_size = 4 # four`) are not part of it.
        let value = value.split(" #").next().unwrap_or(value).split(" ;").next().unwrap_or(value).trim();
        match file.sections.last_mut() {
            Some((_, properties)) => properties.push((key.trim().to_ascii_lowercase(), value.to_string())),
            None if key.trim().eq_ignore_ascii_case("root") => file.root = value.eq_ignore_ascii_case("true"),
            None => {}
        }
    }
    file
}

/// An EditorConfig glob as a regex over the path relative to the config's folder ('/'):
/// `*` (within a folder), `**` (across folders), `?`, `[abc]`, `[!abc]`, `{a,b}`, `{1..9}`.
/// A glob without '/' matches the file name in any folder.
fn glob_regex(glob: &str) -> Option<regex::Regex> {
    let mut out = String::from("^");
    let chars: Vec<char> = glob.chars().collect();
    let anywhere = !glob.contains('/');
    if anywhere {
        out.push_str("(?:.*/)?");
    } else if glob.starts_with('/') {
        // Anchored to the config's folder: nothing to add.
    }
    let mut i = if glob.starts_with('/') { 1 } else { 0 };
    let mut braces = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '*' if chars.get(i + 1) == Some(&'*') => {
                out.push_str(".*");
                i += 1;
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => {
                let close = chars[i + 1..].iter().position(|c| *c == ']').map(|p| p + i + 1);
                match close {
                    Some(end) => {
                        let inner: String = chars[i + 1..end].iter().collect();
                        let inner = inner.strip_prefix('!').map(|r| format!("^{}", regex::escape(r).replace("\\-", "-"))).unwrap_or_else(|| regex::escape(&inner).replace("\\-", "-"));
                        out.push('[');
                        out.push_str(&inner);
                        out.push(']');
                        i = end;
                    }
                    None => out.push_str("\\["),
                }
            }
            '{' => {
                // {1..10}: a number range.
                let close = chars[i + 1..].iter().position(|c| *c == '}').map(|p| p + i + 1);
                let inner: String = close.map(|end| chars[i + 1..end].iter().collect()).unwrap_or_default();
                if let Some((a, b)) = inner.split_once("..").and_then(|(a, b)| Some((a.parse::<i64>().ok()?, b.parse::<i64>().ok()?))) {
                    let (low, high) = (a.min(b), a.max(b));
                    let alternatives: Vec<String> = (low..=high.min(low + 1000)).map(|n| n.to_string()).collect();
                    out.push_str(&format!("(?:{})", alternatives.join("|")));
                    i = close.unwrap_or(i);
                } else if close.is_some() && inner.contains(',') {
                    out.push_str("(?:");
                    braces += 1;
                } else {
                    // A lone {word} is literal.
                    out.push_str("\\{");
                }
            }
            ',' if braces > 0 => out.push('|'),
            '}' if braces > 0 => {
                out.push(')');
                braces -= 1;
            }
            '\\' if i + 1 < chars.len() => {
                out.push_str(&regex::escape(&chars[i + 1].to_string()));
                i += 1;
            }
            other => out.push_str(&regex::escape(&other.to_string())),
        }
        i += 1;
    }
    out.push('$');
    regex::Regex::new(&out).ok()
}

pub fn glob_matches(glob: &str, relative: &str) -> bool {
    glob_regex(glob).is_some_and(|r| r.is_match(relative))
}

/// The settings for `path`, from the `.editorconfig` files above it.
pub fn for_file(path: &Path) -> EditorConfig {
    let mut configs: Vec<(PathBuf, ConfigFile)> = Vec::new();
    for dir in path.ancestors().skip(1) {
        let candidate = dir.join(".editorconfig");
        if let Ok(text) = std::fs::read_to_string(&candidate) {
            let file = parse(&text);
            let root = file.root;
            configs.push((candidate, file));
            if root {
                break;
            }
        }
    }
    let mut result = EditorConfig::default();
    // The farthest first: nearer files override it.
    for (config, file) in configs.iter().rev() {
        let Some(dir) = config.parent() else { continue };
        let relative = path.strip_prefix(dir).unwrap_or(path).to_string_lossy().replace('\\', "/");
        let mut used = false;
        for (glob, properties) in &file.sections {
            if glob_matches(glob, &relative) {
                used = true;
                for (key, value) in properties {
                    result.set(key, value);
                }
            }
        }
        if used {
            result.files.push(config.clone());
        }
    }
    result
}

/// Trailing blanks removed from every line (for `trim_trailing_whitespace`): the ranges, in
/// chars, from the last line up.
pub fn trailing_whitespace(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches(['\n', '\r']);
        let kept = content.trim_end_matches([' ', '\t']);
        let (kept_chars, content_chars) = (kept.chars().count(), content.chars().count());
        if content_chars > kept_chars {
            ranges.push(offset + kept_chars..offset + content_chars);
        }
        offset += line.chars().count();
    }
    ranges.reverse();
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    #[test]
    fn globs() {
        assert!(glob_matches("*", "src/app/Main.cs"));
        assert!(glob_matches("*.cs", "src/app/Main.cs"));
        assert!(!glob_matches("*.cs", "src/app/Main.csproj"));
        assert!(glob_matches("*.{cs,vb}", "Main.vb"));
        assert!(glob_matches("{package.json,.travis.yml}", "web/package.json"));
        assert!(glob_matches("src/**/*.ts", "src/a/b/c.ts"));
        assert!(!glob_matches("src/*.ts", "src/a/c.ts"));
        assert!(glob_matches("/root.txt", "root.txt") && !glob_matches("/root.txt", "sub/root.txt"));
        assert!(glob_matches("file[0-9].txt", "file5.txt") && !glob_matches("file[!0-9].txt", "file5.txt"));
        assert!(glob_matches("v{1..3}.md", "v2.md") && !glob_matches("v{1..3}.md", "v4.md"));
        assert!(glob_matches("Makefile", "build/Makefile"));
    }

    #[test]
    fn nearest_file_and_last_section_win_up_to_root() {
        let dir = TempDir::new();
        let top = dir.0.join("top");
        let project = top.join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        // Above the root: ignored.
        std::fs::write(dir.0.join(".editorconfig"), "[*]\nindent_size = 8\ncharset = latin1\n").unwrap();
        std::fs::write(top.join(".editorconfig"), "root = true\n\n[*]\nindent_style = space\nindent_size = 4\nend_of_line = lf\ninsert_final_newline = true\n\n[*.cs]\nindent_size = 2 # two\ntrim_trailing_whitespace = true\n\n[Makefile]\nindent_style = tab\n").unwrap();
        std::fs::write(project.join(".editorconfig"), "[*.{cs,csx}]\nend_of_line = crlf\n[src/**.cs]\nindent_style = tab\ntab_width = 3\n").unwrap();

        let cs = for_file(&project.join("src").join("Main.cs"));
        assert_eq!(cs.indent_style, Some(IndentStyle::Tab));
        assert_eq!((cs.indent_size, cs.tab_width()), (Some(2), 3));
        assert_eq!(cs.end_of_line, Some("\r\n"));
        assert_eq!((cs.insert_final_newline, cs.trim_trailing_whitespace), (Some(true), Some(true)));
        assert_eq!(cs.charset, None, "the file above the root does not apply");
        assert_eq!(cs.indent_unit(), "\t");
        assert_eq!(cs.files.len(), 2);

        let json = for_file(&project.join("app.json"));
        assert_eq!((json.indent_unit(), json.end_of_line), ("    ".to_string(), Some("\n")));
        assert_eq!(for_file(&top.join("Makefile")).indent_unit(), "\t");
        let nothing = for_file(&dir.0.join("loose.txt"));
        assert_eq!(nothing.indent_size, Some(8));

        assert_eq!(trailing_whitespace("a  \nb\t\nc\n  \n"), vec![9..11, 5..6, 1..3]);
    }
}
