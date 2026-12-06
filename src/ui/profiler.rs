//! The "Profiler" tool window, for .NET processes, on Microsoft's diagnostic tools: pick a
//! running process (or profile the startup project), then Counters (live charts of CPU, GC
//! heap, allocations, working set, requests, exceptions, thread pool), CPU (sampling: hot spots,
//! call tree, flame graph, thread stacks), Memory (heap snapshot by type) and Snapshots (saved
//! under the IDE home, re-openable). Missing tools are installed on demand.

use super::app::{App, Tool};
use super::httpclient::send;
use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::i18n::{tr, trf};
use crate::core::processes::ProcessInfo;
use crate::core::profiler::{self, CallNode, CpuProfile, DiagTool, HeapReport, Metric, Sample, Snapshot, SnapshotKind};
use egui::{Align, Align2, Color32, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum ProfilerTab {
    #[default]
    Counters,
    Cpu,
    Memory,
    Snapshots,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum CpuView {
    #[default]
    HotSpots,
    CallTree,
    Flame,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum HeapSort {
    #[default]
    Size,
    Count,
    Name,
}

pub struct ProfilerView {
    processes: Vec<ProcessInfo>,
    listing: bool,
    listed_at: Option<Instant>,
    pub pid: Option<u32>,
    process_name: String,
    pub tab: ProfilerTab,
    installing: HashSet<DiagTool>,
    /// Counters being collected (set to stop), and what came.
    counters_stop: Option<Arc<AtomicBool>>,
    samples: Vec<Sample>,
    /// Where the samples come from: a live process or a saved file.
    samples_source: String,
    counters_error: Option<String>,
    /// CPU recording: its length, when it started, its stop flag.
    seconds: u32,
    recording: Option<(Instant, Arc<AtomicBool>)>,
    cpu: Option<Arc<CpuProfile>>,
    cpu_file: Option<PathBuf>,
    pub cpu_only: bool,
    cpu_view: CpuView,
    cpu_filter: String,
    /// Call tree paths (frame indices) the user opened or closed.
    cpu_toggled: HashSet<Vec<usize>>,
    cpu_error: Option<String>,
    stacks: Option<String>,
    heap: Option<Arc<HeapReport>>,
    heap_busy: bool,
    heap_sort: HeapSort,
    heap_filter: String,
    heap_error: Option<String>,
    /// "Profile startup project": the project whose process is awaited, since when.
    waiting_for: Option<(String, Instant)>,
    snapshots: Option<Vec<Snapshot>>,
}

impl Default for ProfilerView {
    fn default() -> Self {
        Self {
            processes: Vec::new(),
            listing: false,
            listed_at: None,
            pid: None,
            process_name: String::new(),
            tab: ProfilerTab::default(),
            installing: HashSet::new(),
            counters_stop: None,
            samples: Vec::new(),
            samples_source: String::new(),
            counters_error: None,
            seconds: 10,
            recording: None,
            cpu: None,
            cpu_file: None,
            cpu_only: true,
            cpu_view: CpuView::default(),
            cpu_filter: String::new(),
            cpu_toggled: HashSet::new(),
            cpu_error: None,
            stacks: None,
            heap: None,
            heap_busy: false,
            heap_sort: HeapSort::default(),
            heap_filter: String::new(),
            heap_error: None,
            waiting_for: None,
            snapshots: None,
        }
    }
}

/// Samples kept for the charts (10 minutes at one per second).
const SAMPLES: usize = 600;

fn metric_color(th: &Theme, metric: Metric) -> Color32 {
    match metric {
        Metric::Cpu => th.c.primary,
        Metric::Heap | Metric::WorkingSet => th.c.tertiary,
        Metric::Allocations => th.c.warning,
        Metric::Exceptions => th.c.error,
        Metric::Requests => th.c.success,
        Metric::Threads | Metric::Queue => th.c.secondary,
    }
}

fn format_value(value: f64) -> String {
    if value >= 100.0 {
        format!("{value:.0}")
    } else if value >= 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.2}")
    }
}

fn format_ms(ms: f64) -> String {
    if ms >= 1000.0 { format!("{:.2} s", ms / 1000.0) } else { format!("{ms:.0} ms") }
}

/// Processes worth profiling: .NET ones, without the IDE's own tools.
fn profilable(process: &ProcessInfo) -> bool {
    let command = process.command.to_lowercase();
    process.dotnet && !["dotnet-counters", "dotnet-trace", "dotnet-gcdump", "dotnet-stack", "msbuild.dll", "vbcscompiler", "roslyn-language-server", "netcoredbg", "testhost"].iter().any(|t| command.contains(t)) && !command.contains(" run ") && !command.ends_with(" run")
}

impl App {
    fn profiler_snapshots_dir(&self) -> PathBuf {
        let key = self.solution.as_ref().map(|s| s.path.to_string_lossy().to_string()).unwrap_or_else(|| "no-solution".into());
        profiler::snapshots_dir(&self.paths, &key)
    }

    fn list_profilable(&mut self) {
        if self.profiler.listing {
            return;
        }
        self.profiler.listing = true;
        self.spawn(move |tx, ctx| {
            let list: Vec<ProcessInfo> = crate::core::processes::list().into_iter().filter(profilable).collect();
            send(tx, ctx, move |app| {
                app.profiler.listing = false;
                app.profiler.listed_at = Some(Instant::now());
                app.profiler.processes = list;
                app.profiler_find_awaited();
            });
        });
    }

    /// The startup project's process, once it is there.
    fn profiler_find_awaited(&mut self) {
        let Some((name, since)) = self.profiler.waiting_for.clone() else { return };
        let needle_dll = format!("{}.dll", name.to_lowercase());
        let needle_exe = format!("/{}", name.to_lowercase());
        let found = self.profiler.processes.iter().find(|p| {
            let command = p.command.to_lowercase().replace('\\', "/");
            command.contains(&needle_dll) || command.split_whitespace().next().is_some_and(|program| program.ends_with(&needle_exe) || program.ends_with(&format!("{needle_exe}.exe")))
        });
        match found {
            Some(process) => {
                let (pid, process_name) = (process.pid, process.name.clone());
                self.profiler.waiting_for = None;
                self.profiler_select(pid, process_name);
                self.show_tool(Tool::Profiler);
                self.toast(trf("Profiling {0} (process {1}): start the counters or a CPU recording.", &[&name, &pid.to_string()]), None);
            }
            None if since.elapsed().as_secs() > 90 => {
                self.profiler.waiting_for = None;
                self.toast(trf("The process of {0} did not show up: pick it in the Profiler when it runs.", &[&name]), None);
            }
            None => {}
        }
    }

    fn profiler_select(&mut self, pid: u32, name: String) {
        if self.profiler.pid != Some(pid) {
            self.stop_counters();
        }
        self.profiler.pid = Some(pid);
        self.profiler.process_name = name;
    }

    /// Each frame: while the startup project's process is awaited, the process list is read
    /// again every second (the Profiler window may be hidden behind the Run window).
    pub(super) fn profiler_tick(&mut self) {
        if self.profiler.waiting_for.is_none() {
            return;
        }
        if self.profiler.listed_at.is_none_or(|at| at.elapsed().as_secs() >= 1) {
            self.list_profilable();
        }
        self.ctx.request_repaint_after_secs(1.0);
    }

    /// "Profile startup project": the selected run configuration runs, its process is selected.
    fn profile_startup_project(&mut self) {
        let Some(config) = self.run_config() else {
            self.toast("No runnable project in this solution.", None);
            return;
        };
        let name = config.project.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        if self.run_cancel.is_none() {
            self.run();
        }
        self.profiler.waiting_for = Some((name, Instant::now()));
    }

    fn install_diag_tool(&mut self, tool: DiagTool) {
        if !self.profiler.installing.insert(tool) {
            return;
        }
        let (env, paths) = (self.env.clone(), self.paths.clone());
        self.spawn(move |tx, ctx| {
            let result = profiler::install(&env, &paths, tool);
            send(tx, ctx, move |app| {
                app.profiler.installing.remove(&tool);
                match result {
                    Ok(_) => app.toast(trf("{0} installed in workspace/tools.", &[tool.package()]), None),
                    Err(error) => app.error(error),
                }
            });
        });
    }

    /// The tool, or a card that offers to install it.
    fn diag_tool_or_card(&mut self, ui: &mut Ui, th: &Theme, tool: DiagTool) -> Option<PathBuf> {
        if let Some(exe) = profiler::executable(&self.paths, tool) {
            return Some(exe);
        }
        let c = th.c;
        let busy = self.profiler.installing.contains(&tool);
        let mut install = false;
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(10.0);
            widgets::card(ui, c.surface_container_highest, |ui| {
                ui.set_width((ui.available_width() - 10.0).min(620.0));
                ui.horizontal(|ui| {
                    widgets::icon(ui, icons::DOWNLOAD, 20.0, c.primary);
                    ui.vertical(|ui| {
                        widgets::text(ui, trf("{0} is not installed", &[tool.package()]), widgets::label(), c.on_surface);
                        ui.add(egui::Label::new(egui::RichText::new(trf("{0} Microsoft's tool (MIT), installed from NuGet into workspace/tools with dotnet tool install.", &[tr(tool.description())])).font(widgets::small()).color(c.on_surface_variant)).wrap());
                    });
                });
                ui.horizontal(|ui| {
                    if busy {
                        ui.spinner();
                        widgets::text(ui, "Installing…", widgets::small(), c.primary);
                    } else if widgets::button(ui, th, widgets::Btn::Tonal, Some(icons::DOWNLOAD), "Install").clicked() {
                        install = true;
                    }
                });
            });
        });
        if install {
            self.install_diag_tool(tool);
        }
        None
    }

    // -------------------------------------------------------------------------- counters

    fn start_counters(&mut self, exe: PathBuf) {
        let Some(pid) = self.profiler.pid else { return };
        self.stop_counters();
        let stop = Arc::new(AtomicBool::new(false));
        self.profiler.counters_stop = Some(stop.clone());
        self.profiler.samples.clear();
        self.profiler.counters_error = None;
        self.profiler.samples_source = format!("{} ({pid})", self.profiler.process_name);
        let dir = self.profiler_snapshots_dir();
        let _ = std::fs::create_dir_all(&dir);
        let output = PathBuf::from(format!("{}.csv", profiler::snapshot_stem(&dir, &self.profiler.process_name, "counters").display()));
        let env = self.env.clone();
        self.profiler.snapshots = None;
        self.spawn(move |tx, ctx| {
            let (sample_tx, sample_ctx) = (tx.clone(), ctx.clone());
            let (error_tx, error_ctx) = (tx.clone(), ctx.clone());
            let result = profiler::monitor_counters(
                &env,
                &exe,
                pid,
                &output,
                &stop,
                &move |sample| {
                    send(&sample_tx, &sample_ctx, move |app| {
                        app.profiler.samples.push(sample);
                        let excess = app.profiler.samples.len().saturating_sub(SAMPLES);
                        app.profiler.samples.drain(..excess);
                    })
                },
                &move |error| send(&error_tx, &error_ctx, move |app| app.profiler.counters_error = Some(error)),
            );
            send(tx, ctx, move |app| {
                app.profiler.counters_stop = None;
                app.profiler.snapshots = None;
                if let Err(error) = result {
                    app.profiler.counters_error = Some(error);
                }
            });
        });
    }

    fn stop_counters(&mut self) {
        if let Some(stop) = &self.profiler.counters_stop {
            stop.store(true, Ordering::Relaxed);
        }
    }

    fn counters_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let Some(exe) = self.diag_tool_or_card(ui, th, DiagTool::Counters) else { return };
        let running = self.profiler.counters_stop.is_some();
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if running {
                if widgets::button(ui, th, widgets::Btn::Danger, Some(icons::STOP), "Stop").clicked() {
                    self.stop_counters();
                }
                ui.spinner();
                widgets::text(ui, trf("Collecting from {0}  ·  dotnet-counters writes in blocks: the charts follow by a few seconds", &[&self.profiler.samples_source]), widgets::small(), c.on_surface_variant);
            } else {
                ui.add_enabled_ui(self.profiler.pid.is_some(), |ui| {
                    if widgets::button(ui, th, widgets::Btn::Filled, Some(icons::PLAY_ARROW), "Start").on_hover_text(tr("Collect the counters of the selected process every second")).clicked() {
                        self.start_counters(exe.clone());
                    }
                });
                if !self.profiler.samples_source.is_empty() {
                    widgets::text(ui, trf("{0} sample(s) from {1}", &[&self.profiler.samples.len().to_string(), &self.profiler.samples_source]), widgets::small(), c.outline);
                }
            }
        });
        if let Some(error) = &self.profiler.counters_error {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
            });
        }
        if self.profiler.samples.is_empty() {
            let detail = if running { "Waiting for the first counters…" } else { "Start to see CPU, GC heap, allocations, working set, requests, exceptions and the thread pool, live." };
            super::panels::empty_state(ui, th, icons::SPEED, "No counters yet", detail);
            return;
        }
        if running {
            ui.ctx().request_repaint_after_secs(0.5);
        }
        // Charts: those with data, in a grid.
        let metrics: Vec<Metric> = Metric::ALL.into_iter().filter(|m| self.profiler.samples.iter().any(|s| s.values.contains_key(m))).collect();
        let full = ui.available_rect_before_wrap();
        let columns = ((full.width() / 300.0).floor() as usize).clamp(1, 4);
        let card_width = (full.width() - 16.0 - (columns as f32 - 1.0) * 8.0) / columns as f32;
        let rows = metrics.len().div_ceil(columns).max(1);
        let card_height = ((full.height() - 8.0 - (rows as f32 - 1.0) * 8.0) / rows as f32).clamp(90.0, 180.0);
        egui::ScrollArea::vertical().id_salt("profiler-counters").auto_shrink([false, false]).show(ui, |ui| {
            let origin = ui.cursor().min;
            for (index, metric) in metrics.iter().enumerate() {
                let (column, row) = (index % columns, index / columns);
                let rect = Rect::from_min_size(pos2(origin.x + 8.0 + column as f32 * (card_width + 8.0), origin.y + 4.0 + row as f32 * (card_height + 8.0)), vec2(card_width, card_height));
                self.counter_chart(ui, th, rect, *metric);
            }
            ui.allocate_space(vec2(full.width(), rows as f32 * (card_height + 8.0) + 8.0));
        });
    }

    fn counter_chart(&self, ui: &mut Ui, th: &Theme, rect: Rect, metric: Metric) {
        let c = th.c;
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 10.0, c.surface_container_low);
        let points: Vec<f64> = self.profiler.samples.iter().map(|s| s.values.get(&metric).copied().unwrap_or(0.0)).collect();
        let current = points.last().copied().unwrap_or(0.0);
        let peak = points.iter().copied().fold(0.0f64, f64::max);
        let color = metric_color(th, metric);
        painter.text(pos2(rect.left() + 12.0, rect.top() + 14.0), Align2::LEFT_CENTER, tr(metric.title()), widgets::label(), c.on_surface);
        painter.text(pos2(rect.right() - 12.0, rect.top() + 14.0), Align2::RIGHT_CENTER, format!("{} {}", format_value(current), tr(metric.unit())), widgets::mono(13.0), color);
        painter.text(pos2(rect.right() - 12.0, rect.top() + 30.0), Align2::RIGHT_CENTER, trf("peak {0} {1}", &[&format_value(peak), tr(metric.unit())]), widgets::small(), c.outline);
        let plot = Rect::from_min_max(pos2(rect.left() + 12.0, rect.top() + 40.0), pos2(rect.right() - 12.0, rect.bottom() - 10.0));
        painter.hline(plot.x_range(), plot.bottom(), Stroke::new(1.0, c.outline_variant));
        let top = if metric == Metric::Cpu { peak.max(10.0).min(100.0).max(peak) } else { (peak * 1.15).max(1e-9) };
        // The last 120 samples fill the width.
        let shown = &points[points.len().saturating_sub(120)..];
        if shown.len() < 2 {
            return;
        }
        let step = plot.width() / (shown.len() - 1) as f32;
        let line: Vec<egui::Pos2> = shown.iter().enumerate().map(|(i, v)| pos2(plot.left() + i as f32 * step, plot.bottom() - (v.max(0.0) / top).min(1.0) as f32 * plot.height())).collect();
        // A fill under the line, drawn as thin quads (the area is not convex).
        for pair in line.windows(2) {
            painter.add(egui::Shape::convex_polygon(vec![pair[0], pair[1], pos2(pair[1].x, plot.bottom()), pos2(pair[0].x, plot.bottom())], Theme::alpha(color, 0.16), Stroke::NONE));
        }
        painter.add(egui::Shape::line(line, Stroke::new(1.6, color)));
    }

    // ------------------------------------------------------------------------------- CPU

    fn record_cpu(&mut self, exe: PathBuf) {
        let Some(pid) = self.profiler.pid else { return };
        let stop = Arc::new(AtomicBool::new(false));
        self.profiler.recording = Some((Instant::now(), stop.clone()));
        self.profiler.cpu_error = None;
        let dir = self.profiler_snapshots_dir();
        let output = PathBuf::from(format!("{}.nettrace", profiler::snapshot_stem(&dir, &self.profiler.process_name, "cpu").display()));
        let (env, seconds, cpu_only) = (self.env.clone(), self.profiler.seconds, self.profiler.cpu_only);
        self.spawn(move |tx, ctx| {
            let result = profiler::record_cpu(&env, &exe, pid, seconds, &output, &stop, &|_| {}).and_then(|file| {
                let json = std::fs::read_to_string(&file).map_err(|e| e.to_string())?;
                profiler::parse_speedscope(&json, cpu_only).map(|profile| (file, profile))
            });
            send(tx, ctx, move |app| {
                app.profiler.recording = None;
                app.profiler.snapshots = None;
                match result {
                    Ok((file, profile)) => {
                        app.profiler.cpu = Some(Arc::new(profile));
                        app.profiler.cpu_file = Some(file);
                        app.profiler.cpu_toggled.clear();
                    }
                    Err(error) => app.profiler.cpu_error = Some(error),
                }
            });
        });
    }

    /// A saved CPU recording, read again (also when "CPU time only" changes).
    fn open_cpu_file(&mut self, file: PathBuf) {
        let cpu_only = self.profiler.cpu_only;
        self.profiler.cpu_error = None;
        self.spawn(move |tx, ctx| {
            let result = std::fs::read_to_string(&file).map_err(|e| e.to_string()).and_then(|json| profiler::parse_speedscope(&json, cpu_only));
            send(tx, ctx, move |app| match result {
                Ok(profile) => {
                    app.profiler.cpu = Some(Arc::new(profile));
                    app.profiler.cpu_file = Some(file);
                    app.profiler.cpu_toggled.clear();
                    app.profiler.tab = ProfilerTab::Cpu;
                }
                Err(error) => app.profiler.cpu_error = Some(error),
            });
        });
    }

    fn thread_stacks(&mut self) {
        let (Some(pid), Some(exe)) = (self.profiler.pid, profiler::executable(&self.paths, DiagTool::Stack)) else {
            self.install_diag_tool(DiagTool::Stack);
            return;
        };
        let env = self.env.clone();
        self.profiler.stacks = Some(tr("Reading the stacks…").into());
        self.spawn(move |tx, ctx| {
            let result = profiler::thread_stacks(&env, &exe, pid);
            send(tx, ctx, move |app| app.profiler.stacks = Some(result.unwrap_or_else(|e| e)));
        });
    }

    fn cpu_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let Some(exe) = self.diag_tool_or_card(ui, th, DiagTool::Trace) else { return };
        let mut reopen = false;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            match self.profiler.recording.clone() {
                Some((started, stop)) => {
                    if widgets::button(ui, th, widgets::Btn::Danger, Some(icons::STOP), "Stop").on_hover_text(tr(if cfg!(windows) { "Stop now (the recording is lost on Windows)" } else { "Stop now and keep what was recorded" })).clicked() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    let elapsed = started.elapsed().as_secs_f32();
                    let fraction = (elapsed / self.profiler.seconds as f32).min(1.0);
                    widgets::progress(ui, th, Some(fraction), 140.0);
                    let text = if fraction >= 1.0 { tr("Converting the trace…").to_string() } else { trf("Recording… {0} / {1} s", &[&format!("{elapsed:.0}"), &self.profiler.seconds.to_string()]) };
                    widgets::text(ui, text, widgets::small(), c.primary);
                    ui.ctx().request_repaint_after_secs(0.25);
                }
                None => {
                    ui.add_enabled_ui(self.profiler.pid.is_some(), |ui| {
                        if widgets::button(ui, th, widgets::Btn::Filled, Some(icons::FIBER_MANUAL_RECORD), "Record").on_hover_text(tr("Sample the stacks of the selected process")).clicked() {
                            self.record_cpu(exe.clone());
                        }
                    });
                    for seconds in [5, 10, 30, 60] {
                        if widgets::chip(ui, th, None, &format!("{seconds} s"), self.profiler.seconds == seconds).clicked() {
                            self.profiler.seconds = seconds;
                        }
                    }
                }
            }
            ui.add_space(8.0);
            let mut cpu_only = self.profiler.cpu_only;
            if ui.checkbox(&mut cpu_only, egui::RichText::new(tr("CPU time only")).font(widgets::small())).on_hover_text(tr("Leave out the time threads spend waiting")).changed() {
                self.profiler.cpu_only = cpu_only;
                reopen = true;
            }
            ui.add_enabled_ui(self.profiler.pid.is_some(), |ui| {
                if widgets::icon_button(ui, th, icons::LIST_ALT, "Thread stacks (dotnet-stack)").clicked() {
                    self.thread_stacks();
                }
            });
        });
        if reopen {
            if let Some(file) = self.profiler.cpu_file.clone() {
                self.open_cpu_file(file);
            }
        }
        if let Some(error) = &self.profiler.cpu_error {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
            });
        }
        if let Some(stacks) = self.profiler.stacks.clone() {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                widgets::text(ui, "Thread stacks", widgets::label(), c.on_surface);
                if widgets::icon_button(ui, th, icons::CONTENT_COPY, "Copy").clicked() {
                    ui.ctx().copy_text(stacks.clone());
                }
                if widgets::icon_button(ui, th, icons::CLOSE, "Close").clicked() {
                    self.profiler.stacks = None;
                }
            });
            egui::ScrollArea::both().id_salt("profiler-stacks").auto_shrink([false, false]).show(ui, |ui| {
                let mut text = stacks.as_str();
                ui.add(egui::TextEdit::multiline(&mut text).font(widgets::mono(12.0)).desired_width(f32::INFINITY).frame(egui::Frame::NONE));
            });
            return;
        }
        let Some(profile) = self.profiler.cpu.clone() else {
            super::panels::empty_state(ui, th, icons::SPEED, "No CPU recording yet", "Record a few seconds of the selected process while it works: the methods that take the time show here.");
            return;
        };
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 2.0;
            for (view, label) in [(CpuView::HotSpots, "Hot spots"), (CpuView::CallTree, "Call tree"), (CpuView::Flame, "Flame graph")] {
                if widgets::chip(ui, th, None, label, self.profiler.cpu_view == view).clicked() {
                    self.profiler.cpu_view = view;
                }
            }
            ui.add_space(6.0);
            if self.profiler.cpu_view == CpuView::HotSpots {
                widgets::text_field(ui, th, &mut self.profiler.cpu_filter, "Search methods", Some(icons::SEARCH), 220.0, true);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(12.0);
                widgets::text(ui, trf("{0} measured on {1} thread(s)", &[&format_ms(profile.total_ms), &profile.threads.to_string()]), widgets::small(), c.outline);
            });
        });
        match self.profiler.cpu_view {
            CpuView::HotSpots => self.hot_spots(ui, th, &profile),
            CpuView::CallTree => self.call_tree(ui, th, &profile),
            CpuView::Flame => flame_graph(ui, th, &profile),
        }
    }

    fn hot_spots(&mut self, ui: &mut Ui, th: &Theme, profile: &CpuProfile) {
        let c = th.c;
        let words: Vec<String> = self.profiler.cpu_filter.to_lowercase().split_whitespace().map(str::to_string).collect();
        let rows: Vec<&profiler::HotSpot> = profile.hot.iter().filter(|h| words.iter().all(|w| profile.frames[h.frame].to_lowercase().contains(w))).collect();
        let width = ui.available_width();
        let columns = [12.0, width - 420.0, width - 300.0, width - 220.0, width - 140.0, width - 70.0];
        let (header, _) = ui.allocate_exact_size(vec2(width, widgets::dense(20.0)), Sense::hover());
        for (x, label) in columns.iter().zip(["Method", "Module", "Self", "Self %", "Total", "Total %"]) {
            ui.painter().text(pos2(header.left() + x, header.center().y), Align2::LEFT_CENTER, tr(label), widgets::label_small(), c.on_surface_variant);
        }
        let total = profile.total_ms.max(1e-9);
        egui::ScrollArea::vertical().id_salt("profiler-hot").auto_shrink([false, false]).show_rows(ui, widgets::dense(22.0), rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for hot in &rows[range] {
                let (rect, response) = widgets::row(ui, th, ("hot", hot.frame), 22.0, false);
                let mid = rect.center().y;
                let (method, module) = profiler::split_frame(&profile.frames[hot.frame]);
                let self_share = hot.self_ms / total;
                // A bar under the self share.
                ui.painter().rect_filled(Rect::from_min_size(pos2(rect.left() + 4.0, rect.bottom() - 3.0), vec2(((columns[1] - 16.0) * self_share as f32).max(1.0), 2.0)), 1.0, Theme::alpha(c.error, 0.6));
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[0], mid), columns[1] - columns[0] - 8.0, method, widgets::mono(12.0), c.on_surface);
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[1], mid), columns[2] - columns[1] - 8.0, module, widgets::small(), c.outline);
                for (x, text) in [(columns[2], format_ms(hot.self_ms)), (columns[3], format!("{:.1}%", self_share * 100.0)), (columns[4], format_ms(hot.total_ms)), (columns[5], format!("{:.1}%", hot.total_ms / total * 100.0))] {
                    ui.painter().text(pos2(rect.left() + x, mid), Align2::LEFT_CENTER, text, widgets::small(), c.on_surface_variant);
                }
                response.on_hover_text(&profile.frames[hot.frame]);
            }
        });
    }

    fn call_tree(&mut self, ui: &mut Ui, th: &Theme, profile: &CpuProfile) {
        let c = th.c;
        let total = profile.total_ms.max(1e-9);
        // Rows: (path, depth, node). Open by default when it takes 5 % or more.
        struct TreeRow<'a> {
            path: Vec<usize>,
            node: &'a CallNode,
            open: bool,
        }
        let mut rows: Vec<TreeRow> = Vec::new();
        fn walk<'a>(node: &'a CallNode, path: Vec<usize>, toggled: &HashSet<Vec<usize>>, total: f64, rows: &mut Vec<TreeRow<'a>>) {
            for child in &node.children {
                let mut child_path = path.clone();
                child_path.push(child.frame.unwrap_or(0));
                let default_open = child.total_ms / total >= 0.05 && child_path.len() < 40;
                let open = default_open != toggled.contains(&child_path);
                rows.push(TreeRow { path: child_path.clone(), node: child, open });
                if open {
                    walk(child, child_path, toggled, total, rows);
                }
            }
        }
        walk(&profile.tree, Vec::new(), &self.profiler.cpu_toggled, total, &mut rows);
        let mut toggle: Option<Vec<usize>> = None;
        egui::ScrollArea::both().id_salt("profiler-tree").auto_shrink([false, false]).show_rows(ui, widgets::dense(22.0), rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                let (rect, response) = widgets::row(ui, th, ("call", &row.path), 22.0, false);
                let mid = rect.center().y;
                let depth = row.path.len() - 1;
                let x = rect.left() + 8.0 + depth as f32 * 14.0;
                if !row.node.children.is_empty() {
                    let glyph = if row.open { icons::KEYBOARD_ARROW_DOWN } else { icons::KEYBOARD_ARROW_RIGHT };
                    ui.painter().text(pos2(x + 7.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(15.0), c.on_surface_variant);
                }
                let share = row.node.total_ms / total;
                let label = format!("{:.1}%  {}", share * 100.0, profile.frames[row.node.frame.unwrap_or(0)]);
                let self_text = if row.node.self_ms > 0.0 { format!("  ·  {}", trf("self {0}", &[&format_ms(row.node.self_ms)])) } else { String::new() };
                let color = if share >= 0.2 { c.error } else if share >= 0.05 { c.warning } else { c.on_surface };
                widgets::paint_text_clipped(ui, pos2(x + 18.0, mid), (rect.right() - x - 30.0).max(40.0), &format!("{label}{self_text}"), widgets::mono(12.0), color);
                if response.clicked() && !row.node.children.is_empty() {
                    toggle = Some(row.path.clone());
                }
            }
        });
        if let Some(path) = toggle {
            if !self.profiler.cpu_toggled.remove(&path) {
                self.profiler.cpu_toggled.insert(path);
            }
        }
    }

    // ---------------------------------------------------------------------------- memory

    fn take_heap_snapshot(&mut self, exe: PathBuf) {
        let Some(pid) = self.profiler.pid else { return };
        self.profiler.heap_busy = true;
        self.profiler.heap_error = None;
        let dir = self.profiler_snapshots_dir();
        let output = profiler::snapshot_stem(&dir, &self.profiler.process_name, "gcdump");
        let env = self.env.clone();
        self.spawn(move |tx, ctx| {
            let result = profiler::heap_snapshot(&env, &exe, pid, &output);
            send(tx, ctx, move |app| {
                app.profiler.heap_busy = false;
                app.profiler.snapshots = None;
                match result {
                    Ok(report) => app.profiler.heap = Some(Arc::new(report)),
                    Err(error) => app.profiler.heap_error = Some(error),
                }
            });
        });
    }

    fn open_heap_file(&mut self, file: PathBuf) {
        let Some(exe) = profiler::executable(&self.paths, DiagTool::GcDump) else {
            self.profiler.tab = ProfilerTab::Memory;
            return;
        };
        self.profiler.heap_busy = true;
        let env = self.env.clone();
        self.spawn(move |tx, ctx| {
            let result = profiler::heap_report(&env, &exe, &file);
            send(tx, ctx, move |app| {
                app.profiler.heap_busy = false;
                app.profiler.tab = ProfilerTab::Memory;
                match result {
                    Ok(report) => app.profiler.heap = Some(Arc::new(report)),
                    Err(error) => app.profiler.heap_error = Some(error),
                }
            });
        });
    }

    fn memory_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let Some(exe) = self.diag_tool_or_card(ui, th, DiagTool::GcDump) else { return };
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.add_enabled_ui(self.profiler.pid.is_some() && !self.profiler.heap_busy, |ui| {
                if widgets::button(ui, th, widgets::Btn::Filled, Some(icons::MEMORY), "Take heap snapshot").clicked() {
                    self.take_heap_snapshot(exe.clone());
                }
            });
            if self.profiler.heap_busy {
                ui.spinner();
                widgets::text(ui, "Reading the heap…", widgets::small(), c.primary);
            }
            if self.profiler.heap.is_some() {
                ui.add_space(6.0);
                widgets::text_field(ui, th, &mut self.profiler.heap_filter, "Filter types", Some(icons::SEARCH), 220.0, true);
            }
            if let Some(report) = &self.profiler.heap {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(12.0);
                    widgets::text(ui, trf("{0} in {1} objects", &[&super::httpclient::format_size(report.total_bytes as usize), &report.total_objects.to_string()]), widgets::small(), c.outline);
                });
            }
        });
        if let Some(error) = &self.profiler.heap_error {
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
            });
        }
        let Some(report) = self.profiler.heap.clone() else {
            super::panels::empty_state(ui, th, icons::MEMORY, "No heap snapshot yet", "A snapshot lists the objects of the process by type: how many and how much memory.");
            return;
        };
        let filter = self.profiler.heap_filter.to_lowercase();
        let mut types: Vec<&profiler::HeapType> = report.types.iter().filter(|t| filter.is_empty() || t.name.to_lowercase().contains(&filter) || t.assembly.to_lowercase().contains(&filter)).collect();
        match self.profiler.heap_sort {
            HeapSort::Size => types.sort_by(|a, b| b.bytes.cmp(&a.bytes)),
            HeapSort::Count => types.sort_by(|a, b| b.count.cmp(&a.count)),
            HeapSort::Name => types.sort_by(|a, b| a.name.cmp(&b.name)),
        }
        let width = ui.available_width();
        let columns = [12.0, width - 420.0, width - 220.0, width - 130.0, width - 60.0];
        let (header, _) = ui.allocate_exact_size(vec2(width, widgets::dense(22.0)), Sense::hover());
        for (index, (x, label)) in columns.iter().zip(["Type", "Assembly", "Count", "Size", "%"]).enumerate() {
            let sort = match index {
                0 => Some(HeapSort::Name),
                2 => Some(HeapSort::Count),
                3 | 4 => Some(HeapSort::Size),
                _ => None,
            };
            let active = sort == Some(self.profiler.heap_sort);
            let galley_rect = Rect::from_min_size(pos2(header.left() + x, header.top()), vec2(80.0, header.height()));
            let hit = ui.interact(galley_rect, ui.scope_id().with(("heap-sort", index)), Sense::click());
            let text_rect = ui.painter().text(pos2(header.left() + x, header.center().y), Align2::LEFT_CENTER, tr(label), widgets::label_small(), if active { c.primary } else { c.on_surface_variant });
            if active {
                // Sorted by this column, largest first.
                let (left, mid) = (text_rect.right() + 4.0, header.center().y);
                ui.painter().add(egui::Shape::convex_polygon(vec![pos2(left, mid - 2.0), pos2(left + 7.0, mid - 2.0), pos2(left + 3.5, mid + 2.5)], c.primary, Stroke::NONE));
            }
            if let (Some(sort), true) = (sort, hit.clicked()) {
                self.profiler.heap_sort = sort;
            }
        }
        let total = report.total_bytes.max(1) as f64;
        egui::ScrollArea::vertical().id_salt("profiler-heap").auto_shrink([false, false]).show_rows(ui, widgets::dense(22.0), types.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for item in &types[range] {
                let (rect, response) = widgets::row(ui, th, ("heap", &item.name, &item.assembly), 22.0, false);
                let mid = rect.center().y;
                let share = item.bytes as f64 / total;
                ui.painter().rect_filled(Rect::from_min_size(pos2(rect.left() + 4.0, rect.bottom() - 3.0), vec2(((columns[1] - 16.0) * share as f32).max(1.0), 2.0)), 1.0, Theme::alpha(c.tertiary, 0.7));
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[0], mid), columns[1] - columns[0] - 8.0, &item.name, widgets::mono(12.0), c.on_surface);
                widgets::paint_text_clipped(ui, pos2(rect.left() + columns[1], mid), columns[2] - columns[1] - 8.0, &item.assembly, widgets::small(), c.outline);
                ui.painter().text(pos2(rect.left() + columns[2], mid), Align2::LEFT_CENTER, item.count.to_string(), widgets::small(), c.on_surface_variant);
                ui.painter().text(pos2(rect.left() + columns[3], mid), Align2::LEFT_CENTER, super::httpclient::format_size(item.bytes as usize), widgets::small(), c.on_surface_variant);
                ui.painter().text(pos2(rect.left() + columns[4], mid), Align2::LEFT_CENTER, format!("{:.1}%", share * 100.0), widgets::small(), c.on_surface_variant);
                response.on_hover_text(&item.name);
            }
        });
    }

    // ------------------------------------------------------------------------- snapshots

    fn open_counters_file(&mut self, file: PathBuf) {
        self.stop_counters();
        match std::fs::read_to_string(&file) {
            Ok(text) => {
                let mut parser = profiler::CounterParser::default();
                let mut samples: Vec<Sample> = text.lines().filter_map(|l| parser.line(l)).collect();
                samples.extend(parser.finish());
                self.profiler.samples = samples;
                self.profiler.samples_source = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                self.profiler.counters_error = None;
                self.profiler.tab = ProfilerTab::Counters;
            }
            Err(error) => self.error(trf("{0} could not be read: {1}", &[&file.display().to_string(), &error.to_string()])),
        }
    }

    fn snapshots_tab(&mut self, ui: &mut Ui, th: &Theme) {
        let c = th.c;
        let dir = self.profiler_snapshots_dir();
        if self.profiler.snapshots.is_none() {
            self.profiler.snapshots = Some(profiler::list_snapshots(&dir));
        }
        let snapshots = self.profiler.snapshots.clone().unwrap_or_default();
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            if widgets::icon_button(ui, th, icons::REFRESH, "Read the folder again").clicked() {
                self.profiler.snapshots = None;
            }
            widgets::text(ui, dir.display().to_string(), widgets::mono(11.0), c.outline);
        });
        if snapshots.is_empty() {
            super::panels::empty_state(ui, th, icons::HISTORY, "No snapshot yet", "Counters, CPU recordings and heap snapshots of this solution are kept here.");
            return;
        }
        let mut open: Option<Snapshot> = None;
        let mut delete: Option<PathBuf> = None;
        egui::ScrollArea::vertical().id_salt("profiler-snapshots").auto_shrink([false, false]).show_rows(ui, widgets::dense(26.0), snapshots.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for snapshot in &snapshots[range] {
                let (rect, response) = widgets::row(ui, th, ("snapshot", &snapshot.path), 26.0, false);
                let mid = rect.center().y;
                let (glyph, kind) = match snapshot.kind {
                    SnapshotKind::Cpu => (icons::SPEED, "CPU"),
                    SnapshotKind::Heap => (icons::MEMORY, "Heap"),
                    SnapshotKind::Counters => (icons::SEGMENT, "Counters"),
                };
                ui.painter().text(pos2(rect.left() + 18.0, mid), Align2::CENTER_CENTER, glyph, widgets::icon_font(16.0), c.on_surface_variant);
                ui.painter().text(pos2(rect.left() + 36.0, mid), Align2::LEFT_CENTER, tr(kind), widgets::label(), c.on_surface);
                ui.painter().text(pos2(rect.left() + 110.0, mid), Align2::LEFT_CENTER, &snapshot.label, widgets::body(), c.on_surface_variant);
                let size = std::fs::metadata(&snapshot.path).map(|m| m.len()).unwrap_or(0);
                ui.painter().text(pos2(rect.right() - 60.0, mid), Align2::RIGHT_CENTER, super::httpclient::format_size(size as usize), widgets::small(), c.outline);
                let delete_rect = Rect::from_center_size(pos2(rect.right() - 30.0, mid), vec2(22.0, 22.0));
                let hit = ui.interact(delete_rect, ui.scope_id().with(("snapshot-delete", &snapshot.path)), Sense::click());
                if response.hovered() || hit.hovered() {
                    ui.painter().text(delete_rect.center(), Align2::CENTER_CENTER, icons::DELETE, widgets::icon_font(16.0), if hit.hovered() { c.error } else { c.on_surface_variant });
                }
                if hit.on_hover_text(tr("Delete")).clicked() {
                    delete = Some(snapshot.path.clone());
                } else if response.clicked() {
                    open = Some(snapshot.clone());
                }
            }
        });
        if let Some(path) = delete {
            let _ = std::fs::remove_file(&path);
            self.profiler.snapshots = None;
        }
        if let Some(snapshot) = open {
            match snapshot.kind {
                SnapshotKind::Cpu => self.open_cpu_file(snapshot.path),
                SnapshotKind::Heap => self.open_heap_file(snapshot.path),
                SnapshotKind::Counters => self.open_counters_file(snapshot.path),
            }
        }
    }

    // ------------------------------------------------------------------------------ window

    pub(super) fn profiler_panel(&mut self, ui: &mut Ui) {
        let th = self.th.clone();
        let c = th.c;
        // The process list, read again every few seconds while the window shows.
        if self.profiler.listed_at.is_none_or(|at| at.elapsed().as_secs() >= if self.profiler.waiting_for.is_some() { 1 } else { 5 }) {
            self.list_profilable();
        }
        if self.profiler.waiting_for.is_some() {
            ui.ctx().request_repaint_after_secs(1.0);
        }
        let mut select: Option<(u32, String)> = None;
        let mut startup = false;
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            widgets::icon(ui, icons::DEVELOPER_BOARD, 16.0, c.on_surface_variant);
            let label = match self.profiler.pid {
                Some(pid) => {
                    let alive = self.profiler.processes.iter().any(|p| p.pid == pid);
                    if alive { format!("{} ({pid})", self.profiler.process_name) } else { trf("{0} ({1}) — exited", &[&self.profiler.process_name, &pid.to_string()]) }
                }
                None => "Choose a .NET process".to_string(),
            };
            let response = widgets::chip(ui, &th, Some(icons::ARROW_DROP_DOWN), &label, self.profiler.pid.is_some());
            egui::Popup::menu(&response).show(|ui| {
                ui.set_min_width(420.0);
                if self.profiler.processes.is_empty() {
                    widgets::text(ui, "No .NET process is running.", widgets::small(), c.outline);
                }
                for process in &self.profiler.processes {
                    let text = format!("{}  ·  {}", process.pid, process.name);
                    if widgets::menu_check(ui, &th, self.profiler.pid == Some(process.pid), &text) {
                        select = Some((process.pid, process.name.clone()));
                    }
                    let command: String = process.command.chars().take(90).collect();
                    ui.label(egui::RichText::new(command).font(widgets::mono(10.5)).color(c.outline));
                }
            });
            if self.profiler.waiting_for.is_some() {
                ui.spinner();
                widgets::text(ui, "Waiting for the startup project's process…", widgets::small(), c.primary);
            } else if widgets::button(ui, &th, widgets::Btn::Text, Some(icons::ROCKET_LAUNCH), "Profile startup project").on_hover_text(tr("Run the selected run configuration and select its process")).clicked() {
                startup = true;
            }
            ui.add_space(12.0);
            for (tab, label) in [(ProfilerTab::Counters, "Counters"), (ProfilerTab::Cpu, "CPU"), (ProfilerTab::Memory, "Memory"), (ProfilerTab::Snapshots, "Snapshots")] {
                if widgets::chip(ui, &th, None, label, self.profiler.tab == tab).clicked() {
                    self.profiler.tab = tab;
                    if tab == ProfilerTab::Snapshots {
                        self.profiler.snapshots = None;
                    }
                }
            }
        });
        widgets::divider(ui, &th);
        if let Some((pid, name)) = select {
            self.profiler_select(pid, name);
        }
        if startup {
            self.profile_startup_project();
        }
        match self.profiler.tab {
            ProfilerTab::Counters => self.counters_tab(ui, &th),
            ProfilerTab::Cpu => self.cpu_tab(ui, &th),
            ProfilerTab::Memory => self.memory_tab(ui, &th),
            ProfilerTab::Snapshots => self.snapshots_tab(ui, &th),
        }
    }

    /// Settings > SDKs > .NET: the diagnostic tools of the Profiler. Returns a tool to install.
    pub(super) fn diagnostic_tools_settings(&self, ui: &mut Ui) -> Option<DiagTool> {
        let th = self.th.clone();
        let c = th.c;
        let mut install = None;
        ui.add_space(6.0);
        widgets::section(ui, &th, "Diagnostic tools (Profiler)");
        for tool in DiagTool::ALL {
            let installed = profiler::executable(&self.paths, tool).is_some();
            let busy = self.profiler.installing.contains(&tool);
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                widgets::icon(ui, if installed { icons::CHECK_CIRCLE } else { icons::RADIO_BUTTON_UNCHECKED }, 17.0, if installed { c.success } else { c.outline });
                ui.vertical(|ui| {
                    widgets::text(ui, tool.package(), widgets::label(), c.on_surface);
                    ui.add(egui::Label::new(egui::RichText::new(tr(tool.description())).font(widgets::small()).color(c.on_surface_variant)).wrap());
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(12.0);
                    if busy {
                        ui.spinner();
                    } else if widgets::button(ui, &th, widgets::Btn::Tonal, Some(icons::DOWNLOAD), if installed { "Update" } else { "Install" }).clicked() {
                        install = Some(tool);
                    }
                });
            });
        }
        install
    }

    pub(super) fn apply_diagnostic_tool_install(&mut self, tool: DiagTool) {
        self.install_diag_tool(tool);
    }
}

