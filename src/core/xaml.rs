//! XAML (WPF, WinUI, .NET MAUI, Avalonia): markup extensions coloured inside attribute values
//! (`{Binding Path=Name, Mode=TwoWay}`, `{StaticResource Key}`, `{x:Static …}`), the element
//! tree with `x:Name` / `x:Key` for the Structure view, the code-behind file, and what an
//! attribute under the caret refers to in it (`x:Class`, event handlers).

use super::syntax::{Symbol, SymbolKind, Token};
use std::ops::Range;
use std::path::{Path, PathBuf};

pub fn is_xaml(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xaml") || e.eq_ignore_ascii_case("axaml"))
}

/// `MainPage.xaml` ↔ `MainPage.xaml.cs`: the other file, when it exists.
pub fn counterpart(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let other = if lower.ends_with(".xaml") || lower.ends_with(".axaml") {
        path.with_file_name(format!("{name}.cs"))
    } else if lower.ends_with(".xaml.cs") || lower.ends_with(".axaml.cs") {
        path.with_file_name(&name[..name.len() - 3])
    } else {
        return None;
    };
    other.is_file().then_some(other)
}

/// The colours of the markup extensions in an attribute value (`text` is the value without
/// its quotes, `offset` where it starts in the document).
pub fn extension_tokens(text: &str, offset: usize) -> Vec<(Range<usize>, Token)> {
    let mut out = Vec::new();
    let trimmed = text.trim_start();
    if !trimmed.starts_with('{') || trimmed.starts_with("{}") {
        return out;
    }
    let bytes = text.as_bytes();
    let mut i = text.len() - trimmed.len();
    // After `{` comes the extension's name; then `Name=value` pairs or positional values.
    let mut expect_name = false;
    while i < bytes.len() {
        let c = bytes[i];
        match c {
            b'{' => {
                out.push((offset + i..offset + i + 1, Token::Punctuation));
                expect_name = true;
                i += 1;
            }
            b'}' | b',' | b'=' => {
                out.push((offset + i..offset + i + 1, Token::Punctuation));
                i += 1;
            }
            b'\'' => {
                let end = text[i + 1..].find('\'').map(|e| i + 1 + e + 1).unwrap_or(bytes.len());
                out.push((offset + i..offset + end, Token::String));
                i = end;
            }
            c if c.is_ascii_whitespace() => i += 1,
            _ => {
                let mut end = i;
                while end < bytes.len() && !matches!(bytes[end], b'{' | b'}' | b',' | b'=' | b'\'') && !bytes[end].is_ascii_whitespace() {
                    end += 1;
                }
                let next = text[end..].trim_start().chars().next();
                let token = if expect_name {
                    expect_name = false;
                    Token::Type
                } else if next == Some('=') {
                    Token::Property
                } else {
                    Token::Variable
                };
                out.push((offset + i..offset + end.max(i + 1), token));
                i = end.max(i + 1);
            }
        }
    }
    out
}

/// A XAML document (by its namespaces: WPF/WinUI, .NET MAUI, Avalonia), told from other XML.
pub fn looks_like_xaml(head: &str) -> bool {
    head.contains("schemas.microsoft.com/winfx/2006/xaml") || head.contains("schemas.microsoft.com/dotnet/2021/maui") || head.contains("github.com/avaloniaui")
}

/// The XML colours of a XAML document with its markup extensions coloured: every attribute
/// value (a String span) starting with `{` is split into the extension's parts.
pub fn overlay(spans: Vec<(Range<usize>, Token)>, text_of: impl Fn(Range<usize>) -> String) -> Vec<(Range<usize>, Token)> {
    let mut out = Vec::with_capacity(spans.len());
    for (range, token) in spans {
        if token != Token::String || range.len() < 3 {
            out.push((range, token));
            continue;
        }
        let text = text_of(range.clone());
        let quoted = text.starts_with(['"', '\'']) && text.ends_with(['"', '\'']) && text.len() >= 2;
        let inner = if quoted { &text[1..text.len() - 1] } else { &text[..] };
        // GUIDs ({FAE04EC0-…}) are not markup extensions.
        let first = inner.trim_start().trim_start_matches('{').split([' ', '}', ',']).next().unwrap_or("");
        let guid = !first.is_empty() && first.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        if !inner.trim_start().starts_with('{') || guid {
            out.push((range, token));
            continue;
        }
        let start = range.start + usize::from(quoted);
        if quoted {
            out.push((range.start..range.start + 1, Token::String));
        }
        out.extend(extension_tokens(inner, start));
        if quoted {
            out.push((range.end - 1..range.end, Token::String));
        }
    }
    out
}

