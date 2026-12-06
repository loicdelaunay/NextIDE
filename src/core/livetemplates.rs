//! Live templates (code snippets), as in Rider: an abbreviation expanded with Tab (or from
//! the completion list) into code with placeholders to fill one after the other.
//!
//! A template body is text where `$name$` is a placeholder whose default text is its name,
//! `$name=default$` one with another default (empty allowed), the same name twice is one
//! placeholder edited in both places, `$END$` is where the caret ends, `$CLASS$` the name of
//! the enclosing type, `$TEST$` the test attribute of the project's framework, and `$$` a
//! dollar. A tab is one indentation step of the file; each new line keeps the indentation of
//! the line the template is expanded on.

use super::buffer::{Buffer, Selection};
use super::syntax::Language;
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub abbreviation: String,
    pub description: String,
    pub body: String,
    /// The languages it is offered in (`language_key`).
    pub language: String,
    /// Written by the user (editable), not built in.
    #[serde(default)]
    pub user: bool,
}

/// The group of languages a template is written for.
pub fn language_key(language: Language) -> Option<&'static str> {
    Some(match language {
        Language::CSharp => "csharp",
        Language::JavaScript | Language::TypeScript | Language::Tsx => "javascript",
        Language::Python => "python",
        Language::Rust => "rust",
        Language::Go => "go",
        Language::Html | Language::Vue => "html",
        _ => return None,
    })
}

/// The languages templates can be written for: (key, title).
pub const LANGUAGES: [(&str, &str); 6] = [("csharp", "C#"), ("javascript", "JavaScript / TypeScript"), ("python", "Python"), ("rust", "Rust"), ("go", "Go"), ("html", "HTML")];

