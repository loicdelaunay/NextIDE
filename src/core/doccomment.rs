//! Documentation comments prepared as in Rider: `///` above a C# member becomes a `<summary>`
//! with its `<param>`, `<typeparam>` and `<returns>`; Enter after `/**` gives a JSDoc
//! (JavaScript / TypeScript) or Doxygen (C / C++) block; `"""` under a Python `def` a
//! docstring with its arguments; `//` above a Go declaration starts with its name. The
//! declaration is read from the lines under the comment.

use super::syntax::Language;

/// What to insert at the caret and where the caret goes in it (chars).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub text: String,
    pub caret: usize,
}

/// The declaration under a comment: its first lines joined, up to the body.
pub fn declaration_after(lines: &[String]) -> String {
    let mut text = String::new();
    for line in lines.iter().take(6) {
        let trimmed = line.trim();
        if text.is_empty() && (trimmed.is_empty() || trimmed.starts_with('[') || trimmed.starts_with('@') || trimmed.starts_with("#[")) {
            continue; // blank lines, attributes and decorators before the declaration
        }
        text.push(' ');
        text.push_str(trimmed);
        if trimmed.contains('{') || trimmed.ends_with(';') || trimmed.contains("=>") || trimmed.ends_with(':') {
            break;
        }
    }
    text.trim().to_string()
}