/// Elements of a XAML document, nested: (tag, x:Name or Name, x:Key, byte offset of the tag
/// name, depth).
fn elements(text: &str) -> Vec<(String, Option<String>, Option<String>, usize, usize)> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if text[i..].starts_with("<!--") {
            i = text[i..].find("-->").map(|e| i + e + 3).unwrap_or(bytes.len());
            continue;
        }
        if text[i..].starts_with("<?") || text[i..].starts_with("<!") {
            i = text[i..].find('>').map(|e| i + e + 1).unwrap_or(bytes.len());
            continue;
        }
        if bytes.get(i + 1) == Some(&b'/') {
            depth = depth.saturating_sub(1);
            i = text[i..].find('>').map(|e| i + e + 1).unwrap_or(bytes.len());
            continue;
        }
        let name_start = i + 1;
        let mut name_end = name_start;
        while name_end < bytes.len() && !bytes[name_end].is_ascii_whitespace() && !matches!(bytes[name_end], b'>' | b'/') {
            name_end += 1;
        }
        // The end of the start tag (quotes respected).
        let mut end = name_end;
        let mut quote = None;
        while end < bytes.len() {
            match (bytes[end], quote) {
                (b'"' | b'\'', None) => quote = Some(bytes[end]),
                (q, Some(open)) if q == open => quote = None,
                (b'>', None) => break,
                _ => {}
            }
            end += 1;
        }
        let tag = &text[name_start..name_end];
        let attributes = &text[name_end..end.min(bytes.len())];
        let attribute = |name: &str| -> Option<String> {
            let mut search = 0;
            while let Some(found) = attributes[search..].find(name) {
                let at = search + found;
                let before_ok = at == 0 || attributes.as_bytes()[at - 1].is_ascii_whitespace();
                let rest = attributes[at + name.len()..].trim_start();
                if before_ok && rest.starts_with('=') {
                    let value = rest[1..].trim_start();
                    let q = value.chars().next()?;
                    return value[1..].find(q).map(|e| value[1..1 + e].to_string());
                }
                search = at + name.len();
            }
            None
        };
        let self_closing = end > 0 && bytes.get(end - 1) == Some(&b'/');
        // Property elements (<Grid.RowDefinitions>) are structure, not controls.
        out.push((tag.to_string(), attribute("x:Name").or_else(|| attribute("Name")), attribute("x:Key"), name_start, depth));
        if !self_closing {
            depth += 1;
        }
        i = end + 1;
    }
    out
}

/// The Structure view of a XAML document: the element tree, named elements and resources by
/// their name.
pub fn symbols(text: &str) -> Vec<Symbol> {
    let position = |at: usize| {
        let before = &text[..at.min(text.len())];
        (before.matches('\n').count() + 1, at - before.rfind('\n').map(|i| i + 1).unwrap_or(0) + 1)
    };
    elements(text)
        .into_iter()
        .filter(|(tag, _, _, _, _)| !tag.contains('.') || tag.ends_with(".Resources"))
        .map(|(tag, name, key, at, depth)| {
            let (line, column) = position(at);
            let short = tag.rsplit(':').next().unwrap_or(&tag).to_string();
            let (label, kind) = match (name, key) {
                (Some(name), _) => (format!("{name} : {short}"), SymbolKind::Field),
                (None, Some(key)) => (format!("{key} : {short}"), SymbolKind::Constant),
                (None, None) => (short, if depth == 0 { SymbolKind::Class } else { SymbolKind::Module }),
            };
            Symbol { name: label, kind, container: String::new(), line, column, depth }
        })
        .collect()
}

