//! The commit log (the Log page of the Git window, and the "Git Log" editor tab): the lane
//! graph, branch and tag chips, author, date, SHA; a search by message, author or SHA; the
//! details and files of the selected commit. The layout follows the width: graph and message
//! with the details underneath when narrow (the side window), every column with the details
//! at the right when wide (the window docked at the bottom, detached, or the editor tab).
//! Also the blame and file history tabs.
//!
//! Lane painting and ref grouping come from FalconGit's `src/ui/graph_view.rs`.

use super::app::App;
use super::git::{Act, date, relative_time, send};
use super::git_changes::{folder_of, name_of};
use super::git_dialogs::GitDialog;
use super::git_tabs::{GitTab, tab_path};
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::gitbridge::{self, Done, Snapshot, Spans};
use crate::core::i18n::{tr, trf};
use crate::git::ops::ResetMode;
use crate::git::{BlameLine, CommitDetails, Graph, HistoryEntry, RefKind, RefLabel};
use egui::epaint::CubicBezierShape;
use egui::{Align, Align2, Color32, CornerRadius, Layout, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui, pos2, vec2};
use git2::Oid;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Lane colours of the graph (FalconGit's palette).
const LANES: [Color32; 10] = [
    Color32::from_rgb(0x15, 0xa0, 0xbf),
    Color32::from_rgb(0x06, 0x69, 0xf7),
    Color32::from_rgb(0x8e, 0x00, 0xc2),
    Color32::from_rgb(0xc5, 0x17, 0xb6),
    Color32::from_rgb(0xd9, 0x01, 0x71),
    Color32::from_rgb(0xcd, 0x01, 0x01),
    Color32::from_rgb(0xf2, 0x5d, 0x2e),
    Color32::from_rgb(0xf2, 0xca, 0x33),
    Color32::from_rgb(0x7b, 0xd9, 0x38),
    Color32::from_rgb(0x2e, 0xce, 0x9d),
];

fn lane_color(lane: usize) -> Color32 {
    LANES[lane % LANES.len()]
}

/// The log's search, selection and the commit details read so far.
#[derive(Default)]
pub struct LogUi {
    pub search: String,
    /// Rows of the graph matching `searched`.
    pub matches: Vec<usize>,
    pub searched: String,
    pub selected: Option<Oid>,
    pub details: HashMap<Oid, CommitDetails>,
    pending: HashSet<Oid>,
    pub scroll_to: Option<usize>,
    /// Times "load more" was asked (5000 commits each).
    pub more: usize,
    /// Size of the details: height when narrow, width when wide.
    pub details_size: Option<f32>,
    /// The log is drawn in its editor tab this frame.
    pub in_tab: bool,
}

impl LogUi {
    pub fn max_commits(&self) -> usize {
        5000 * (self.more + 1)
    }
}

pub struct BlameTab {
    pub root: PathBuf,
    pub path: String,
    /// The commit whose lines are annotated (HEAD when opened).
    pub head: Option<Oid>,
    pub lines: Option<Arc<Vec<BlameLine>>>,
    pub spans: Arc<Vec<Spans>>,
    pub error: Option<String>,
}

pub struct HistoryTab {
    pub root: PathBuf,
    pub path: String,
    pub entries: Option<Arc<Vec<HistoryEntry>>>,
    pub error: Option<String>,
    pub selected: Option<usize>,
}

/// A label of the graph: a local branch and its remote counterpart share one chip.
struct Chip {
    text: String,
    kind: RefKind,
    is_head: bool,
    synced: bool,
}

fn chips(labels: &[RefLabel]) -> Vec<Chip> {
    let mut sorted: Vec<&RefLabel> = labels.iter().collect();
    sorted.sort_by_key(|l| (!l.is_head, l.kind as u8));
    let mut used = vec![false; labels.len()];
    let mut out = Vec::new();
    for l in &sorted {
        if matches!(l.kind, RefKind::LocalBranch | RefKind::Head) {
            let remote = labels.iter().position(|r| r.kind == RefKind::RemoteBranch && r.name.split_once('/').map(|x| x.1) == Some(l.name.as_str()));
            if let Some(j) = remote {
                used[j] = true;
            }
            out.push(Chip { text: l.name.clone(), kind: l.kind, is_head: l.is_head, synced: remote.is_some() });
        }
    }
    for (j, l) in labels.iter().enumerate() {
        if !matches!(l.kind, RefKind::LocalBranch | RefKind::Head) && !used[j] {
            out.push(Chip { text: l.name.clone(), kind: l.kind, is_head: false, synced: false });
        }
    }
    out
}

/// Paints the chips of a row from `x`, at most `max_width`; returns where they end.
fn paint_chips(ui: &Ui, th: &Theme, x: f32, y: f32, max_width: f32, labels: &[RefLabel]) -> f32 {
    let c = th.c;
    let items = chips(labels);
    let mut cursor = x;
    let end = x + max_width;
    for (i, chip) in items.iter().enumerate() {
        let (fill, fg, glyph) = match chip.kind {
            RefKind::LocalBranch | RefKind::Head if chip.is_head => (c.primary, c.on_primary, if chip.synced { icons::CLOUD_SYNC } else { icons::CHECK }),
            RefKind::LocalBranch | RefKind::Head => (c.secondary_container, c.on_secondary_container, if chip.synced { icons::CLOUD_SYNC } else { icons::ACCOUNT_TREE }),
            RefKind::RemoteBranch => (c.surface_container_highest, c.on_surface_variant, icons::CLOUD),
            RefKind::Tag => (c.tertiary_container, c.on_tertiary_container, icons::TAG),
            RefKind::Stash => (c.surface_container_highest, c.on_surface_variant, icons::INVENTORY_2),
        };
        let rest = items.len() - i - 1;
        let reserve = if rest > 0 { 26.0 } else { 0.0 };
        let text_w = widgets::text_width(ui, &chip.text, &widgets::label_small());
        let width = (text_w + 26.0).min(end - cursor - reserve);
        if width < 34.0 {
            // No room: "+N" for what is left.
            let more = format!("+{}", items.len() - i);
            let r = Rect::from_min_size(pos2(cursor, y - 8.0), vec2(24.0, 16.0));
            ui.painter().rect_filled(r, CornerRadius::same(8), c.surface_container_highest);
            ui.painter().text(r.center(), Align2::CENTER_CENTER, more, widgets::label_small(), c.on_surface_variant);
            return r.right() + 6.0;
        }
        let r = Rect::from_min_size(pos2(cursor, y - 9.0), vec2(width, 18.0));
        ui.painter().rect_filled(r, CornerRadius::same(5), fill);
        ui.painter().text(pos2(r.left() + 9.0, y), Align2::CENTER_CENTER, glyph, widgets::icon_font(12.0), fg);
        widgets::paint_text_clipped(ui, pos2(r.left() + 18.0, y), r.width() - 22.0, &chip.text, widgets::label_small(), fg);
        cursor = r.right() + 4.0;
    }
    cursor + 2.0
}

/// A polyline from `a` to `b`: a horizontal and a vertical part joined by a rounded corner.
fn elbow(a: Pos2, b: Pos2, horizontal_first: bool, radius: f32) -> Vec<Pos2> {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let r = radius.min(dx.abs()).min(dy.abs());
    let (sx, sy) = (dx.signum(), dy.signum());
    let center = if horizontal_first { pos2(b.x - sx * r, a.y + sy * r) } else { pos2(a.x + sx * r, b.y - sy * r) };
    let a0 = if horizontal_first { vec2(0.0, -sy) } else { vec2(-sx, 0.0) };
    let a1 = if horizontal_first { vec2(sx, 0.0) } else { vec2(0.0, sy) };
    let mut points = vec![a];
    for i in 0..=8 {
        let t = i as f32 / 8.0 * std::f32::consts::FRAC_PI_2;
        points.push(center + (a0 * t.cos() + a1 * t.sin()) * r);
    }
    points.push(b);
    points
}

/// The edges reaching row `r` from row `r - 1`, between the centres `y0` and `y1`.
fn paint_edges(painter: &egui::Painter, graph: &Graph, r: usize, y0: f32, y1: f32, lane_x: &dyn Fn(u16) -> f32, width: f32) {
    if r == 0 || r >= graph.rows.len() {
        return;
    }
    let row = &graph.rows[r];
    let prev_lane = graph.rows[r - 1].lane;
    for e in graph.edges_of(r) {
        let (p0, p1) = (pos2(lane_x(e.from), y0), pos2(lane_x(e.to), y1));
        let stroke = Stroke::new(width, lane_color(e.color as usize));
        if e.from == e.to {
            painter.line_segment([p0, p1], stroke);
            continue;
        }
        let converge = e.to == row.lane;
        let spawn = e.from == prev_lane;
        let horizontal_first = match (spawn, converge) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            (true, true) => Some(p0.x < p1.x),
            _ => None,
        };
        match horizontal_first {
            Some(h) => {
                painter.add(Shape::line(elbow(p0, p1, h, 8.0), stroke));
            }
            None => {
                let my = (p0.y + p1.y) / 2.0;
                painter.add(Shape::CubicBezier(CubicBezierShape::from_points_stroke([p0, pos2(p0.x, my), pos2(p1.x, my), p1], false, Color32::TRANSPARENT, stroke)));
            }
        }
    }
}

