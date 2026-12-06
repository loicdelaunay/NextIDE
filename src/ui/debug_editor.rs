//! Debugger hooks of the code editor: breakpoint glyphs in the gutter, values shown at the end
//! of lines while stopped, debug entries of the context menu and of the test run icons.

use super::editor::{Doc, EditorAction};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::breakpoints::Kind;
use crate::core::i18n::tr;
use egui::{Color32, FontId, Painter, Pos2, Rect, Stroke, Ui, pos2, vec2};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

/// A debug session is paused: the editor's debug entries (evaluate, watches) are enabled.
pub static PAUSED: AtomicBool = AtomicBool::new(false);
/// The adapter of the paused session can set the next statement (`gotoTargets`).
pub static GOTO: AtomicBool = AtomicBool::new(false);

/// How a breakpoint is drawn in the gutter, and its tooltip.
#[derive(Debug, Clone, PartialEq)]
pub struct Mark {
    pub kind: Kind,
    /// A logpoint (does not stop): a diamond instead of a circle.
    pub diamond: bool,
    pub tooltip: String,
}

/// A value shown greyed after the end of a line while stopped ("total = 3"), or the exception
/// at the line the program stopped on.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineValue {
    /// 1-based line.
    pub line: usize,
    pub text: String,
    pub error: bool,
}

/// What the editor asks the debugger.
#[derive(Debug, Clone, PartialEq)]
pub enum DebugRequest {
    /// Right click on the breakpoint column (1-based line, where the popup opens).
    BreakpointMenu { line: usize, pos: Pos2 },
    AddWatch(String),
    Evaluate(String),
    RunToCursor { line: usize },
    SetNextStatement { line: usize },
    DebugTests { ids: Vec<String> },
}

/// Paints a breakpoint centered on `center`: a red disc, with a plus when conditional, a
/// diamond for a logpoint, a ring when disabled, grey when the adapter could not bind it.
pub fn paint_breakpoint(painter: &Painter, center: Pos2, th: &Theme, mark: Option<&Mark>) {
    let red = th.c.error;
    let (kind, diamond) = mark.map(|m| (m.kind, m.diamond)).unwrap_or((Kind::Line, false));
    let shape = |fill: Option<Color32>, stroke: Option<Color32>| {
        if diamond {
            let r = 6.0;
            let points = vec![pos2(center.x, center.y - r), pos2(center.x + r, center.y), pos2(center.x, center.y + r), pos2(center.x - r, center.y)];
            painter.add(egui::Shape::convex_polygon(points, fill.unwrap_or(Color32::TRANSPARENT), stroke.map(|c| Stroke::new(1.5, c)).unwrap_or(Stroke::NONE)));
        } else {
            if let Some(fill) = fill {
                painter.circle_filled(center, 5.5, fill);
            }
            if let Some(stroke) = stroke {
                painter.circle_stroke(center, 4.8, Stroke::new(1.5, stroke));
            }
        }
    };
    match kind {
        Kind::Line | Kind::Logpoint => shape(Some(red), None),
        Kind::Conditional => {
            shape(Some(red), None);
            let white = Color32::WHITE;
            painter.line_segment([pos2(center.x - 3.0, center.y), pos2(center.x + 3.0, center.y)], Stroke::new(1.4, white));
            painter.line_segment([pos2(center.x, center.y - 3.0), pos2(center.x, center.y + 3.0)], Stroke::new(1.4, white));
        }
        Kind::Disabled => shape(None, Some(red)),
        Kind::Unverified => {
            shape(Some(Theme::alpha(th.c.outline, 0.35)), Some(th.c.outline));
        }
    }
}

/// The values of a line, greyed after its end (`end` is where its text stops).
pub fn paint_inline_values(painter: &Painter, th: &Theme, font: &FontId, end: Pos2, row_height: f32, line: usize, values: &[InlineValue]) {
    let texts: Vec<&InlineValue> = values.iter().filter(|v| v.line == line).collect();
    if texts.is_empty() {
        return;
    }
    let size = (font.size * 0.92).max(10.0);
    let mut x = end.x + 24.0;
    for value in texts {
        let color = if value.error { th.c.error } else { Theme::alpha(th.c.on_surface_variant, 0.62) };
        let galley = painter.layout_no_wrap(value.text.clone(), FontId::new(size, font.family.clone()), color);
        let y = end.y + (row_height - galley.size().y) / 2.0;
        if value.error {
            let rect = Rect::from_min_size(pos2(x - 6.0, end.y + 2.0), vec2(galley.size().x + 12.0, row_height - 4.0));
            painter.rect_filled(rect, 4.0, Theme::alpha(th.c.error, 0.12));
        }
        x += galley.size().x + 18.0;
        painter.galley(pos2(x - galley.size().x - 18.0, y), galley, color);
    }
}

