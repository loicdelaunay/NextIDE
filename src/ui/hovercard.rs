//! The documentation card shown when the pointer rests on code: header with the kind of
//! symbol, problems at that place, highlighted signature, documentation, example, AI
//! explanation and actions (go to the declaration, open the documentation, explain).

use super::icons;
use super::theme::Theme;
use super::widgets;
use crate::core::build::Severity;
use crate::core::docs::{Block, CardKind, Code, DocCard, Style};
use crate::core::syntax::SymbolKind;
use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, CornerRadius, FontId, Id, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use std::path::{Path, PathBuf};

pub enum CardAction {
    GoTo(PathBuf, usize),
    Explain,
}

const WIDTH: f32 = 520.0;

fn kind_style(th: &Theme, kind: CardKind) -> (&'static str, Color32, Color32) {
    let c = th.c;
    match kind {
        CardKind::Keyword => (icons::KEY, c.tertiary_container, c.on_tertiary_container),
        CardKind::Problem => (icons::ERROR, c.error_container, c.on_error_container),
        CardKind::Info => (icons::INFO, c.secondary_container, c.on_secondary_container),
        CardKind::Symbol(kind) => {
            let glyph = match kind {
                SymbolKind::Class | SymbolKind::Struct | SymbolKind::Record | SymbolKind::TypeAlias => icons::DATA_OBJECT,
                SymbolKind::Interface => icons::HUB,
                SymbolKind::Enum | SymbolKind::EnumMember => icons::LIST,
                SymbolKind::Method | SymbolKind::Constructor | SymbolKind::Delegate | SymbolKind::Function => icons::FUNCTION,
                SymbolKind::Property | SymbolKind::Field => icons::LABEL,
                SymbolKind::Event => icons::BOLT,
                SymbolKind::Module => icons::CATEGORY,
                SymbolKind::Constant => icons::TAG,
                SymbolKind::Heading => icons::TITLE,
            };
            if kind.is_type() {
                (glyph, c.primary_container, c.on_primary_container)
            } else {
                (glyph, c.secondary_container, c.on_secondary_container)
            }
        }
    }
}

/// Highlighted, wrapped code.
pub fn code_job(th: &Theme, code: &Code, size: f32, width: f32) -> LayoutJob {
    let base = TextFormat { font_id: widgets::mono(size), color: th.c.on_surface, ..Default::default() };
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: width, ..Default::default() }, ..Default::default() };
    let text = code.text.as_str();
    let mut at = 0;
    for (range, token) in &code.spans {
        if range.start < at || range.end > text.len() || !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) {
            continue;
        }
        if range.start > at {
            job.append(&text[at..range.start], 0.0, base.clone());
        }
        job.append(&text[range.clone()], 0.0, TextFormat { color: th.syntax(*token), ..base.clone() });
        at = range.end;
    }
    if at < text.len() {
        job.append(&text[at..], 0.0, base);
    }
    job
}

pub(super) fn inline_job(th: &Theme, inline: &[(String, Style)], width: f32, color: Color32) -> LayoutJob {
    let c = th.c;
    let mut job = LayoutJob { wrap: egui::text::TextWrapping { max_width: width, ..Default::default() }, ..Default::default() };
    let body = TextFormat { font_id: widgets::body(), color, line_height: Some(19.0), ..Default::default() };
    for (text, style) in inline {
        let format = match style {
            Style::Plain => body.clone(),
            Style::Strong => TextFormat { font_id: FontId::new(13.0, super::theme::medium()), color: c.on_surface, ..body.clone() },
            Style::Emphasis => TextFormat { italics: true, ..body.clone() },
            Style::Code => TextFormat { font_id: widgets::mono(12.0), color: c.tertiary, background: c.surface_container_highest, ..body.clone() },
            Style::Link => TextFormat { color: c.primary, underline: Stroke::new(1.0, c.primary), ..body.clone() },
        };
        if *style == Style::Code {
            // A little air around the chip, inside its background.
            job.append(&format!("\u{2009}{text}\u{2009}"), if job.text.ends_with(' ') { 2.0 } else { 0.0 }, format);
        } else {
            job.append(text, 0.0, format);
        }
    }
    job
}

fn code_panel(ui: &mut Ui, th: &Theme, code: &Code, width: f32) {
    let job = code_job(th, code, 12.5, width - 20.0);
    egui::Frame::NONE.fill(th.c.surface_container_lowest).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(width - 20.0);
        ui.add(egui::Label::new(job).wrap());
    });
}