/// The templates that come with the IDE.
pub fn builtin() -> Vec<Template> {
    let csharp: &[(&str, &str, &str)] = &[
        ("prop", "Property with get and set", "public $type=int$ $name=Name$ { get; set; }$END$"),
        ("propg", "Property with a private setter", "public $type=int$ $name=Name$ { get; private set; }$END$"),
        ("propfull", "Property with a backing field", "private $type=int$ $field=_value$;\n\npublic $type$ $name=Value$\n{\n\tget => $field$;\n\tset => $field$ = value;\n}$END$"),
        ("ctor", "Constructor", "public $CLASS$()\n{\n\t$END$\n}"),
        ("cw", "Console.WriteLine", "Console.WriteLine($END$);"),
        ("for", "for loop", "for (var $i=i$ = 0; $i$ < $length=length$; $i$++)\n{\n\t$END$\n}"),
        ("forr", "Reverse for loop", "for (var $i=i$ = $length=length$ - 1; $i$ >= 0; $i$--)\n{\n\t$END$\n}"),
        ("foreach", "foreach loop", "foreach (var $item=item$ in $collection=collection$)\n{\n\t$END$\n}"),
        ("if", "if statement", "if ($condition=true$)\n{\n\t$END$\n}"),
        ("else", "else block", "else\n{\n\t$END$\n}"),
        ("while", "while loop", "while ($condition=true$)\n{\n\t$END$\n}"),
        ("do", "do…while loop", "do\n{\n\t$END$\n} while ($condition=true$);"),
        ("try", "try…catch", "try\n{\n\t$END$\n}\ncatch ($exception=Exception$ $e=e$)\n{\n\tthrow;\n}"),
        ("tryf", "try…finally", "try\n{\n\t$END$\n}\nfinally\n{\n}"),
        ("switch", "switch statement", "switch ($expression=value$)\n{\n\tcase $case=0$:\n\t\t$END$\n\t\tbreak;\n\tdefault:\n\t\tbreak;\n}"),
        ("using", "using statement", "using (var $resource=resource$ = $value=null$)\n{\n\t$END$\n}"),
        ("lock", "lock statement", "lock ($expression=this$)\n{\n\t$END$\n}"),
        ("class", "Class", "public class $name=MyClass$\n{\n\t$END$\n}"),
        ("interface", "Interface", "public interface $name=IMyInterface$\n{\n\t$END$\n}"),
        ("enum", "Enum", "public enum $name=MyEnum$\n{\n\t$END$\n}"),
        ("record", "Record", "public record $name=MyRecord$($END$);"),
        ("struct", "Struct", "public struct $name=MyStruct$\n{\n\t$END$\n}"),
        ("namespace", "Namespace", "namespace $name=MyNamespace$\n{\n\t$END$\n}"),
        ("svm", "static void Main", "static void Main(string[] args)\n{\n\t$END$\n}"),
        ("main", "public static void Main", "public static void Main(string[] args)\n{\n\t$END$\n}"),
        ("test", "Test method (xUnit, NUnit or MSTest, as the project uses)", "$TEST$\npublic void $name=Test$()\n{\n\t$END$\n}"),
        ("nn", "If not null", "if ($value=value$ != null)\n{\n\t$END$\n}"),
        ("ifn", "If null", "if ($value=value$ == null)\n{\n\t$END$\n}"),
        ("todo", "TODO comment", "// TODO: $END$"),
    ];
    let javascript: &[(&str, &str, &str)] = &[
        ("log", "console.log", "console.log($END$);"),
        ("fn", "Function", "function $name=name$($params=$) {\n\t$END$\n}"),
        ("afn", "Arrow function", "const $name=name$ = ($params=$) => {\n\t$END$\n};"),
        ("for", "for loop", "for (let $i=i$ = 0; $i$ < $array=array$.length; $i$++) {\n\t$END$\n}"),
        ("forof", "for…of loop", "for (const $item=item$ of $items=items$) {\n\t$END$\n}"),
        ("if", "if statement", "if ($condition=condition$) {\n\t$END$\n}"),
        ("try", "try…catch", "try {\n\t$END$\n} catch ($e=error$) {\n\tconsole.error($e$);\n}"),
        ("class", "Class", "class $name=Name$ {\n\tconstructor($params=$) {\n\t\t$END$\n\t}\n}"),
        ("imp", "Import", "import { $what=name$ } from '$module=module$';$END$"),
    ];
    let python: &[(&str, &str, &str)] = &[
        ("def", "Function", "def $name=name$($params=$):\n\t$END$"),
        ("class", "Class", "class $name=Name$:\n\tdef __init__(self$params=$):\n\t\t$END$"),
        ("for", "for loop", "for $item=item$ in $items=items$:\n\t$END$"),
        ("if", "if statement", "if $condition=condition$:\n\t$END$"),
        ("main", "if __name__ == \"__main__\"", "if __name__ == \"__main__\":\n\t$END$"),
        ("try", "try…except", "try:\n\t$END$\nexcept $exception=Exception$ as $e=e$:\n\traise"),
        ("with", "with statement", "with $expression=open(path)$ as $name=f$:\n\t$END$"),
    ];
    let rust: &[(&str, &str, &str)] = &[
        ("fn", "Function", "fn $name=name$($params=$) {\n\t$END$\n}"),
        ("pfn", "Public function", "pub fn $name=name$($params=$) {\n\t$END$\n}"),
        ("test", "Test function", "#[test]\nfn $name=it_works$() {\n\t$END$\n}"),
        ("for", "for loop", "for $item=item$ in $iter=iter$ {\n\t$END$\n}"),
        ("match", "match expression", "match $expression=value$ {\n\t$pattern=_$ => $END$,\n}"),
        ("st", "Struct", "struct $name=Name$ {\n\t$END$\n}"),
        ("impl", "impl block", "impl $name=Name$ {\n\t$END$\n}"),
        ("println", "println!", "println!(\"{}\", $value=value$);$END$"),
    ];
    let go: &[(&str, &str, &str)] = &[
        ("func", "Function", "func $name=name$($params=$) {\n\t$END$\n}"),
        ("iferr", "if err != nil", "if err != nil {\n\treturn err$END$\n}"),
        ("for", "for loop", "for $i=i$ := 0; $i$ < $n=n$; $i$++ {\n\t$END$\n}"),
        ("forr", "for range loop", "for $key=_$, $value=v$ := range $items=items$ {\n\t$END$\n}"),
        ("pl", "fmt.Println", "fmt.Println($END$)"),
        ("test", "Test function", "func Test$name=Name$(t *testing.T) {\n\t$END$\n}"),
        ("st", "Struct type", "type $name=Name$ struct {\n\t$END$\n}"),
    ];
    let html: &[(&str, &str, &str)] = &[
        ("html5", "HTML5 document", "<!DOCTYPE html>\n<html lang=\"$lang=en$\">\n<head>\n\t<meta charset=\"UTF-8\">\n\t<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n\t<title>$title=Document$</title>\n</head>\n<body>\n\t$END$\n</body>\n</html>"),
        ("div", "div with a class", "<div class=\"$class=$\">$END$</div>"),
        ("a", "Link", "<a href=\"$href=#$\">$END$</a>"),
        ("script", "Script file", "<script src=\"$src=app.js$\"></script>$END$"),
        ("link", "Style sheet", "<link rel=\"stylesheet\" href=\"$href=style.css$\">$END$"),
        ("ul", "List", "<ul>\n\t<li>$END$</li>\n</ul>"),
    ];
    let mut all = Vec::new();
    for (language, list) in [("csharp", csharp), ("javascript", javascript), ("python", python), ("rust", rust), ("go", go), ("html", html)] {
        all.extend(list.iter().map(|(abbreviation, description, body)| Template { abbreviation: abbreviation.to_string(), description: description.to_string(), body: body.to_string(), language: language.to_string(), user: false }));
    }
    all
}

