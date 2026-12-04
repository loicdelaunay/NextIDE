//! Structure of the current file, as in Rider: its types and members with their parameters
//! and types, shown under the explorer. A click goes to the member; the member at the caret
//! is highlighted (and scrolled to) as the caret moves.

use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::syntax::{Symbol, SymbolKind, Token};
use egui::{Align2, Color32, Ui, pos2};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct StructureView {
    /// Collapsed types, by "container.name".
    collapsed: HashSet<String>,
    /// Members sorted by name instead of the order of the file.
    pub sort: bool,
    /// The member at the caret last scrolled to, so that it is scrolled to once.
    followed: Option<(PathBuf, usize)>,
    /// How far the list is scrolled.
    offset: f32,
}

impl StructureView {
    pub fn new(sort: bool) -> Self {
        Self { sort, ..Default::default() }
    }
}

pub enum StructureAction {
    /// Go to a declaration: 1-based line, 0-based column, length of the name.
    Goto(usize, usize, usize),
    Hide,
    ToggleSort,
}

/// The file shown: its path, symbols with their details, and the caret's line (1-based).
pub struct StructureFile<'a> {
    pub path: &'a Path,
    pub symbols: &'a [Symbol],
    pub details: &'a [String],
    pub caret_line: usize,
}

pub fn kind_color(th: &Theme, kind: SymbolKind) -> Color32 {
    match kind {
        SymbolKind::Method | SymbolKind::Constructor | SymbolKind::Function | SymbolKind::Delegate => th.syntax(Token::Function),
        SymbolKind::Property | SymbolKind::Field | SymbolKind::Event | SymbolKind::Constant | SymbolKind::EnumMember => th.syntax(Token::Property),
        SymbolKind::Module => th.syntax(Token::Namespace),
        _ => th.syntax(Token::Type),
    }
}

/// Rows of the tree: (symbol index, level), children after their parent, collapsed types
/// without their members.
fn rows(symbols: &[Symbol], collapsed: &HashSet<String>, sort: bool) -> Vec<(usize, usize, bool)> {
    let root = symbols.len();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); root + 1];
    let mut stack: Vec<usize> = Vec::new();
    for (index, symbol) in symbols.iter().enumerate() {
        while stack.last().is_some_and(|&top| symbols[top].depth >= symbol.depth) {
            stack.pop();
        }
        children[stack.last().copied().unwrap_or(root)].push(index);
        stack.push(index);
    }
    if sort {
        for list in &mut children {
            list.sort_by(|a, b| symbols[*a].name.to_lowercase().cmp(&symbols[*b].name.to_lowercase()));
        }
    }
    let mut out = Vec::new();
    fn walk(node: usize, level: usize, symbols: &[Symbol], children: &[Vec<usize>], collapsed: &HashSet<String>, out: &mut Vec<(usize, usize, bool)>) {
        for &child in &children[node] {
            let has_children = !children[child].is_empty();
            out.push((child, level, has_children));
            if has_children && !collapsed.contains(&key(&symbols[child])) {
                walk(child, level + 1, symbols, children, collapsed, out);
            }
        }
    }
    walk(root, 0, symbols, &children, collapsed, &mut out);
    out
}

fn key(symbol: &Symbol) -> String {
    format!("{}.{}:{}", symbol.container, symbol.name, symbol.kind.label())
}

/// The innermost declaration containing the caret: the last symbol of each depth that starts
/// before it.
fn at_caret(symbols: &[Symbol], line: usize) -> Option<usize> {
    let mut chain: Vec<usize> = Vec::new();
    for (index, symbol) in symbols.iter().enumerate().filter(|(_, s)| s.line <= line) {
        chain.truncate(symbol.depth);
        if chain.len() == symbol.depth {
            chain.push(index);
        }
    }
    chain.last().copied()
}