fn blocks(ui: &mut Ui, th: &Theme, body: &[Block], width: f32) {
    let c = th.c;
    for (i, block) in body.iter().enumerate() {
        if i > 0 {
            ui.add_space(6.0);
        }
        match block {
            Block::Paragraph(inline) => {
                ui.add(egui::Label::new(inline_job(th, inline, width, c.on_surface_variant)).wrap());
            }
            Block::Heading(text) => {
                widgets::text(ui, text, FontId::new(13.5, super::theme::medium()), c.on_surface);
            }
            Block::Bullet(inline) => {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    widgets::text(ui, "•", widgets::body(), c.primary);
                    ui.add(egui::Label::new(inline_job(th, inline, width - 16.0, c.on_surface_variant)).wrap());
                });
            }
            Block::Code(code) => code_panel(ui, th, code, width),
            Block::Rule => {
                let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
                ui.painter().rect_filled(rect, 0.0, c.outline_variant);
            }
        }
    }
}

fn pill_button(ui: &mut Ui, th: &Theme, glyph: &str, text: &str) -> egui::Response {
    let c = th.c;
    let galley = ui.painter().layout_no_wrap(crate::core::i18n::tr(text).to_string(), widgets::label_small(), c.primary);
    let size = vec2(galley.size().x + 36.0, 26.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let fill = if response.hovered() { Theme::alpha(c.primary, 0.16) } else { Theme::alpha(c.primary, 0.08) };
    ui.painter().rect_filled(rect, CornerRadius::same(13), fill);
    widgets::paint_icon(ui, Rect::from_center_size(pos2(rect.left() + 15.0, rect.center().y), vec2(16.0, 16.0)), glyph, 15.0, c.primary);
    ui.painter().galley(pos2(rect.left() + 28.0, rect.center().y - galley.size().y / 2.0), galley, c.primary);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Draws the card with its top-left corner at `at`. Returns its screen rectangle and the
/// action chosen by the user, if any.
/// `loading`: the language server being asked, while its answer is awaited.
#[allow(clippy::too_many_arguments)]
pub fn show(ui: &Ui, th: &Theme, card: &DocCard, at: Pos2, pivot: egui::Align2, loading: Option<&str>, root: Option<&Path>, can_explain: bool) -> (Rect, Option<CardAction>) {
    let c = th.c;
    let mut action = None;
    let inner = WIDTH - 32.0;
    let response = egui::Area::new(Id::unique("nextide-hover-card")).order(egui::Order::Tooltip).fixed_pos(at).pivot(pivot).constrain(true).show(ui.ctx(), |ui| {
        widgets::popup_frame(th).inner_margin(egui::Margin::same(0)).corner_radius(CornerRadius::same(14)).show(ui, |ui| {
            ui.set_width(WIDTH);
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);

            // Header: kind chip, title, subtitle, source.
            if card.kind != CardKind::Problem || card.diagnostics.is_empty() {
                egui::Frame::NONE.inner_margin(egui::Margin { left: 14, right: 14, top: 12, bottom: 10 }).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (glyph, fill, ink) = kind_style(th, card.kind);
                        let (chip, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
                        ui.painter().rect_filled(chip, CornerRadius::same(9), fill);
                        widgets::paint_icon(ui, chip, glyph, 18.0, ink);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            let title = if card.title.is_empty() { crate::core::i18n::tr("Documentation") } else { card.title.as_str() };
                            ui.label(egui::RichText::new(title).font(FontId::new(14.5, super::theme::medium())).color(c.on_surface)); // a name: not translated
                            let mut subtitle = card.subtitle.clone();
                            if subtitle.is_empty() {
                                subtitle = match card.kind {
                                    CardKind::Symbol(kind) => crate::core::docs::kind_label(kind).to_string(),
                                    CardKind::Keyword => "keyword".into(),
                                    _ => String::new(),
                                };
                            }
                            if !subtitle.is_empty() {
                                widgets::paint_text_clipped(ui, ui.cursor().min + vec2(0.0, 7.0), inner - 150.0, &match subtitle.split_once(" · ") { Some((kind, rest)) => format!("{} · {rest}", crate::core::i18n::tr(kind)), None => crate::core::i18n::tr(&subtitle).to_string() }, widgets::small(), c.on_surface_variant);
                                ui.add_space(14.0);
                            }
                        });
                        if !card.source.is_empty() {
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                                widgets::badge(ui, crate::core::i18n::tr(&card.source), c.surface_container_highest, c.on_surface_variant);
                            });
                        }
                    });
                });
            }

            egui::Frame::NONE.inner_margin(egui::Margin { left: 16, right: 16, top: 0, bottom: 12 }).show(ui, |ui| {
                ui.set_width(inner);
                ui.spacing_mut().item_spacing.y = 0.0;
                // Problems first: they are why one hovers most of the time.
                for (severity, message) in &card.diagnostics {
                    let (glyph, color, fill) = match severity {
                        Severity::Error => (icons::ERROR, c.error, Theme::alpha(c.error, 0.10)),
                        Severity::Warning => (icons::WARNING, c.warning, Theme::alpha(c.warning, 0.10)),
                        _ => (icons::INFO, c.primary, Theme::alpha(c.primary, 0.08)),
                    };
                    egui::Frame::NONE.fill(fill).corner_radius(CornerRadius::same(8)).inner_margin(egui::Margin::symmetric(10, 7)).show(ui, |ui| {
                        ui.set_width(inner - 20.0);
                        ui.horizontal_top(|ui| {
                            widgets::icon(ui, glyph, 16.0, color);
                            ui.add(egui::Label::new(egui::RichText::new(message).font(widgets::body()).color(c.on_surface)).wrap());
                        });
                    });
                    ui.add_space(6.0);
                }

                egui::ScrollArea::vertical().id_salt("hover-card-scroll").max_height(330.0).auto_shrink([false, true]).show(ui, |ui| {
                    ui.set_width(inner);
                    if let Some(signature) = &card.signature {
                        code_panel(ui, th, signature, inner);
                        ui.add_space(8.0);
                    }
                    if !card.body.is_empty() {
                        blocks(ui, th, &card.body, inner);
                        ui.add_space(8.0);
                    }
                    if let Some(example) = &card.example {
                        widgets::text(ui, "EXAMPLE", widgets::label_small(), c.primary);
                        ui.add_space(4.0);
                        code_panel(ui, th, example, inner);
                        ui.add_space(8.0);
                    }
                    if card.ai_busy || card.ai.is_some() {
                        egui::Frame::NONE.fill(Theme::alpha(c.tertiary, 0.08)).corner_radius(CornerRadius::same(10)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
                            ui.set_width(inner - 20.0);
                            ui.horizontal(|ui| {
                                widgets::icon(ui, icons::AUTO_AWESOME, 16.0, c.tertiary);
                                widgets::text(ui, "AI explanation", widgets::label_small(), c.tertiary);
                            });
                            ui.add_space(4.0);
                            match &card.ai {
                                Some(Ok(text)) => blocks(ui, th, &crate::core::docs::parse_markdown(text, card.signature.as_ref().map(|s| s.language).unwrap_or(crate::core::syntax::Language::Plain)), inner - 20.0),
                                Some(Err(error)) => {
                                    ui.add(egui::Label::new(egui::RichText::new(error).font(widgets::small()).color(c.error)).wrap());
                                }
                                None => widgets::progress(ui, th, None, inner - 20.0),
                            }
                        });
                        ui.add_space(8.0);
                    }
                });

                if let Some(server) = loading {
                    ui.horizontal(|ui| {
                        ui.add(egui::Spinner::new().size(12.0).color(c.primary));
                        widgets::text(ui, &crate::core::i18n::trf("Fetching from {0}…", &[server]), widgets::small(), c.on_surface_variant);
                    });
                    ui.add_space(8.0);
                }

                // Actions.
                let has_link = card.link.is_some();
                if card.location.is_some() || has_link || can_explain {
                    let (rule, _) = ui.allocate_exact_size(vec2(inner, 1.0), Sense::hover());
                    ui.painter().rect_filled(rule, 0.0, c.outline_variant);
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if let Some((path, line)) = &card.location {
                            let shown = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
                            let label = format!("{}:{line}", shown.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                            if pill_button(ui, th, icons::ARROW_FORWARD, &label).on_hover_text(shown.display().to_string()).clicked() {
                                action = Some(CardAction::GoTo(path.clone(), *line));
                            }
                        }
                        if let Some(link) = &card.link {
                            if pill_button(ui, th, icons::OPEN_IN_NEW, "Documentation").on_hover_text(link).clicked() {
                                ui.ctx().open_url(egui::OpenUrl::new_tab(link));
                            }
                        }
                        if can_explain && card.ai.is_none() && !card.ai_busy && pill_button(ui, th, icons::AUTO_AWESOME, "Explain with AI").clicked() {
                            action = Some(CardAction::Explain);
                        }
                        let text = card.plain_text();
                        if !text.is_empty() && pill_button(ui, th, icons::CONTENT_COPY, "Copy").clicked() {
                            ui.ctx().copy_text(text);
                        }
                    });
                }
            });
        });
    });
    (response.response.rect, action)
}