/// The expression to evaluate at `at`: the selection when `at` is in it, else the dotted
/// member chain ending at the word (`stock.items` on `items`). Calls are not evaluated
/// (they could change the program), nor keywords, strings, comments or numbers.
pub fn expression_at(doc: &mut Doc, at: usize) -> Option<(Range<usize>, String)> {
    let selection = doc.sel.range();
    if !selection.is_empty() && selection.contains(&at) {
        let text = doc.buffer.slice(selection.clone());
        return (!text.contains('\n') && text.trim().len() <= 200 && !text.trim().is_empty()).then(|| (selection, text.trim().to_string()));
    }
    let word = doc.buffer.word_range(at);
    if word.is_empty() {
        return None;
    }
    if matches!(doc.token_at(word.start), Some(crate::core::syntax::Token::String | crate::core::syntax::Token::Comment | crate::core::syntax::Token::Number | crate::core::syntax::Token::Keyword)) {
        // `this` and `self` are worth a value.
        let text = doc.buffer.slice(word.clone());
        if !matches!(text.as_str(), "this" | "self" | "base") {
            return None;
        }
    }
    let line_start = doc.buffer.rope.char_to_line(word.start.min(doc.buffer.rope.len_chars()));
    let line_start = doc.buffer.rope.line_to_char(line_start);
    let before = doc.buffer.slice(line_start..word.start);
    let chain = member_chain_before(&before);
    let start = word.start - chain.chars().count();
    let text = doc.buffer.slice(start..word.end);
    (!text.is_empty() && !text.chars().next().is_some_and(|c| c.is_ascii_digit())).then_some((start..word.end, text))
}

/// The `a.b.` (or `a->b.`, `a::b::`) part just before a word, without calls or indexers.
pub fn member_chain_before(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut start = chars.len();
    loop {
        // A separator…
        let separator = if start >= 1 && chars[start - 1] == '.' && !(start >= 2 && chars[start - 2] == '.') {
            1
        } else if start >= 2 && ((chars[start - 2] == '-' && chars[start - 1] == '>') || (chars[start - 2] == ':' && chars[start - 1] == ':')) {
            2
        } else {
            break;
        };
        // …preceded by an identifier.
        let mut word_start = start - separator;
        while word_start > 0 && (chars[word_start - 1].is_alphanumeric() || chars[word_start - 1] == '_') {
            word_start -= 1;
        }
        if word_start == start - separator {
            break;
        }
        start = word_start;
    }
    chars[start..].iter().collect()
}

/// Debug entries of the editor's context menu.
pub fn context_menu(ui: &mut Ui, th: &Theme, doc: &mut Doc, actions: &mut Vec<EditorAction>) {
    let paused = PAUSED.load(Ordering::Relaxed);
    let line = doc.caret_line_col().0 + 1;
    let expression = expression_at(doc, doc.sel.head).map(|(_, text)| text);
    if widgets::menu_item(ui, th, icons::REDO, "Run to cursor", "", true) {
        actions.push(EditorAction::Debug(DebugRequest::RunToCursor { line }));
    }
    let goto = paused && GOTO.load(Ordering::Relaxed);
    let response = widgets::menu_item_response(ui, th, icons::KEYBOARD_RETURN, "Set next statement", goto);
    if response.clicked() {
        actions.push(EditorAction::Debug(DebugRequest::SetNextStatement { line }));
    }
    if paused && !goto {
        response.on_disabled_hover_text(tr("The debugger of this session cannot move the execution point (no gotoTargets support)."));
    }
    let label = |what: &str| match &expression {
        Some(text) => format!("{} '{}'", tr(what), if text.chars().count() > 30 { format!("{}…", text.chars().take(30).collect::<String>()) } else { text.clone() }),
        None => what.to_string(),
    };
    if widgets::menu_item(ui, th, icons::VISIBILITY, &label("Add to watches"), "", expression.is_some()) {
        actions.push(EditorAction::Debug(DebugRequest::AddWatch(expression.clone().unwrap_or_default())));
    }
    if widgets::menu_item(ui, th, icons::FUNCTION, &label("Evaluate"), "", paused) {
        actions.push(EditorAction::Debug(DebugRequest::Evaluate(expression.clone().unwrap_or_default())));
    }
}

/// Right click on a test's run icon: run or debug it.
pub fn test_mark_menu(hit: &egui::Response, th: &Theme, ids: &[String], dotnet: bool, actions: &mut Vec<EditorAction>) {
    hit.context_menu(|ui| {
        ui.set_min_width(180.0);
        if widgets::menu_item(ui, th, icons::PLAY_ARROW, "Run", "", true) {
            actions.push(EditorAction::RunTests { ids: ids.to_vec() });
        }
        let response = widgets::menu_item_response(ui, th, icons::BUG_REPORT, "Debug", dotnet);
        if response.clicked() {
            actions.push(EditorAction::Debug(DebugRequest::DebugTests { ids: ids.to_vec() }));
        }
        if !dotnet {
            response.on_disabled_hover_text(tr("Debugging tests is available for .NET tests."));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_chains_stop_at_calls_and_indexers() {
        assert_eq!(member_chain_before("    print(stock."), "stock.");
        assert_eq!(member_chain_before("x = self.stock."), "self.stock.");
        assert_eq!(member_chain_before("var n = items[0]."), "");
        assert_eq!(member_chain_before("total(). "), "");
        assert_eq!(member_chain_before("node->next->"), "node->next->");
        assert_eq!(member_chain_before("std::"), "std::");
        assert_eq!(member_chain_before("a .. "), "");
        assert_eq!(member_chain_before("call(a, b"), "");
    }
}