/// What an expansion knows of its place.
#[derive(Debug, Clone, Default)]
pub struct Context {
    /// The indentation of the line, and one indentation step of the file.
    pub indent: String,
    pub unit: String,
    /// The type the caret is in (`$CLASS$`).
    pub class_name: Option<String>,
    /// `[Fact]`, `[Test]` or `[TestMethod]` (`$TEST$`).
    pub test_attribute: String,
}

/// A template expanded: its text, its placeholders (char ranges in the text, the first one
/// edited and the others following it), in the order they are filled, and where the caret
/// ends.
#[derive(Debug, Clone, PartialEq)]
pub struct Expansion {
    pub text: String,
    pub fields: Vec<Vec<Range<usize>>>,
    pub end: usize,
}

pub fn expand(body: &str, context: &Context) -> Expansion {
    let mut text = String::new();
    let mut length = 0usize; // chars in `text`
    let mut names: Vec<(String, String)> = Vec::new(); // name, default
    let mut fields: Vec<Vec<Range<usize>>> = Vec::new();
    let mut end = None;
    let push = |text: &mut String, length: &mut usize, piece: &str| {
        text.push_str(piece);
        *length += piece.chars().count();
    };
    let chars: Vec<char> = body.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\n' => {
                push(&mut text, &mut length, "\n");
                push(&mut text, &mut length, &context.indent);
                index += 1;
            }
            '\t' => {
                push(&mut text, &mut length, &context.unit);
                index += 1;
            }
            '$' => {
                let Some(close) = chars[index + 1..].iter().position(|c| *c == '$') else {
                    push(&mut text, &mut length, "$");
                    index += 1;
                    continue;
                };
                let inner: String = chars[index + 1..index + 1 + close].iter().collect();
                index += close + 2;
                if inner.is_empty() {
                    push(&mut text, &mut length, "$");
                    continue;
                }
                let (name, default) = match inner.split_once('=') {
                    Some((name, default)) => (name.to_string(), Some(default.to_string())),
                    None => (inner.clone(), None),
                };
                match name.as_str() {
                    "END" => end = Some(length),
                    "CLASS" if context.class_name.is_some() => push(&mut text, &mut length, context.class_name.as_deref().unwrap_or_default()),
                    "TEST" => push(&mut text, &mut length, if context.test_attribute.is_empty() { "[Fact]" } else { &context.test_attribute }),
                    _ => {
                        let name = if name == "CLASS" { "ClassName".to_string() } else { name };
                        let position = names.iter().position(|(n, _)| *n == name);
                        let default = match position {
                            Some(found) => names[found].1.clone(),
                            None => default.unwrap_or_else(|| name.clone()),
                        };
                        let start = length;
                        push(&mut text, &mut length, &default);
                        match position {
                            Some(found) => fields[found].push(start..length),
                            None => {
                                names.push((name, default));
                                fields.push(vec![start..length]);
                            }
                        }
                    }
                }
            }
            c => {
                let mut piece = [0u8; 4];
                push(&mut text, &mut length, c.encode_utf8(&mut piece));
                index += 1;
            }
        }
    }
    Expansion { end: end.unwrap_or(length), text, fields }
}