/// What the attribute at a byte offset refers to in the code-behind.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// `x:Class="App.MainPage"`: the class.
    Class(String),
    /// `Click="OnSave"`: a method of the code-behind.
    Handler(String),
}

/// The attribute (name, value) whose value contains `at`.
fn attribute_at(text: &str, at: usize) -> Option<(String, String)> {
    let at = at.min(text.len());
    let before = &text[..at];
    let tag_start = before.rfind('<')?;
    if before[tag_start..].contains('>') {
        return None;
    }
    // The opening quote of the value under the caret.
    let mut quote_at = None;
    let mut open: Option<u8> = None;
    for (i, b) in text.as_bytes()[tag_start..at].iter().enumerate() {
        match (b, open) {
            (b'"' | b'\'', None) => {
                open = Some(*b);
                quote_at = Some(tag_start + i);
            }
            (q, Some(o)) if *q == o => open = None,
            _ => {}
        }
    }
    let quote = quote_at.filter(|_| open.is_some())?;
    let q = text.as_bytes()[quote] as char;
    let value_end = text[quote + 1..].find(q).map(|e| quote + 1 + e)?;
    let value = text[quote + 1..value_end].to_string();
    let name_part = text[tag_start..quote].trim_end().strip_suffix('=')?.trim_end();
    let name = name_part.rsplit(|c: char| c.is_whitespace()).next()?.to_string();
    Some((name, value))
}

pub fn target_at(text: &str, at: usize) -> Option<Target> {
    let (name, value) = attribute_at(text, at)?;
    let value = value.trim();
    if name == "x:Class" {
        return Some(Target::Class(value.to_string()));
    }
    // A plain identifier in an attribute that is not a known property: an event handler.
    let identifier = !value.is_empty() && value.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && value.chars().all(|c| c.is_alphanumeric() || c == '_');
    let not_property = !name.contains(':') && !name.contains('.') && !matches!(name.as_str(), "Name" | "Text" | "Title" | "Content" | "Header" | "Style" | "Source" | "Margin" | "Padding" | "Width" | "Height" | "Background" | "Foreground" | "Orientation" | "HorizontalAlignment" | "VerticalAlignment" | "FontSize" | "FontFamily" | "Visibility" | "Placeholder" | "Color" | "TextColor");
    (identifier && not_property).then(|| Target::Handler(value.to_string()))
}