impl App {
    /// The details (message, files) of a commit, read off the UI thread once.
    pub(super) fn git_ensure_details(&mut self, oid: Oid) {
        if self.git.history.details.contains_key(&oid) || !self.git.history.pending.insert(oid) {
            return;
        }
        let Some(root) = self.git.root.clone() else { return };
        self.spawn(move |tx, ctx| {
            let result = gitbridge::open(&root).and_then(|repo| crate::git::diff::commit_details(&repo, oid)).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| {
                app.git.history.pending.remove(&oid);
                match result {
                    Ok(details) => {
                        if app.git.history.details.len() > 300 {
                            app.git.history.details.clear();
                        }
                        app.git.history.details.insert(oid, details);
                    }
                    Err(error) => app.git_log(trf("Cannot read commit {0}: {1}", &[&gitbridge::short(oid), &error]), true),
                }
            });
        });
    }

    /// Rows of the graph matching the search (message, author, e-mail, SHA prefix).
    pub(super) fn git_history_search(&mut self) {
        let query = self.git.history.search.trim().to_lowercase();
        self.git.history.searched = query.clone();
        self.git.history.matches.clear();
        let Some(graph) = self.git.graph.clone() else { return };
        if query.is_empty() {
            return;
        }
        for (i, c) in graph.commits.iter().enumerate() {
            if c.summary.to_lowercase().contains(&query) || c.author.to_lowercase().contains(&query) || c.email.to_lowercase().contains(&query) || c.oid.to_string().starts_with(&query) {
                self.git.history.matches.push(i);
            }
        }
    }

    pub(super) fn git_log_page(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, acts: &mut Vec<Act>) {
        let c = th.c;
        if self.git.history.search.trim().to_lowercase() != self.git.history.searched {
            self.git_history_search();
        }
        let Some(graph) = self.git.graph.clone() else {
            if snap.info.unborn {
                super::panels::empty_state(ui, th, icons::HISTORY, "No commit yet", "The history starts with the first commit.");
            } else {
                super::panels::empty_state(ui, th, icons::HOURGLASS_EMPTY, "Reading the history…", "");
                acts.push(Box::new(|app: &mut App| app.git_graph_if_needed(false)));
            }
            return;
        };
        // Search.
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let in_tab = std::mem::take(&mut self.git.history.in_tab);
            let width = ui.available_width() - if in_tab { 12.0 } else { 44.0 };
            widgets::text_field(ui, th, &mut self.git.history.search, "Search message, author or SHA", Some(icons::SEARCH), width, true);
            if !in_tab && widgets::icon_button(ui, th, icons::OPEN_IN_FULL, "Open the log in the editor").clicked() {
                acts.push(Box::new(|app: &mut App| app.git_open_log_tab()));
            }
        });
        ui.add_space(4.0);
        let full = ui.available_rect_before_wrap();
        let wide = full.width() >= 720.0;
        let selected = self.git.history.selected.filter(|o| graph.index.contains_key(o) || self.git.history.details.contains_key(o));
        let (list_rect, details_rect) = if selected.is_none() {
            (full, None)
        } else if wide {
            let width = self.git.history.details_size.unwrap_or(full.width() * 0.38).clamp(260.0, full.width() - 300.0);
            let split = full.right() - width;
            let (delta, _) = widgets::sash(ui, th, "git-log-split", Rect::from_min_max(pos2(split - 3.0, full.top()), pos2(split + 3.0, full.bottom())), true);
            if delta != 0.0 {
                self.git.history.details_size = Some((width - delta).clamp(260.0, full.width() - 300.0));
            }
            (Rect::from_min_max(full.min, pos2(split - 3.0, full.bottom())), Some(Rect::from_min_max(pos2(split + 3.0, full.top()), full.max)))
        } else {
            let height = self.git.history.details_size.unwrap_or(full.height() * 0.45).clamp(120.0, (full.height() - 120.0).max(120.0));
            let split = full.bottom() - height;
            let (delta, _) = widgets::sash(ui, th, "git-log-split", Rect::from_min_max(pos2(full.left(), split - 3.0), pos2(full.right(), split + 3.0)), false);
            if delta != 0.0 {
                self.git.history.details_size = Some((height - delta).clamp(120.0, (full.height() - 120.0).max(120.0)));
            }
            (Rect::from_min_max(full.min, pos2(full.right(), split - 3.0)), Some(Rect::from_min_max(pos2(full.left(), split + 3.0), full.max)))
        };
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(list_rect).layout(Layout::top_down(Align::Min)));
        self.git_log_list(&mut list, th, snap, &graph, wide, acts);
        if let (Some(rect), Some(oid)) = (details_rect, selected) {
            ui.painter().rect_filled(rect.shrink(2.0), CornerRadius::same(widgets::RADIUS_M), c.surface_container);
            let mut details = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)).layout(Layout::top_down(Align::Min)));
            self.git_commit_details(&mut details, th, oid, acts);
        }
        ui.allocate_rect(full, Sense::hover());
    }

    fn git_log_list(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, graph: &Arc<Graph>, wide: bool, acts: &mut Vec<Act>) {
        let c = th.c;
        let filtering = !self.git.history.searched.is_empty();
        let rows: Vec<usize> = if filtering { self.git.history.matches.clone() } else { (0..graph.commits.len()).collect() };
        if rows.is_empty() {
            super::panels::empty_state(ui, th, icons::SEARCH, "No commit matches", "The search looks in the messages, authors and SHAs of the commits read.");
            return;
        }
        let row_h = widgets::dense(26.0);
        let lane_w = if wide { 16.0 } else { 13.0 };
        let lanes = if filtering { 0 } else { graph.max_lanes.min(if wide { 24 } else { 10 }) };
        let graph_w = if filtering { 0.0 } else { 10.0 + lanes as f32 * lane_w };
        let head = snap.info.head_oid;
        let selected = self.git.history.selected;
        let total = rows.len() + usize::from(graph.truncated && !filtering);
        let mut area = egui::ScrollArea::vertical().id_salt("git-log-list").auto_shrink([false, false]);
        if let Some(target) = self.git.history.scroll_to.take() {
            area = area.vertical_scroll_offset((target as f32 * row_h - 120.0).max(0.0));
        }
        let busy = self.git.busy();
        ui.spacing_mut().item_spacing.y = 0.0;
        area.show_rows(ui, row_h, total, |ui, range| {
            let mut first_top = None;
            for (n, &r) in rows.get(range.start..range.end.min(rows.len())).unwrap_or(&[]).iter().enumerate() {
                let commit = &graph.commits[r];
                let is_selected = selected == Some(commit.oid);
                let (rect, response) = widgets::row(ui, th, ("git-log-row", commit.oid), 26.0, is_selected);
                first_top.get_or_insert((rect.top() - n as f32 * row_h, rect.left()));
                let mid = rect.center().y;
                let left = rect.left() + 4.0;
                let lane_x = |lane: u16| left + 8.0 + lane.min(lanes.max(1) as u16 - 1) as f32 * lane_w;
                let stash = graph.stash_oids.contains(&commit.oid);
                // Node.
                if !filtering {
                    let row = &graph.rows[r];
                    let p = pos2(lane_x(row.lane), mid);
                    let color = lane_color(row.lane as usize);
                    let bg = if is_selected { c.secondary_container } else { c.surface_container_low };
                    if stash {
                        let r = Rect::from_center_size(p, vec2(10.0, 10.0));
                        ui.painter().rect_filled(r, CornerRadius::same(2), bg);
                        ui.painter().rect_stroke(r, CornerRadius::same(2), Stroke::new(1.8, color), StrokeKind::Middle);
                    } else if commit.parents.len() > 1 {
                        ui.painter().circle_filled(p, 4.5, color);
                        ui.painter().circle_filled(p, 1.8, bg);
                    } else {
                        ui.painter().circle_filled(p, 5.0, color);
                    }
                    if head == Some(commit.oid) {
                        ui.painter().circle_stroke(p, 7.5, Stroke::new(1.6, color));
                    }
                }
                let mut x = left + graph_w;
                let mut right = rect.right() - 10.0;
                // Columns of the wide layout, from the right: SHA, date, author.
                let when = relative_time(commit.time);
                if wide {
                    let sha = gitbridge::short(commit.oid);
                    ui.painter().text(pos2(right, mid), Align2::RIGHT_CENTER, &sha, widgets::mono(11.5), c.outline);
                    right -= 72.0;
                    widgets::paint_text_clipped(ui, pos2(right - 96.0, mid), 96.0, &when, widgets::small(), c.on_surface_variant);
                    right -= 104.0;
                    widgets::paint_text_clipped(ui, pos2(right - 130.0, mid), 128.0, &commit.author, widgets::small(), c.on_surface_variant);
                    right -= 138.0;
                } else {
                    let w = widgets::text_width(ui, &when, &widgets::small());
                    if rect.width() > 260.0 {
                        ui.painter().text(pos2(right, mid), Align2::RIGHT_CENTER, &when, widgets::small(), c.outline);
                        right -= w + 8.0;
                    }
                }
                if let Some(labels) = graph.refs.get(&commit.oid).filter(|l| !l.is_empty()) {
                    let max = ((right - x) * 0.6).min(260.0);
                    x = paint_chips(ui, th, x, mid, max, labels);
                }
                let fg = if stash { c.on_surface_variant } else if is_selected { c.on_secondary_container } else { c.on_surface };
                widgets::paint_text_clipped(ui, pos2(x, mid), right - x, &commit.summary, widgets::body(), fg);
                let tip = format!("{}\n{} <{}>\n{} · {}", commit.summary, commit.author, commit.email, date(commit.time), gitbridge::short(commit.oid));
                let response = response.on_hover_text(tip);
                if response.clicked() {
                    let oid = commit.oid;
                    acts.push(Box::new(move |app: &mut App| {
                        app.git.history.selected = Some(oid);
                        app.git_ensure_details(oid);
                    }));
                }
                let (oid, summary) = (commit.oid, commit.summary.clone());
                response.context_menu(|ui| {
                    ui.set_min_width(250.0);
                    self.git_commit_menu(ui, th, snap, oid, &summary, stash, busy, acts);
                });
            }
            // Edges between the rows shown (and the ones just outside).
            if let (false, Some((top, row_left))) = (filtering, first_top) {
                let left = row_left + 4.0;
                let lane_x = |lane: u16| left + 8.0 + lane.min(lanes.max(1) as u16 - 1) as f32 * lane_w;
                let clip = Rect::from_min_max(pos2(left, ui.clip_rect().top()), pos2(left + graph_w, ui.clip_rect().bottom()));
                let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
                let y = |r: usize| top + (r as f32 - range.start as f32) * row_h + row_h / 2.0;
                let last = (range.end + 1).min(graph.rows.len());
                for r in range.start.max(1)..last {
                    paint_edges(&painter, graph, r, y(r - 1), y(r), &lane_x, 1.8);
                }
            }
            // More history.
            if range.end > rows.len() {
                let (rect, response) = widgets::row(ui, th, "git-log-more", 26.0, false);
                widgets::paint_text_clipped(ui, pos2(rect.left() + 16.0, rect.center().y), rect.width() - 24.0, tr("Load more commits…"), widgets::label(), c.primary);
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    acts.push(Box::new(|app: &mut App| {
                        app.git.history.more += 1;
                        app.git_graph_if_needed(true);
                    }));
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn git_commit_menu(&mut self, ui: &mut Ui, th: &Theme, snap: &Arc<Snapshot>, oid: Oid, summary: &str, stash: bool, busy: bool, acts: &mut Vec<Act>) {
        let short = gitbridge::short(oid);
        let current = snap.branch_label();
        let is_head = snap.info.head_oid == Some(oid);
        if !stash {
            if widgets::menu_item(ui, th, icons::CHECK, "Checkout (detached)", "", !busy && !is_head) {
                let short = short.clone();
                acts.push(Box::new(move |app: &mut App| app.git_checkout_detached(oid, &short)));
            }
            if widgets::menu_item(ui, th, icons::ADD, "New branch here…", "", true) {
                let short = short.clone();
                acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::new_branch(Some(oid), &short))));
            }
            if widgets::menu_item(ui, th, icons::TAG, "Create tag here…", "", true) {
                acts.push(Box::new(move |app: &mut App| app.git.dialog = Some(GitDialog::NewTag { at: oid, name: String::new(), message: String::new(), push: false })));
            }
            ui.separator();
            if widgets::menu_item(ui, th, icons::FILE_COPY, &trf("Cherry-pick into {0}", &[&current]), "", !busy && !is_head && snap.info.head_branch.is_some()) {
                acts.push(Box::new(move |app: &mut App| {
                    app.git_op(trf("Cherry-pick {0}", &[&short]), move |repo, _| Ok(gitbridge::outcome(crate::git::ops::cherry_pick(repo, oid, None, true)?, &format!("Cherry-pick {short}"))));
                }));
            }
            let short = gitbridge::short(oid);
            if widgets::menu_item(ui, th, icons::UNDO, "Revert (a new commit undoing it)", "", !busy && snap.info.head_branch.is_some()) {
                let short = short.clone();
                acts.push(Box::new(move |app: &mut App| {
                    app.git_op(trf("Revert {0}", &[&short]), move |repo, _| Ok(gitbridge::outcome(crate::git::ops::revert(repo, oid, None, true)?, &format!("Revert {short}"))));
                }));
            }
            if !is_head {
                let reset_icon = egui::RichText::new(icons::RESTART_ALT).font(widgets::icon_font(17.0)).color(th.c.on_surface_variant);
                ui.menu_button((reset_icon, egui::RichText::new(trf("Reset {0} to here", &[&current])).font(widgets::body())), |ui| {
                    ui.set_min_width(300.0);
                    for (mode, text) in [
                        (ResetMode::Soft, "Soft: keep every change, staged"),
                        (ResetMode::Mixed, "Mixed: keep the changes in the files, unstaged"),
                        (ResetMode::Hard, "Hard: discard every change…"),
                    ] {
                        if widgets::menu_item(ui, th, icons::RESTART_ALT, text, "", !busy) {
                            let (short, current) = (short.clone(), current.clone());
                            acts.push(Box::new(move |app: &mut App| app.git_reset(oid, mode, &short, &current)));
                        }
                    }
                });
            }
            ui.separator();
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy SHA", "", true) {
            ui.ctx().copy_text(oid.to_string());
        }
        if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy message", "", true) {
            ui.ctx().copy_text(summary.to_string());
        }
    }

    pub(super) fn git_reset(&mut self, oid: Oid, mode: ResetMode, short: &str, current: &str) {
        let label = trf("Reset {0} to {1}", &[current, short]);
        let run = move |app: &mut App| {
            app.git_op(label, move |repo, _| {
                crate::git::ops::reset(repo, oid, mode)?;
                Ok(Done::msg(trf("Reset to {0} ({1})", &[&gitbridge::short(oid), &format!("{mode:?}")])))
            });
        };
        if mode == ResetMode::Hard {
            let text = trf("{0} moves to {1} and every uncommitted change is lost (staged and unstaged). Commits after {1} stay reachable from the reflog for a while.", &[current, short]);
            self.git.dialog = Some(GitDialog::confirm("Hard reset?", &text, "Reset", run));
        } else {
            run(self);
        }
    }

    fn git_commit_details(&mut self, ui: &mut Ui, th: &Theme, oid: Oid, acts: &mut Vec<Act>) {
        let c = th.c;
        let Some(details) = self.git.history.details.get(&oid).cloned() else {
            acts.push(Box::new(move |app: &mut App| app.git_ensure_details(oid)));
            widgets::text(ui, "Reading the commit…", widgets::small(), c.outline);
            return;
        };
        egui::ScrollArea::vertical().id_salt("git-commit-details").auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.horizontal(|ui| {
                ui.add(egui::Label::new(egui::RichText::new(&details.summary).font(widgets::title()).color(c.on_surface)).wrap());
                ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                    if widgets::icon_button(ui, th, icons::CLOSE, "Close the details").clicked() {
                        acts.push(Box::new(|app: &mut App| app.git.history.selected = None));
                    }
                });
            });
            if !details.body.is_empty() {
                ui.add(egui::Label::new(egui::RichText::new(&details.body).font(widgets::body()).color(c.on_surface_variant)).wrap());
            }
            ui.add_space(4.0);
            let line = |ui: &mut Ui, label: &str, value: String| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(70.0, 16.0), Sense::hover());
                    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, tr(label), widgets::small(), c.outline);
                    ui.add(egui::Label::new(egui::RichText::new(value).font(widgets::small()).color(c.on_surface)).wrap());
                });
            };
            line(ui, "Author", format!("{} <{}>", details.author, details.author_email));
            line(ui, "Date", date(details.author_time));
            if details.committer != details.author || details.committer_email != details.author_email {
                line(ui, "Committer", format!("{} <{}>", details.committer, details.committer_email));
            }
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(vec2(70.0, 16.0), Sense::hover());
                ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, "SHA", widgets::small(), c.outline);
                let full = oid.to_string();
                let width = (ui.available_width() - 30.0).max(40.0);
                let (rect, _) = ui.allocate_exact_size(vec2(width.min(widgets::text_width(ui, &full, &widgets::mono(11.0)) + 2.0), 16.0), Sense::hover());
                widgets::paint_text_clipped(ui, rect.left_center(), rect.width(), &full, widgets::mono(11.0), c.on_surface);
                if widgets::icon_button_colored(ui, th, icons::CONTENT_COPY, "Copy the SHA", c.on_surface_variant, 22.0).clicked() {
                    ui.ctx().copy_text(full.clone());
                }
            });
            if !details.parents.is_empty() {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(70.0, 16.0), Sense::hover());
                    ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, tr(if details.parents.len() > 1 { "Parents" } else { "Parent" }), widgets::small(), c.outline);
                    for parent in &details.parents {
                        let p = *parent;
                        if ui.add(egui::Button::new(egui::RichText::new(gitbridge::short(p)).font(widgets::mono(11.0)).color(c.primary)).frame(false)).on_hover_text(tr("Select this commit")).clicked() {
                            acts.push(Box::new(move |app: &mut App| app.git_select_commit(p)));
                        }
                    }
                });
            }
            ui.add_space(6.0);
            widgets::text(ui, trf("{0} FILE(S) CHANGED", &[&details.files.len().to_string()]), widgets::label_small(), c.on_surface_variant);
            for file in &details.files {
                let (rect, response) = widgets::row(ui, th, ("git-commit-file", oid, &file.path), 24.0, false);
                let mid = rect.center().y;
                let full = self.git.root.clone().unwrap_or_default().join(&file.path);
                super::fileicons::paint(ui.painter(), pos2(rect.left() + 16.0, mid), 14.0, &full, false);
                let mut right = rect.right() - 8.0;
                ui.painter().text(pos2(right - 4.0, mid), Align2::CENTER_CENTER, file.kind.letter(), widgets::label(), super::git::kind_color(th, file.kind));
                right -= 16.0;
                if file.additions + file.deletions > 0 {
                    let stats = format!("+{} −{}", file.additions, file.deletions);
                    let w = widgets::text_width(ui, &stats, &widgets::small());
                    ui.painter().text(pos2(right, mid), Align2::RIGHT_CENTER, &stats, widgets::small(), c.outline);
                    right -= w + 8.0;
                }
                let x = rect.left() + 30.0;
                let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - x, name_of(&file.path), widgets::body(), c.on_surface);
                if x + used + 8.0 < right {
                    widgets::paint_text_clipped(ui, pos2(x + used + 6.0, mid), right - x - used - 6.0, folder_of(&file.path), widgets::small(), c.outline);
                }
                if response.on_hover_text(&file.path).clicked() {
                    let (summary, file) = (details.summary.clone(), file.clone());
                    acts.push(Box::new(move |app: &mut App| app.git_open_commit_file(oid, &summary, &file)));
                }
            }
        });
    }

    /// Selects a commit of the log (and scrolls to it).
    pub(super) fn git_select_commit(&mut self, oid: Oid) {
        self.git.history.selected = Some(oid);
        self.git.history.search.clear();
        self.git.history.matches.clear();
        self.git.history.searched.clear();
        if let Some(row) = self.git.graph.as_ref().and_then(|g| g.index.get(&oid).copied()) {
            self.git.history.scroll_to = Some(row);
        }
        self.git_ensure_details(oid);
    }

    // ------------------------------------------------------------------ file history

    pub(super) fn git_open_file_history(&mut self, relative: &str) {
        let Some(root) = self.git.root.clone() else { return };
        let path = tab_path(&root, "history", relative);
        let tab = HistoryTab { root: root.clone(), path: relative.to_string(), entries: None, error: None, selected: None };
        self.git_open_tab(path.clone(), trf("{0} (history)", &[name_of(relative)]), GitTab::History(Box::new(tab)));
        let file = relative.to_string();
        self.spawn(move |tx, ctx| {
            let result = gitbridge::open(&root).and_then(|repo| crate::git::history::file_history(&repo, &file, 2000)).map_err(|e| format!("{e:#}"));
            send(tx, ctx, move |app| {
                if let Some(GitTab::History(tab)) = app.git.tabs.get_mut(&path) {
                    match result {
                        Ok(entries) => tab.entries = Some(Arc::new(entries)),
                        Err(error) => tab.error = Some(gitbridge::friendly_error(&error)),
                    }
                }
            });
        });
    }

    pub(super) fn git_history_view(&mut self, ui: &mut Ui, th: &Theme, tab: &mut HistoryTab, acts: &mut Vec<Act>) {
        let c = th.c;
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 8, top: 6, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::HISTORY, 16.0, c.on_surface_variant);
                widgets::text(ui, trf("History of {0}", &[&tab.path]), widgets::label(), c.on_surface);
                if let Some(entries) = &tab.entries {
                    widgets::text(ui, trf("{0} commit(s)", &[&entries.len().to_string()]), widgets::small(), c.outline);
                }
                widgets::text(ui, "Click a commit to see what it changed in the file", widgets::small(), c.outline);
            });
        });
        widgets::divider(ui, th);
        let Some(entries) = tab.entries.clone() else {
            match &tab.error {
                Some(error) => super::panels::empty_state(ui, th, icons::ERROR, "No history", error),
                None => super::panels::empty_state(ui, th, icons::HOURGLASS_EMPTY, "Reading the history…", ""),
            }
            return;
        };
        if entries.is_empty() {
            return super::panels::empty_state(ui, th, icons::HISTORY, "No commit", "This file is not in any commit of the current branch.");
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::vertical().id_salt(("git-file-history", &tab.path)).auto_shrink([false, false]).show_rows(ui, widgets::dense(28.0), entries.len(), |ui, range| {
            for i in range {
                let entry = &entries[i];
                let (rect, response) = widgets::row(ui, th, ("git-history-row", i), 28.0, tab.selected == Some(i));
                let mid = rect.center().y;
                let mut x = rect.left() + 14.0;
                ui.painter().text(pos2(x, mid), Align2::LEFT_CENTER, gitbridge::short(entry.oid), widgets::mono(11.5), c.primary);
                x += 72.0;
                let right = rect.right() - 12.0;
                let meta = format!("{} · {}", entry.author, relative_time(entry.time));
                let meta_w = widgets::text_width(ui, &meta, &widgets::small()).min(260.0);
                ui.painter().text(pos2(right, mid), Align2::RIGHT_CENTER, &meta, widgets::small(), c.on_surface_variant);
                let used = widgets::paint_text_clipped(ui, pos2(x, mid), right - meta_w - 16.0 - x, &entry.summary, widgets::body(), c.on_surface);
                if entry.path != tab.path && x + used + 12.0 < right - meta_w - 16.0 {
                    widgets::paint_text_clipped(ui, pos2(x + used + 10.0, mid), right - meta_w - 26.0 - x - used, &format!("({})", entry.path), widgets::small(), c.outline);
                }
                let response = response.on_hover_text(format!("{}\n{} · {}", entry.summary, entry.author, date(entry.time)));
                if response.clicked() {
                    tab.selected = Some(i);
                    let (oid, summary, path) = (entry.oid, entry.summary.clone(), entry.path.clone());
                    acts.push(Box::new(move |app: &mut App| {
                        let file = crate::git::FileChange { path, old_path: None, kind: crate::git::ChangeKind::Modified, additions: 0, deletions: 0 };
                        app.git_open_commit_file(oid, &summary, &file);
                    }));
                }
                let oid = entry.oid;
                response.context_menu(|ui| {
                    if widgets::menu_item(ui, th, icons::HISTORY, "Show in the log", "", true) {
                        acts.push(Box::new(move |app: &mut App| {
                            app.git_open_log_tab();
                            app.git_select_commit(oid);
                        }));
                    }
                    if widgets::menu_item(ui, th, icons::CONTENT_COPY, "Copy SHA", "", true) {
                        ui.ctx().copy_text(oid.to_string());
                    }
                });
            }
        });
    }

    // ------------------------------------------------------------------ blame

    pub(super) fn git_open_blame(&mut self, file: &Path) {
        let Some(root) = self.git.root.clone() else { return self.error("This file is not in a Git repository.") };
        let Some(relative) = gitbridge::relative_to(&root, file) else { return self.error("This file is not in the solution's repository.") };
        let path = tab_path(&root, "blame", &relative);
        // The lines of the last commit, so that each one has its commit (edits are not blamed).
        let head = self.git.snap.as_ref().and_then(|s| s.info.head_oid);
        let tab = BlameTab { root: root.clone(), path: relative.clone(), head, lines: None, spans: Arc::new(Vec::new()), error: None };
        self.git_open_tab(path.clone(), trf("{0} (blame)", &[name_of(&relative)]), GitTab::Blame(Box::new(tab)));
        self.spawn(move |tx, ctx| {
            let result = gitbridge::open(&root).and_then(|repo| crate::git::history::blame(&repo, &relative, head)).map_err(|e| format!("{e:#}"));
            let spans = match &result {
                Ok(lines) => {
                    let text: String = lines.iter().map(|l| format!("{}\n", l.content)).collect();
                    gitbridge::line_spans(crate::core::syntax::Language::from_path(Path::new(&relative)), &text)
                }
                Err(_) => Vec::new(),
            };
            send(tx, ctx, move |app| {
                if let Some(GitTab::Blame(tab)) = app.git.tabs.get_mut(&path) {
                    match result {
                        Ok(lines) => {
                            tab.lines = Some(Arc::new(lines));
                            tab.spans = Arc::new(spans);
                        }
                        Err(error) => {
                            let plain = if error.contains("does not exist in the given tree") || error.contains("not found") { tr("This file is not committed yet: there is nothing to annotate.").to_string() } else { gitbridge::friendly_error(&error) };
                            tab.error = Some(plain);
                        }
                    }
                }
            });
        });
    }

    pub(super) fn git_blame_view(&mut self, ui: &mut Ui, th: &Theme, tab: &mut BlameTab, acts: &mut Vec<Act>) {
        let c = th.c;
        egui::Frame::NONE.inner_margin(egui::Margin { left: 12, right: 8, top: 6, bottom: 6 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                widgets::icon(ui, icons::PERSON, 16.0, c.on_surface_variant);
                let title = match tab.head {
                    Some(h) => trf("Blame of {0} as of {1}", &[&tab.path, &gitbridge::short(h)]),
                    None => trf("Blame of {0}", &[&tab.path]),
                };
                widgets::text(ui, title, widgets::label(), c.on_surface);
                widgets::text(ui, "Click an annotation to see that commit's change", widgets::small(), c.outline);
            });
        });
        widgets::divider(ui, th);
        let Some(lines) = tab.lines.clone() else {
            match &tab.error {
                Some(error) => super::panels::empty_state(ui, th, icons::INFO, "No blame", error),
                None => super::panels::empty_state(ui, th, icons::HOURGLASS_EMPTY, "Reading the blame…", ""),
            }
            return;
        };
        let font = widgets::mono(th.editor_font_size);
        let (row_h, char_w) = ui.ctx().fonts_mut(|f| (f.row_height(&font).ceil() + widgets::code_line_gap() + 2.0, f.glyph_width(&font, 'm')));
        let newest = lines.iter().map(|l| l.time).max().unwrap_or(0);
        let oldest = lines.iter().map(|l| l.time).filter(|t| *t > 0).min().unwrap_or(0);
        let annotation_w = 250.0;
        let number_w = lines.len().to_string().len().max(3) as f32 * char_w + 12.0;
        let widest = lines.iter().map(|l| l.content.chars().count()).max().unwrap_or(0) as f32 * char_w;
        let spans = tab.spans.clone();
        ui.spacing_mut().item_spacing.y = 0.0;
        egui::ScrollArea::both().id_salt(("git-blame", &tab.path)).auto_shrink([false, false]).show_rows(ui, row_h, lines.len(), |ui, range| {
            for i in range {
                let line = &lines[i];
                let width = ui.available_width().max(annotation_w + number_w + widest + 40.0);
                let (rect, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
                let mid = rect.center().y;
                // Annotation: newer commits in a stronger colour.
                let age = if newest > oldest { (line.time - oldest) as f32 / (newest - oldest) as f32 } else { 1.0 };
                let band = Rect::from_min_size(rect.min, vec2(annotation_w, row_h));
                ui.painter().rect_filled(band, CornerRadius::ZERO, c.surface_container_low);
                ui.painter().rect_filled(Rect::from_min_size(band.min, vec2(3.0, row_h)), CornerRadius::ZERO, Theme::alpha(c.primary, 0.15 + 0.85 * age));
                if line.first_in_hunk {
                    let response = ui.interact(band, ui.scope_id().with(("blame-hunk", i)), Sense::click());
                    let text = if line.oid.is_zero() { tr("Not committed").to_string() } else { format!("{}  {}", date(line.time).get(..10).unwrap_or_default(), line.author) };
                    widgets::paint_text_clipped(ui, pos2(band.left() + 10.0, mid), annotation_w - 70.0, &text, widgets::small(), if response.hovered() { c.primary } else { c.on_surface_variant });
                    if !line.oid.is_zero() {
                        ui.painter().text(pos2(band.right() - 8.0, mid), Align2::RIGHT_CENTER, gitbridge::short(line.oid), widgets::mono(11.0), c.outline);
                        let response = response.on_hover_text(format!("{}\n{} · {}\n{}", line.summary, line.author, date(line.time), line.oid)).on_hover_cursor(egui::CursorIcon::PointingHand);
                        if response.clicked() {
                            let (oid, summary, path) = (line.oid, line.summary.clone(), tab.path.clone());
                            acts.push(Box::new(move |app: &mut App| {
                                let file = crate::git::FileChange { path, old_path: None, kind: crate::git::ChangeKind::Modified, additions: 0, deletions: 0 };
                                app.git_open_commit_file(oid, &summary, &file);
                            }));
                        }
                    }
                    ui.painter().hline(band.x_range(), rect.top(), Stroke::new(1.0, c.outline_variant));
                }
                ui.painter().text(pos2(band.right() + number_w - 4.0, mid), Align2::RIGHT_CENTER, line.line_no.to_string(), widgets::mono(th.editor_font_size - 1.5), c.outline);
                let row_spans = spans.get(i).map(Vec::as_slice).unwrap_or(&[]);
                let job = blame_job(&line.content, row_spans, th, &font);
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                ui.painter().galley(pos2(band.right() + number_w + 10.0, mid - galley.size().y / 2.0), galley, c.on_surface);
            }
        });
    }
}