/// The name of the type declared around `at` (`$CLASS$`), from the syntax tree.
pub fn enclosing_type(rope: &ropey::Rope, tree: &tree_sitter::Tree, at: usize) -> Option<String> {
    let byte = rope.char_to_byte(at.min(rope.len_chars()));
    let mut node = tree.root_node().descendant_for_byte_range(byte, byte);
    while let Some(current) = node {
        let kind = current.kind();
        let declares_type = matches!(kind, "class_declaration" | "struct_declaration" | "record_declaration" | "record_struct_declaration" | "interface_declaration" | "class_definition" | "class" | "struct_item" | "impl_item");
        if declares_type {
            let name = current.child_by_field_name("name").or_else(|| current.child_by_field_name("type"));
            if let Some(name) = name {
                let range = name.byte_range();
                return Some(rope.byte_slice(range.start.min(rope.len_bytes())..range.end.min(rope.len_bytes())).to_string());
            }
        }
        node = current.parent();
    }
    None
}

/// Placeholders being filled in a buffer (absolute char ranges).
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub fields: Vec<Vec<Range<usize>>>,
    pub current: usize,
    pub end: usize,
    /// The buffer version the ranges are valid for.
    pub version: u64,
}

impl Session {
    /// The expansion inserted at `at`.
    pub fn new(expansion: &Expansion, at: usize, version: u64) -> Self {
        let fields = expansion.fields.iter().map(|ranges| ranges.iter().map(|r| at + r.start..at + r.end).collect()).collect();
        Self { fields, current: 0, end: at + expansion.end, version }
    }

    /// The range edited for the current placeholder.
    pub fn primary(&self) -> Option<Range<usize>> {
        self.fields.get(self.current).and_then(|f| f.first()).cloned()
    }

    /// Every range with whether it belongs to the current placeholder (to paint them).
    pub fn ranges(&self) -> Vec<(Range<usize>, bool)> {
        let mut all: Vec<(Range<usize>, bool)> = self.fields.iter().enumerate().flat_map(|(index, ranges)| ranges.iter().map(move |r| (r.clone(), index == self.current))).collect();
        all.sort_by_key(|(r, _)| r.start);
        all
    }

    /// Moves every position at or after `at` by `delta` (an edit of that size there).
    fn shift(&mut self, at: usize, delta: isize, skip: Option<(usize, usize)>) {
        let moved = |p: usize| (p as isize + delta).max(0) as usize;
        for (field_index, ranges) in self.fields.iter_mut().enumerate() {
            for (range_index, range) in ranges.iter_mut().enumerate() {
                if Some((field_index, range_index)) == skip {
                    continue;
                }
                if range.start >= at {
                    *range = moved(range.start)..moved(range.end);
                } else if range.end >= at {
                    range.end = moved(range.end).max(range.start);
                }
            }
        }
        if self.end >= at {
            self.end = moved(self.end);
        }
    }