/// An icicle graph of the call tree: callers above, callees below, widths by time.
struct Flame<'a> {
    painter: &'a egui::Painter,
    row: f32,
    total: f64,
    bottom: f32,
    pointer: Option<egui::Pos2>,
    tip: Option<String>,
    palette: [Color32; 5],
    profile: &'a CpuProfile,
    text: Color32,
}

impl Flame<'_> {
    fn draw(&mut self, node: &CallNode, x: f32, y: f32, width: f32, depth: usize) {
        let mut child_x = x;
        for child in &node.children {
            let child_width = if node.total_ms > 0.0 { (child.total_ms / node.total_ms) as f32 * width } else { 0.0 };
            if child_width >= 1.0 && y + self.row <= self.bottom {
                let frame = &self.profile.frames[child.frame.unwrap_or(0)];
                let bar = Rect::from_min_size(pos2(child_x, y), vec2(child_width - 1.0, self.row - 1.0));
                let color = self.palette[(frame.len() + depth) % self.palette.len()];
                self.painter.rect_filled(bar, 2.0, Theme::alpha(color, 0.55));
                if child_width > 40.0 {
                    let (method, _) = profiler::split_frame(frame);
                    let galley = self.painter.layout_no_wrap(method.to_string(), widgets::small(), self.text);
                    self.painter.with_clip_rect(bar.intersect(self.painter.clip_rect())).galley(pos2(bar.left() + 4.0, bar.center().y - galley.size().y / 2.0), galley, self.text);
                }
                if self.pointer.is_some_and(|p| bar.contains(p)) {
                    self.tip = Some(format!("{frame}\n{}", trf("{0}% total  ·  {1} self", &[&format!("{:.1}", child.total_ms / self.total * 100.0), &format_ms(child.self_ms)])));
                }
                self.draw(child, child_x, y + self.row, child_width, depth + 1);
            }
            child_x += child_width;
        }
    }
}