fn blame_job(text: &str, spans: &[(std::ops::Range<usize>, crate::core::syntax::Token)], th: &Theme, font: &egui::FontId) -> egui::text::LayoutJob {
    let text = text.strip_suffix('\r').unwrap_or(text);
    let mut job = egui::text::LayoutJob::default();
    let mut at = 0;
    for (range, token) in spans {
        if range.start < at || range.end > text.len() || !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
            continue;
        }
        if range.start > at {
            job.append(&text[at..range.start].replace('\t', "    "), 0.0, egui::text::TextFormat::simple(font.clone(), th.c.on_surface));
        }
        job.append(&text[range.clone()].replace('\t', "    "), 0.0, egui::text::TextFormat::simple(font.clone(), th.syntax(*token)));
        at = range.end;
    }
    if at < text.len() {
        job.append(&text[at..].replace('\t', "    "), 0.0, egui::text::TextFormat::simple(font.clone(), th.c.on_surface));
    }
    job
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label(name: &str, kind: RefKind, is_head: bool) -> RefLabel {
        RefLabel { name: name.into(), full: String::new(), kind, is_head }
    }

    #[test]
    fn local_and_remote_branch_share_a_chip() {
        let labels = vec![label("origin/main", RefKind::RemoteBranch, false), label("v1.0", RefKind::Tag, false), label("main", RefKind::LocalBranch, true)];
        let items = chips(&labels);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].text, "main");
        assert!(items[0].synced && items[0].is_head);
        assert_eq!(items[1].text, "v1.0");
    }
}