/// Where a member is declared in C# source: (1-based line, 0-based column, length).
pub fn find_member(source: &str, name: &str) -> Option<(usize, usize, usize)> {
    for (index, line) in source.lines().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        let mut search = 0;
        while let Some(found) = code[search..].find(name) {
            let at = search + found;
            let before = code[..at].chars().next_back();
            let after = code[at + name.len()..].trim_start().chars().next();
            let boundary = before.is_none_or(|c| !c.is_alphanumeric() && c != '_') && code[at + name.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_');
            let declaration = code[..at].split_whitespace().last().is_some_and(|w| matches!(w, "void" | "Task" | "class" | "async" | "partial") || w.ends_with('>') || w.chars().next().is_some_and(|c| c.is_uppercase()));
            if boundary && declaration && matches!(after, Some('(') | Some('{') | Some(':') | None | Some('<')) {
                return Some((index + 1, at, name.len()));
            }
            search = at + name.len();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::tests::TempDir;

    const PAGE: &str = r#"<ContentPage xmlns="http://schemas.microsoft.com/dotnet/2021/maui"
             xmlns:x="http://schemas.microsoft.com/winfx/2009/xaml"
             x:Class="Shop.MainPage">
    <ContentPage.Resources>
        <Color x:Key="Accent">#512BD4</Color>
    </ContentPage.Resources>
    <!-- the layout -->
    <VerticalStackLayout Padding="30">
        <Label x:Name="TitleLabel" Text="{Binding Title, Mode=OneWay}" TextColor="{StaticResource Accent}" />
        <Button Text="Save" Clicked="OnSaveClicked" Command="{Binding SaveCommand}" />
        <Entry Text="{Binding Path=Name, Converter={StaticResource Upper}}" />
    </VerticalStackLayout>
</ContentPage>
"#;

    #[test]
    fn markup_extensions_are_coloured() {
        let value = "{Binding Path=Name, Converter={StaticResource Upper}}";
        let tokens = extension_tokens(value, 100);
        let of = |needle: &str| tokens.iter().find(|(r, _)| r.start == 100 + value.find(needle).unwrap()).map(|(_, t)| *t);
        assert_eq!(of("Binding"), Some(Token::Type));
        assert_eq!(of("Path"), Some(Token::Property));
        assert_eq!(of("Name,"), Some(Token::Variable));
        assert_eq!(of("StaticResource"), Some(Token::Type));
        assert_eq!(of("Upper"), Some(Token::Variable));
        assert_eq!(extension_tokens("{x:Static local:Constants.Title}", 0)[1], (1..9, Token::Type));
        assert!(extension_tokens("Hello", 0).is_empty() && extension_tokens("{}literal", 0).is_empty());

        // Over the XML colours of a document.
        assert!(looks_like_xaml(PAGE) && !looks_like_xaml("<Project Sdk=\"Microsoft.NET.Sdk\" />"));
        let text = "<Label Text=\"{Binding Title}\" Id=\"{FAE04EC0-301F}\" />";
        let at = |needle: &str| text.find(needle).unwrap();
        let spans = vec![(at("\"{Binding")..at(" Id"), Token::String), (at("\"{FAE")..at(" />"), Token::String)];
        let out = overlay(spans, |r| text[r].to_string());
        assert!(out.contains(&(at("Binding")..at("Binding") + 7, Token::Type)));
        assert!(out.contains(&(at("Title")..at("Title") + 5, Token::Variable)));
        assert!(out.contains(&(at("\"{FAE")..at(" />"), Token::String)), "a GUID stays a string");
    }

    #[test]
    fn structure_and_targets() {
        let symbols = symbols(PAGE);
        let names: Vec<(&str, usize)> = symbols.iter().map(|s| (s.name.as_str(), s.depth)).collect();
        assert_eq!(names, [("ContentPage", 0), ("ContentPage.Resources", 1), ("Accent : Color", 2), ("VerticalStackLayout", 1), ("TitleLabel : Label", 2), ("Button", 2), ("Entry", 2)]);
        assert_eq!(symbols[4].line, 9);
        let at = |needle: &str| PAGE.find(needle).unwrap() + 2;
        assert_eq!(target_at(PAGE, at("Shop.MainPage")), Some(Target::Class("Shop.MainPage".into())));
        assert_eq!(target_at(PAGE, at("OnSaveClicked")), Some(Target::Handler("OnSaveClicked".into())));
        assert_eq!(target_at(PAGE, at("Save\"")), None, "Text is a property");
        assert_eq!(target_at(PAGE, at("{Binding SaveCommand")), None);
        let code = "namespace Shop;\n\npublic partial class MainPage : ContentPage\n{\n    // OnSaveClicked is wired in XAML\n    private async void OnSaveClicked(object sender, EventArgs e) { }\n}\n";
        assert_eq!(find_member(code, "OnSaveClicked"), Some((6, 23, 13)));
        assert_eq!(find_member(code, "MainPage"), Some((3, 21, 8)));
    }

    #[test]
    fn code_behind_pairs() {
        let dir = TempDir::new();
        let xaml = dir.file("Views/MainPage.xaml", PAGE);
        let cs = dir.file("Views/MainPage.xaml.cs", "");
        dir.file("App.axaml", "<Application/>");
        assert_eq!(counterpart(&xaml), Some(cs.clone()));
        assert_eq!(counterpart(&cs), Some(xaml));
        assert_eq!(counterpart(&dir.0.join("App.axaml")), None);
        assert!(is_xaml(Path::new("App.axaml")) && !is_xaml(Path::new("App.xml")));
    }
}