fn flame_graph(ui: &mut Ui, th: &Theme, profile: &CpuProfile) {
    let c = th.c;
    let rect = ui.available_rect_before_wrap().shrink2(vec2(8.0, 4.0));
    let response = ui.allocate_rect(rect, Sense::hover());
    let painter = ui.painter_at(rect);
    let row = widgets::dense(20.0);
    let total = profile.tree.total_ms.max(1e-9);
    painter.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), row - 1.0)), 2.0, c.surface_container_highest);
    painter.text(pos2(rect.left() + 6.0, rect.top() + row / 2.0), Align2::LEFT_CENTER, trf("all  ·  {0}", &[&format_ms(total)]), widgets::small(), c.on_surface);
    let mut flame = Flame { painter: &painter, row, total, bottom: rect.bottom(), pointer: response.hover_pos(), tip: None, palette: [c.error, c.warning, c.tertiary, c.primary, c.secondary], profile, text: c.on_surface };
    flame.draw(&profile.tree, rect.left(), rect.top() + row, rect.width(), 0);
    if let Some(text) = flame.tip.take() {
        response.on_hover_text_at_pointer(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profilable_processes() {
        let process = |name: &str, command: &str| ProcessInfo { pid: 1, name: name.into(), command: command.into(), dotnet: true };
        assert!(profilable(&process("Api", "/src/Api/bin/Debug/net10.0/Api")));
        assert!(!profilable(&process("dotnet", "dotnet run --launch-profile http")));
        assert!(!profilable(&process("dotnet", "/usr/lib/dotnet/dotnet /usr/lib/dotnet/sdk/10.0.115/MSBuild.dll /nodemode:1")));
        assert!(!profilable(&process("dotnet-counters", "/w/tools/dotnet-diagnostics/dotnet-counters collect -p 1")));
        assert!(!profilable(&ProcessInfo { dotnet: false, ..process("python3", "python3 server.py") }));
        assert_eq!((format_value(123.4), format_value(12.34), format_value(1.234)), ("123".to_string(), "12.3".to_string(), "1.23".to_string()));
        assert_eq!((format_ms(12.4), format_ms(1500.0)), ("12 ms".to_string(), "1.50 s".to_string()));
    }
}