/// The title bar of the structure section and its rows.
pub fn show(ui: &mut Ui, th: &Theme, view: &mut StructureView, file: Option<StructureFile>) -> Option<StructureAction> {
    let c = th.c;
    let mut action = None;
    ui.horizontal(|ui| {
        ui.set_height(34.0);
        ui.add_space(14.0);
        widgets::text(ui, "Structure", widgets::label(), c.on_surface);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_space(6.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            if widgets::icon_button_colored(ui, th, icons::MINIMIZE, "Hide the structure", c.on_surface_variant, 28.0).clicked() {
                action = Some(StructureAction::Hide);
            }
            let sort_color = if view.sort { c.primary } else { c.on_surface_variant };
            if widgets::icon_button_colored(ui, th, icons::SORT_BY_ALPHA, if view.sort { "Sorted by name (click for the order of the file)" } else { "In the order of the file (click to sort by name)" }, sort_color, 28.0).clicked() {
                action = Some(StructureAction::ToggleSort);
            }
        });
    });
    let Some(file) = file else {
        empty(ui, th, "Open a file to see its structure.");
        return action;
    };
    if file.symbols.is_empty() {
        empty(ui, th, "No declarations in this file.");
        return action;
    }
    let list = rows(file.symbols, &view.collapsed, view.sort);
    let current = at_caret(file.symbols, file.caret_line);
    let row_height = widgets::dense(24.0);
    // Follow the caret: scroll to its member once each time it changes.
    let mut scroll_to = None;
    if let Some(current) = current {
        let followed = Some((file.path.to_path_buf(), current));
        if view.followed != followed {
            view.followed = followed;
            scroll_to = list.iter().position(|(index, _, _)| *index == current);
        }
    }
    let mut toggle = None;
    ui.spacing_mut().item_spacing.y = 0.0;
    let mut area = egui::ScrollArea::vertical().id_salt("structure").auto_shrink([false, false]);
    if let Some(row) = scroll_to {
        let visible = ui.available_height();
        let top = row as f32 * row_height;
        if top < view.offset || top + row_height > view.offset + visible {
            area = area.vertical_scroll_offset((top - visible / 2.0).max(0.0));
        }
    }
    let output = area.show_rows(ui, row_height, list.len(), |ui, range| {
        for &(index, level, has_children) in &list[range] {
            let symbol = &file.symbols[index];
            let selected = current == Some(index);
            let (rect, response) = widgets::row(ui, th, ("structure", index), 24.0, selected);
            let mid = rect.center().y;
            let mut x = rect.left() + 8.0 + level as f32 * 14.0;
            let chevron = egui::Rect::from_min_max(pos2(x, rect.top()), pos2(x + 16.0, rect.bottom()));
            if has_children {
                let open = !view.collapsed.contains(&key(symbol));
                let glyph = if open { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
            }
            x += 18.0;
            ui.painter().text(pos2(x + 8.0, mid), Align2::CENTER_CENTER, super::shell::symbol_icon(symbol.kind), widgets::icon_font(15.0), kind_color(th, symbol.kind));
            x += 22.0;
            let fg = if selected { c.on_secondary_container } else { c.on_surface };
            let used = widgets::paint_text_clipped(ui, pos2(x, mid), rect.right() - 8.0 - x, &symbol.name, widgets::body(), fg);
            let detail = file.details.get(index).map(String::as_str).unwrap_or("");
            if !detail.is_empty() && x + used < rect.right() - 16.0 {
                widgets::paint_text_clipped(ui, pos2(x + used, mid), rect.right() - 8.0 - x - used, detail, widgets::body(), c.outline);
            }
            let response = response.on_hover_text(format!("{} {}{}", symbol.kind.label(), symbol.name, detail));
            if response.clicked() {
                let on_chevron = response.interact_pointer_pos().is_some_and(|p| chevron.contains(p));
                if has_children && on_chevron {
                    toggle = Some(key(symbol));
                } else {
                    action = Some(StructureAction::Goto(symbol.line, symbol.column.saturating_sub(1), symbol.name.chars().count()));
                }
            }
            if response.double_clicked() && has_children {
                toggle = Some(key(symbol));
            }
        }
    });
    view.offset = output.state.clamped_offset().y;
    if let Some(key) = toggle {
        if !view.collapsed.remove(&key) {
            view.collapsed.insert(key);
        }
    }
    action
}

fn empty(ui: &mut Ui, th: &Theme, text: &str) {
    ui.add_space(12.0);
    ui.vertical_centered(|ui| {
        widgets::text(ui, text, widgets::small(), th.c.outline);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn symbol(name: &str, kind: SymbolKind, line: usize, depth: usize) -> Symbol {
        Symbol { name: name.into(), kind, container: String::new(), line, column: 1, depth }
    }

    #[test]
    fn tree_rows_follow_depth_sort_and_collapse() {
        let symbols = vec![
            symbol("TaskController", SymbolKind::Class, 3, 0),
            symbol("_logger", SymbolKind::Field, 5, 1),
            symbol("StopTask", SymbolKind::Method, 9, 1),
            symbol("GetTasks", SymbolKind::Method, 12, 1),
            symbol("Helper", SymbolKind::Class, 20, 0),
        ];
        let plain = rows(&symbols, &HashSet::new(), false);
        assert_eq!(plain, vec![(0, 0, true), (1, 1, false), (2, 1, false), (3, 1, false), (4, 0, false)]);
        let sorted: Vec<usize> = rows(&symbols, &HashSet::new(), true).iter().map(|r| r.0).collect();
        assert_eq!(sorted, vec![4, 0, 1, 3, 2]);
        let collapsed: HashSet<String> = [key(&symbols[0])].into_iter().collect();
        assert_eq!(rows(&symbols, &collapsed, false).len(), 2);
        assert_eq!(at_caret(&symbols, 13), Some(3));
        assert_eq!(at_caret(&symbols, 4), Some(0));
        assert_eq!(at_caret(&symbols, 1), None);
    }
}