/// The names of the parameters between the first parentheses (types, modifiers, defaults
/// and attributes left out).
pub fn parameters(declaration: &str, language: Language) -> Vec<String> {
    let Some(open) = declaration.find('(') else { return vec![] };
    let mut depth = 0;
    let mut end = declaration.len();
    for (i, c) in declaration[open..].char_indices() {
        match c {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' | '>' | ']' | '}' => {
                depth -= 1;
                if depth == 0 && c == ')' {
                    end = open + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let inside = &declaration[open + 1..end];
    let mut parts = Vec::new();
    let (mut depth, mut current) = (0, String::new());
    for c in inside.chars() {
        match c {
            '(' | '<' | '[' | '{' => depth += 1,
            ')' | '>' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    parts.push(current);
    parts
        .into_iter()
        .filter_map(|part| {
            let part = part.split('=').next().unwrap_or("").trim().to_string();
            let part = if part.starts_with('[') { part.split_once(']').map(|(_, r)| r.trim().to_string()).unwrap_or_default() } else { part };
            if part.is_empty() || part == "self" || part == "&self" || part == "&mut self" || part == "cls" || part == "void" || part == "..." {
                return None;
            }
            let name = match language {
                // Name first: `name: Type`, `name?: Type`, `*args`.
                Language::Python | Language::TypeScript | Language::Tsx | Language::Rust | Language::Go => {
                    let first = part.split([':', ' ']).next().unwrap_or("");
                    // Go: `a, b int` gives `a` and `b int`; the type follows the name.
                    first.trim_end_matches('?').trim_start_matches('*').to_string()
                }
                Language::JavaScript => part.trim_start_matches("...").split([':', ' ']).next().unwrap_or("").to_string(),
                // Type first: the last identifier.
                _ => part.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).next_back().unwrap_or("").to_string(),
            };
            let name = name.trim_start_matches("...").trim_start_matches('&').to_string();
            // Rust: `mut x: i32`.
            let name = if name == "mut" { part.split([':', ' ']).nth(1).unwrap_or("").to_string() } else { name };
            (!name.is_empty() && name.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')).then_some(name)
        })
        .collect()
}

/// `Task<int> Load<T, U>(…)` → ["T", "U"] (the generic parameters of the member itself).
fn type_parameters(declaration: &str) -> Vec<String> {
    let before = declaration.split('(').next().unwrap_or(declaration).trim_end();
    if !before.ends_with('>') {
        return vec![];
    }
    let Some(open) = before.rfind('<') else { return vec![] };
    before[open + 1..before.len() - 1].split(',').map(|t| t.trim().trim_start_matches("in ").trim_start_matches("out ").to_string()).filter(|t| !t.is_empty()).collect()
}

/// The C# member returns something worth documenting (not void, Task, a constructor…).
fn csharp_returns(declaration: &str) -> bool {
    let Some(head) = declaration.split('(').next() else { return false };
    let words: Vec<&str> = head.split_whitespace().collect();
    // [modifiers…] ReturnType Name<T>
    if words.len() < 2 || declaration.find('(').is_none() {
        return false;
    }
    let return_type = words[words.len() - 2];
    let modifiers = ["public", "private", "protected", "internal", "static", "virtual", "override", "abstract", "sealed", "async", "extern", "new", "unsafe", "partial", "readonly"];
    if modifiers.contains(&return_type) {
        return false; // a constructor: `public Name(`
    }
    !matches!(return_type, "void" | "Task" | "ValueTask")
}

/// `///` typed on a line above a C# member (the line holds only `///`): what follows the
/// slashes. Nothing above a line that is not a declaration, or when it is already documented.
pub fn csharp(indent: &str, below: &[String], above: Option<&str>) -> Option<Template> {
    if above.is_some_and(|line| line.trim_start().starts_with("///")) || below.first().is_some_and(|line| line.trim_start().starts_with("///")) {
        return None;
    }
    let declaration = declaration_after(below);
    let starts_declaration = |d: &str| {
        let words = ["public", "private", "protected", "internal", "static", "class", "struct", "interface", "record", "enum", "delegate", "abstract", "sealed", "virtual", "override", "async", "readonly", "event", "partial", "void"];
        let first = d.split_whitespace().next().unwrap_or("");
        words.contains(&first) || d.contains('(') || d.contains("{ get")
    };
    let mut text = " <summary>\n".to_string();
    let line = |text: &mut String, content: &str| text.push_str(&format!("{indent}/// {content}\n"));
    text.push_str(&format!("{indent}/// "));
    let caret = text.chars().count();
    text.push('\n');
    text.push_str(&format!("{indent}/// </summary>"));
    if !declaration.is_empty() && starts_declaration(&declaration) {
        let mut extra = String::new();
        let is_type = ["class ", "struct ", "interface ", "record ", "enum "].iter().any(|k| declaration.contains(k));
        if !is_type || declaration.contains("record ") || declaration.contains('(') {
            for name in type_parameters(&declaration) {
                line(&mut extra, &format!("<typeparam name=\"{name}\"></typeparam>"));
            }
            for name in parameters(&declaration, Language::CSharp) {
                line(&mut extra, &format!("<param name=\"{name}\"></param>"));
            }
            if !is_type && csharp_returns(&declaration) {
                line(&mut extra, "<returns></returns>");
            }
        }
        if !extra.is_empty() {
            text.push('\n');
            text.push_str(extra.trim_end_matches('\n'));
        }
    }
    Some(Template { text, caret })
}

/// Enter after `/**` (JavaScript / TypeScript: JSDoc; C / C++: Doxygen): the block, closed.
pub fn block(language: Language, indent: &str, below: &[String]) -> Template {
    let declaration = declaration_after(below);
    let params = parameters(&declaration, language);
    let mut text = format!("\n{indent} * ");
    let mut caret = text.chars().count();
    match language {
        Language::C | Language::Cpp => {
            text.push_str("@brief ");
            caret = text.chars().count();
            for name in &params {
                text.push_str(&format!("\n{indent} * @param {name} "));
            }
            let head = declaration.split('(').next().unwrap_or("");
            let returns = declaration.contains('(') && head.split_whitespace().count() >= 2 && !head.split_whitespace().any(|w| w == "void");
            if returns {
                text.push_str(&format!("\n{indent} * @return "));
            }
        }
        _ => {
            for name in &params {
                text.push_str(&format!("\n{indent} * @param {name} "));
            }
            // TypeScript says what a function returns: `): Type {`.
            let returns = declaration.split(')').nth(1).is_some_and(|rest| rest.trim_start().starts_with(':') && !rest.contains("void"));
            if returns {
                text.push_str(&format!("\n{indent} * @returns "));
            }
        }
    }
    text.push_str(&format!("\n{indent} */"));
    Template { text, caret }
}

/// `"""` typed as the first line of a Python function or class body: the docstring.
pub fn python(indent: &str, above: &[String]) -> Option<Template> {
    // The `def` / `class` header ending on the line above (possibly over several lines).
    let header: Vec<&String> = above.iter().rev().take(6).collect();
    let mut declaration = String::new();
    for line in header.iter().rev() {
        let trimmed = line.trim();
        if trimmed.starts_with("def ") || trimmed.starts_with("async def ") || trimmed.starts_with("class ") || !declaration.is_empty() {
            declaration.push(' ');
            declaration.push_str(trimmed);
        }
    }
    let declaration = declaration.trim();
    if declaration.is_empty() || !declaration.ends_with(':') {
        return None;
    }
    let mut text = String::new();
    let caret = 0;
    if declaration.starts_with("class ") {
        text.push_str("\"\"\"");
        return Some(Template { text, caret });
    }
    let params = parameters(declaration, Language::Python);
    let returns = declaration.split(')').next_back().is_some_and(|tail| tail.contains("->") && !tail.contains("None"));
    if !params.is_empty() {
        text.push_str(&format!("\n\n{indent}Args:"));
        for name in &params {
            text.push_str(&format!("\n{indent}    {name}: "));
        }
    }
    if returns {
        text.push_str(&format!("\n\n{indent}Returns:\n{indent}    "));
    }
    if !text.is_empty() {
        text.push_str(&format!("\n{indent}"));
    }
    text.push_str("\"\"\"");
    Some(Template { text, caret })
}

/// `//` typed above a Go declaration: the comment starts with its name (Go's convention).
pub fn go(below: &[String]) -> Option<String> {
    let declaration = declaration_after(below);
    let mut words = declaration.split_whitespace();
    let name = match words.next()? {
        "func" => {
            let rest = declaration.trim_start_matches("func").trim_start();
            // A method: `func (s *Server) Start(`.
            let rest = if rest.starts_with('(') { rest.split_once(')').map(|(_, r)| r.trim_start()).unwrap_or(rest) } else { rest };
            rest.split(['(', '[', ' ']).next()?.to_string()
        }
        "type" | "var" | "const" => words.next()?.split(['[', '=']).next()?.to_string(),
        _ => return None,
    };
    (!name.is_empty()).then(|| format!(" {name} "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    #[test]
    fn csharp_summary_with_parameters_and_returns() {
        let below = lines("    [HttpGet]\n    public async Task<UserEntity> GetOrCreate<T>(IUser discordUser, int count = 2, params string[] tags)\n    {");
        let template = csharp("    ", &below, None).unwrap();
        assert_eq!(
            template.text,
            " <summary>\n    /// \n    /// </summary>\n    /// <typeparam name=\"T\"></typeparam>\n    /// <param name=\"discordUser\"></param>\n    /// <param name=\"count\"></param>\n    /// <param name=\"tags\"></param>\n    /// <returns></returns>"
        );
        assert_eq!(&template.text[..template.caret], " <summary>\n    /// ");
        // void, Task and constructors return nothing worth documenting; classes have no params.
        assert!(!csharp("", &lines("public void Run(string[] args) {"), None).unwrap().text.contains("<returns>"));
        assert!(!csharp("", &lines("public Task SaveAsync() {"), None).unwrap().text.contains("<returns>"));
        assert!(!csharp("", &lines("public UserService(IDb db) {"), None).unwrap().text.contains("<returns>"));
        assert_eq!(csharp("", &lines("public class UserService"), None).unwrap().text, " <summary>\n/// \n/// </summary>");
        // Already documented: nothing.
        assert!(csharp("", &lines("/// <summary>"), None).is_none());
    }

    #[test]
    fn jsdoc_doxygen_python_and_go() {
        let ts = block(Language::TypeScript, "  ", &lines("  export function add(a: number, b?: number, ...rest: number[]): number {"));
        assert_eq!(ts.text, "\n   * \n   * @param a \n   * @param b \n   * @param rest \n   * @returns \n   */");
        let cpp = block(Language::Cpp, "", &lines("int area(const Shape& shape, double scale = 1.0) {"));
        assert_eq!(cpp.text, "\n * @brief \n * @param shape \n * @param scale \n * @return \n */");
        assert_eq!(&cpp.text[..cpp.caret], "\n * @brief ");
        let py = python("    ", &lines("def describe(self, name: str, count=1) -> str:")).unwrap();
        assert_eq!(py.text, "\n\n    Args:\n        name: \n        count: \n\n    Returns:\n        \n    \"\"\"");
        assert_eq!(python("    ", &lines("x = 1")), None);
        assert_eq!(go(&lines("func (s *Server) Start(ctx context.Context) error {")).as_deref(), Some(" Start "));
        assert_eq!(go(&lines("type Handler interface {")).as_deref(), Some(" Handler "));
        assert_eq!(go(&lines("x := 1")), None);
    }
}