    /// After the text changed by `delta` chars with the selection `edited` (before the edit)
    /// inside the current placeholder: its range grows or shrinks, what follows moves, and its
    /// other places are rewritten with its new text (in the same undo step as the typing).
    /// Returns the selection to keep, or None when the edit was elsewhere (the session ends).
    pub fn follow(&mut self, buffer: &mut Buffer, edited: Range<usize>, delta: isize, selection: Selection) -> Option<Selection> {
        let primary = self.primary()?;
        if edited.start < primary.start || edited.end > primary.end {
            return None;
        }
        // The current placeholder takes the change; the places after it move.
        self.shift(primary.end, delta, Some((self.current, 0)));
        let new_end = (primary.end as isize + delta).max(primary.start as isize) as usize;
        self.fields[self.current][0] = primary.start..new_end;
        let value = buffer.slice(primary.start..new_end);
        let length = value.chars().count();
        // Its other places, from the last one, so that the earlier positions stay right.
        let mut others: Vec<usize> = (1..self.fields[self.current].len()).collect();
        others.sort_by_key(|i| std::cmp::Reverse(self.fields[self.current][*i].start));
        let mut selection = selection;
        buffer.begin(selection);
        for index in others {
            let range = self.fields[self.current][index].clone();
            if buffer.slice(range.clone()) == value {
                continue;
            }
            buffer.replace(range.clone(), &value);
            let change = length as isize - range.len() as isize;
            self.fields[self.current][index] = range.start..range.start + length;
            self.shift(range.end, change, Some((self.current, index)));
            let moved = |p: usize| if p >= range.end { (p as isize + change).max(0) as usize } else { p };
            selection = Selection { anchor: moved(selection.anchor), head: moved(selection.head) };
        }
        buffer.commit(selection, true);
        self.version = buffer.version;
        Some(selection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> Context {
        Context { indent: "    ".into(), unit: "    ".into(), class_name: Some("Greeter".into()), test_attribute: "[Test]".into() }
    }

    #[test]
    fn placeholders_defaults_links_and_indentation() {
        let body = builtin().into_iter().find(|t| t.abbreviation == "for" && t.language == "csharp").unwrap().body;
        let expansion = expand(&body, &context());
        assert_eq!(expansion.text, "for (var i = 0; i < length; i++)\n    {\n        \n    }");
        assert_eq!(expansion.fields.len(), 2, "i and length");
        assert_eq!(expansion.fields[0].len(), 3, "i is edited in three places");
        assert_eq!(expansion.fields[1], vec![20..26]);
        assert_eq!(&expansion.text[expansion.end - 8..expansion.end], "        ", "the caret ends inside the block");
        // $CLASS$, $TEST$, $$, an empty default.
        assert_eq!(expand("public $CLASS$() {}", &context()).text, "public Greeter() {}");
        let unknown = expand("public $CLASS$() {}", &Context::default());
        assert_eq!((unknown.text.as_str(), unknown.fields.len()), ("public ClassName() {}", 1), "unknown: a placeholder");
        assert_eq!(expand("$TEST$\nvoid $name=T$()", &context()).text, "[Test]\n    void T()");
        let money = expand("cost: $$5 $x=$!", &Context::default());
        assert_eq!((money.text.as_str(), money.fields.clone()), ("cost: $5 !", vec![vec![9..9]]));
        assert_eq!(money.end, 10, "no $END$: the caret ends after the text");
    }

    #[test]
    fn every_builtin_expands_with_a_caret_place() {
        for template in builtin() {
            let expansion = expand(&template.body, &context());
            assert!(expansion.end <= expansion.text.chars().count(), "{}", template.abbreviation);
            assert!(!expansion.text.contains('$') || template.body.contains("$$"), "{}: {}", template.abbreviation, expansion.text);
            assert!(template.abbreviation.chars().all(|c| c.is_alphanumeric() || c == '_'), "{}", template.abbreviation);
        }
        assert!(builtin().iter().filter(|t| t.language == "csharp").count() >= 29);
    }

    #[test]
    fn the_enclosing_type_names_the_constructor() {
        let text = "namespace N;\npublic class Greeter\n{\n    ctor\n}\n";
        let rope = ropey::Rope::from_str(text);
        let mut syntax = crate::core::syntax::Syntax::new(Language::CSharp).unwrap();
        syntax.reparse(&rope);
        let at = text.find("ctor").unwrap() + 4;
        assert_eq!(enclosing_type(&rope, syntax.tree().unwrap(), at).as_deref(), Some("Greeter"));
        assert_eq!(enclosing_type(&rope, syntax.tree().unwrap(), 2), None);
    }

    #[test]
    fn typing_in_a_placeholder_edits_its_other_places() {
        let expansion = expand("for (var $i=i$ = 0; $i$ < $n=n$; $i$++) { $END$ }", &Context::default());
        let mut buffer = Buffer::from_text(&expansion.text);
        let mut session = Session::new(&expansion, 0, buffer.version);
        assert_eq!(session.primary(), Some(9..10));
        // Select the placeholder and type "index" over it.
        buffer.begin(Selection { anchor: 9, head: 10 });
        buffer.replace(9..10, "index");
        buffer.commit(Selection::caret(14), true);
        let selection = session.follow(&mut buffer, 9..10, 4, Selection::caret(14)).unwrap();
        assert_eq!(buffer.text(), "for (var index = 0; index < n; index++) {  }");
        assert_eq!(selection, Selection::caret(14));
        assert_eq!(session.fields[1], vec![28..29], "n moved");
        assert_eq!(buffer.slice(session.end - 2..session.end + 2), "{  }", "the end marker moved too");
        // An edit outside the placeholder ends the session.
        assert!(session.follow(&mut buffer, 0..0, 1, Selection::caret(1)).is_none());
        // One undo takes back the typing and its copies.
        buffer.undo();
        assert_eq!(buffer.text(), expansion.text);
    }
}
