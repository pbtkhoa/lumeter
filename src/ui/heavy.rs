use std::fmt::Write as _;
use std::sync::Arc;

use chrono::{DateTime, Datelike, Local, TimeZone};
use egui::emath::GuiRounding;
use egui::{
    Align, CornerRadius, Galley, Label, Layout, Popup, PopupCloseBehavior, Pos2, Rangef, Rect,
    Response, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, Widget, pos2, vec2,
};

use crate::price::CostSummary;
use crate::query::{Filter, HeavyRow, HeavySnapshot, HeavySort, HeavyTab, PeriodSelection};
use crate::ui::filter::filter_button;
use crate::ui::period_segmented_control;
use crate::ui::theme::{self, Palette, TextSize, Weight, text};

const TOP_BAR: f32 = 52.0;
const PAGE_X: f32 = 28.0;
const PAGE_TOP: f32 = 6.0;
const PAGE_BOTTOM: f32 = 24.0;
const BUTTON_GAP: f32 = 8.0;
const SEARCH_WIDTH: f32 = 168.0;

const VTABS_HEIGHT: f32 = 36.0;
const VTABS_GAP: f32 = 22.0;
const ROW_BLEED: f32 = 12.0;

const HEADER_HEIGHT: f32 = 30.0;
const ROW_HEIGHT: f32 = 48.0;
const COL_GAP: f32 = 20.0;
const COL_AGENT_WIDTH: f32 = 104.0;
const COL_COST_WIDTH: f32 = 80.0;
const COL_USAGE_WIDTH: f32 = 72.0;
const COL_ACTIVE_WIDTH: f32 = 92.0;
const COL_DURATION_WIDTH: f32 = 72.0;
const NARROW_CONTENT_THRESHOLD: f32 = 720.0;

const MORE_TOP_GAP: f32 = 12.0;
const MORE_GAP: f32 = 12.0;
const SORT_MENU_WIDTH: f32 = 116.0;
const SORT_OPTION_WIDTH: f32 = 104.0;
const SORT_OPTION_HEIGHT: f32 = 24.0;

#[derive(Clone, Debug, PartialEq)]
pub enum HeavyAction {
    PeriodChanged(PeriodSelection),
    OpenCustomPopover,
    TabChanged(HeavyTab),
    SortChanged(HeavySort),
    ShowMore,
    OpenRow { id: String },
}

#[derive(Clone, Debug)]
pub struct HeavyModel {
    pub tab: HeavyTab,
    pub period: PeriodSelection,
    pub sort: HeavySort,
    pub search: Option<String>,
    pub total_count: usize,
    pub rows: Vec<HeavyRow>,
    pub max_sort_value: f64,
    pub prompts_hidden: bool,
}

impl HeavyModel {
    #[must_use]
    pub fn from_snapshot(
        snapshot: Option<&HeavySnapshot>,
        tab: HeavyTab,
        period: PeriodSelection,
        sort: HeavySort,
    ) -> Self {
        if let Some(snap) = snapshot {
            Self {
                tab: snap.tab,
                period: snap.period.clone(),
                sort: snap.sort,
                search: snap.search.clone(),
                total_count: snap.total_count,
                rows: snap.rows.clone(),
                max_sort_value: snap.max_sort_value,
                prompts_hidden: snap.hidden && snap.tab != HeavyTab::Projects,
            }
        } else {
            Self {
                tab,
                period,
                sort,
                search: None,
                total_count: 0,
                rows: Vec::new(),
                max_sort_value: 0.0,
                prompts_hidden: false,
            }
        }
    }
}

pub struct HeavyTopBarOutput {
    pub action: Option<HeavyAction>,
    pub filter: Response,
    pub hide: Response,
    pub export: Response,
    pub search_changed: bool,
}

pub fn heavy_top_bar(
    ui: &mut Ui,
    palette: &Palette,
    current_period: &PeriodSelection,
    filter: &Filter,
    search_query: &mut String,
    hidden: bool,
) -> HeavyTopBarOutput {
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), TOP_BAR), Sense::hover());
    let title_top = bar.top() + (TOP_BAR - TextSize::Title.line_height()) / 2.0;
    let buttons_top = bar.top() + (TOP_BAR - theme::BUTTON_HEIGHT) / 2.0;
    let content = Rangef::new(bar.left() + PAGE_X, bar.right() - PAGE_X);

    let mut buttons = child(
        ui,
        Rect::from_x_y_ranges(
            content,
            Rangef::new(buttons_top, buttons_top + theme::BUTTON_HEIGHT),
        ),
        Align::Max,
    );
    buttons.spacing_mut().item_spacing = vec2(BUTTON_GAP, 0.0);

    let export = theme::ghost_button(&mut buttons, "Export", palette);
    let hide = theme::hide_toggle(&mut buttons, hidden, palette);
    let search = theme::search_field(
        &mut buttons,
        search_query,
        "Search prompts",
        SEARCH_WIDTH,
        palette,
    );
    let filter = filter_button(&mut buttons, palette, filter);

    let mut action = None;
    if let Some(period_action) = period_segmented_control(&mut buttons, palette, current_period) {
        action = Some(match period_action {
            crate::ui::PeriodControlAction::Changed(p) => HeavyAction::PeriodChanged(p),
            crate::ui::PeriodControlAction::OpenCustom => HeavyAction::OpenCustomPopover,
        });
    }

    let title_right = (buttons.min_rect().left() - BUTTON_GAP).max(content.min);
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(content.min, title_right),
            Rangef::new(title_top, title_top + TextSize::Title.line_height()),
        ),
        Align::Min,
        Label::new(text(
            "Heavy",
            TextSize::Title,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    );

    HeavyTopBarOutput {
        action,
        filter,
        hide,
        export,
        search_changed: search.changed(),
    }
}

pub fn heavy_page(
    ui: &mut Ui,
    palette: &Palette,
    model: &HeavyModel,
    drawer_open: bool,
    selected_id: Option<&str>,
) -> Option<HeavyAction> {
    let mut chosen_action = None;

    ui.add_space(PAGE_TOP);

    let content_x = Rangef::new(
        ui.max_rect().left() + PAGE_X,
        ui.max_rect().right() - PAGE_X,
    );
    let row_x = Rangef::new(content_x.min - ROW_BLEED, content_x.max + ROW_BLEED);

    if let Some(act) = render_view_tabs(ui, palette, model, content_x, row_x, drawer_open) {
        chosen_action = Some(act);
    }

    let columns = TableColumns::compute(content_x, drawer_open);
    if let Some(act) = render_table_header(ui, palette, model, row_x, &columns) {
        chosen_action = Some(act);
    }

    let now = Local::now();
    ScrollArea::vertical()
        .id_salt(("heavy_rows", model.tab as u8))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            for (idx, row) in model.rows.iter().enumerate() {
                let is_selected = selected_id.is_some_and(|id| id == row.id);
                if render_heavy_row(
                    ui,
                    palette,
                    model,
                    row,
                    idx,
                    row_x,
                    &columns,
                    is_selected,
                    now,
                ) {
                    chosen_action = Some(HeavyAction::OpenRow { id: row.id.clone() });
                }
            }

            if let Some(act) = render_footer(ui, palette, model, content_x) {
                chosen_action = Some(act);
            }

            ui.add_space(PAGE_BOTTOM);
        });

    chosen_action
}

struct TableColumns {
    main: Rangef,
    agent: Option<Rangef>,
    cost: Rangef,
    usage: Option<Rangef>,
    active: Option<Rangef>,
    duration: Option<Rangef>,
}

impl TableColumns {
    fn compute(content_x: Rangef, drawer_open: bool) -> Self {
        if drawer_open {
            let cost = Rangef::new(
                (content_x.max - COL_COST_WIDTH).max(content_x.min),
                content_x.max,
            );
            let main = Rangef::new(content_x.min, (cost.min - COL_GAP).max(content_x.min));
            return Self {
                main,
                agent: None,
                cost,
                usage: None,
                active: None,
                duration: None,
            };
        }

        let show_duration = content_x.span() >= NARROW_CONTENT_THRESHOLD;
        let (duration, active_end) = if show_duration {
            let dur = Rangef::new(content_x.max - COL_DURATION_WIDTH, content_x.max);
            (Some(dur), dur.min - COL_GAP)
        } else {
            (None, content_x.max)
        };
        let active = Rangef::new(active_end - COL_ACTIVE_WIDTH, active_end);
        let usage = Rangef::new(active.min - COL_GAP - COL_USAGE_WIDTH, active.min - COL_GAP);
        let cost = Rangef::new(usage.min - COL_GAP - COL_COST_WIDTH, usage.min - COL_GAP);
        let agent = Rangef::new(cost.min - COL_GAP - COL_AGENT_WIDTH, cost.min - COL_GAP);
        let main = Rangef::new(content_x.min, (agent.min - COL_GAP).max(content_x.min));
        Self {
            main,
            agent: Some(agent),
            cost,
            usage: Some(usage),
            active: Some(active),
            duration,
        }
    }
}

fn format_count_summary(model: &HeavyModel) -> String {
    let period_phrase = match model.period {
        PeriodSelection::Today => "today",
        PeriodSelection::Last7Days => "in the last 7 days",
        PeriodSelection::Last30Days => "in the last 30 days",
        PeriodSelection::Custom { .. } => "in selected range",
    };
    let count = model.total_count;
    if let Some(search) = &model.search {
        return match count {
            0 => format!("No Turns match \u{201c}{search}\u{201d} {period_phrase}"),
            1 => format!("1 Turn matches \u{201c}{search}\u{201d} {period_phrase}"),
            _ => format!("{count} Turns match \u{201c}{search}\u{201d} {period_phrase}"),
        };
    }
    let noun = match (model.tab, count) {
        (HeavyTab::Projects, 1) => "Project",
        (HeavyTab::Projects, _) => "Projects",
        (HeavyTab::Sessions, 1) => "Session",
        (HeavyTab::Sessions, _) => "Sessions",
        (HeavyTab::Turns, 1) => "Turn",
        (HeavyTab::Turns, _) => "Turns",
    };
    format!("{count} {noun} {period_phrase}")
}

fn render_view_tabs(
    ui: &mut Ui,
    palette: &Palette,
    model: &HeavyModel,
    content_x: Rangef,
    row_x: Rangef,
    drawer_open: bool,
) -> Option<HeavyAction> {
    let (vtabs_rect, _) = ui.allocate_exact_size(vec2(row_x.span(), VTABS_HEIGHT), Sense::hover());
    let baseline_y = vtabs_rect.bottom() - 1.0;
    theme::hairline_at(ui.painter(), row_x, baseline_y, palette.line);

    let mut action = None;
    let mut cur_x = content_x.min;
    let text_top = vtabs_rect.bottom() - 10.0 - TextSize::Body.line_height();

    for tab in [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns] {
        let is_sel = model.tab == tab;
        let label = tab.label();
        let probe = galley(
            ui,
            text(
                label,
                TextSize::Body,
                if is_sel {
                    Weight::Semibold
                } else {
                    Weight::Medium
                },
                palette.text,
            ),
        );
        let width = probe.size().x;
        let tab_rect = Rect::from_x_y_ranges(
            Rangef::new(cur_x, cur_x + width),
            Rangef::new(vtabs_rect.top(), baseline_y),
        );
        let resp = ui.allocate_rect(tab_rect, Sense::click());
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Tab, true, is_sel, label));
        if resp.clicked() && !is_sel {
            action = Some(HeavyAction::TabChanged(tab));
        }

        let color = if is_sel || resp.hovered() {
            palette.text
        } else {
            palette.text_2
        };
        let label_galley = galley(
            ui,
            text(
                label,
                TextSize::Body,
                if is_sel {
                    Weight::Semibold
                } else {
                    Weight::Medium
                },
                color,
            ),
        );
        ui.painter()
            .galley(pos2(cur_x, text_top), label_galley, color);

        if is_sel {
            let underline = Rect::from_x_y_ranges(
                Rangef::new(cur_x, cur_x + width),
                Rangef::new(baseline_y - 1.0, baseline_y + 1.0),
            );
            ui.painter()
                .rect_filled(underline, CornerRadius::ZERO, palette.ink);
        }

        cur_x += width + VTABS_GAP;
    }

    if !drawer_open {
        let summary = format_count_summary(model);
        let summary_galley = galley(
            ui,
            text(&summary, TextSize::Small, Weight::Regular, palette.text_3),
        );
        if content_x.max - cur_x > summary_galley.size().x + 16.0 {
            let summary_top = vtabs_rect.bottom() - 10.0 - TextSize::Small.line_height();
            galley_at(
                ui,
                pos2(content_x.max - summary_galley.size().x, summary_top),
                summary_galley,
            );
        }
    }

    action
}

#[allow(clippy::too_many_lines)]
fn render_table_header(
    ui: &mut Ui,
    palette: &Palette,
    model: &HeavyModel,
    row_x: Rangef,
    columns: &TableColumns,
) -> Option<HeavyAction> {
    let (head_rect, _) = ui.allocate_exact_size(vec2(row_x.span(), HEADER_HEIGHT), Sense::hover());
    let mid_y = head_rect.top() + (HEADER_HEIGHT - TextSize::Caption.line_height()) / 2.0;
    let mut action = None;

    let draw_left_header = |ui: &mut Ui, range: Rangef, label: &str| {
        let g = galley(
            ui,
            text(label, TextSize::Caption, Weight::Medium, palette.text_3),
        );
        galley_at(ui, pos2(range.min, mid_y), g);
    };

    draw_left_header(ui, columns.main, model.tab.column_label());
    if let Some(agent_range) = columns.agent {
        draw_left_header(ui, agent_range, "Agent");
    }

    let draw_sortable_right = |ui: &mut Ui, range: Rangef, label: &str, sorted: bool| -> Response {
        let text_g = galley(
            ui,
            text(label, TextSize::Caption, Weight::Medium, palette.text_3),
        );
        let arrow_g = if sorted {
            Some(galley(
                ui,
                text("▼", TextSize::Caption, Weight::Medium, palette.text_3),
            ))
        } else {
            None
        };
        let arrow_extra = arrow_g.as_ref().map_or(0.0, |a| a.size().x + 4.0);
        let total_w = text_g.size().x + arrow_extra;
        let hit_rect = Rect::from_x_y_ranges(
            Rangef::new((range.max - total_w - 4.0).min(range.min), range.max),
            head_rect.y_range(),
        );
        let resp = ui.allocate_rect(hit_rect, Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::Role::Button, true, format!("Sort by {label}"))
        });

        let color = if resp.hovered() || sorted {
            palette.text_2
        } else {
            palette.text_3
        };
        let text_g = galley(ui, text(label, TextSize::Caption, Weight::Medium, color));
        let label_x = range.max - text_g.size().x;
        if let Some(a_g) = arrow_g {
            let arrow_x = label_x - 4.0 - a_g.size().x;
            ui.painter().galley(pos2(arrow_x, mid_y), a_g, color);
        }
        ui.painter().galley(pos2(label_x, mid_y), text_g, color);
        resp
    };

    let cost_resp = draw_sortable_right(ui, columns.cost, "Cost", model.sort == HeavySort::Cost);
    if cost_resp.clicked() && model.sort != HeavySort::Cost {
        action = Some(HeavyAction::SortChanged(HeavySort::Cost));
    }

    if let Some(usage_range) = columns.usage {
        let usage_resp = draw_sortable_right(
            ui,
            usage_range,
            model.sort.usage_header_label(),
            model.sort.is_usage(),
        );
        if let Some(sort) = render_usage_sort_menu(ui, palette, model.sort, &usage_resp) {
            action = Some(HeavyAction::SortChanged(sort));
        }
    }

    if let Some(active_range) = columns.active {
        let active_resp = draw_sortable_right(
            ui,
            active_range,
            "Active Duration",
            model.sort == HeavySort::ActiveDuration,
        );
        if active_resp.clicked() && model.sort != HeavySort::ActiveDuration {
            action = Some(HeavyAction::SortChanged(HeavySort::ActiveDuration));
        }
        active_resp.on_hover_text("Time spent working; gaps over 5 minutes count as waiting.");
    }

    if let Some(dur_range) = columns.duration {
        let dur_resp =
            draw_sortable_right(ui, dur_range, "Duration", model.sort == HeavySort::Duration);
        if dur_resp.clicked() && model.sort != HeavySort::Duration {
            action = Some(HeavyAction::SortChanged(HeavySort::Duration));
        }
    }

    theme::hairline_at(ui.painter(), row_x, head_rect.bottom() - 1.0, palette.line);

    action
}

fn render_usage_sort_menu(
    ui: &Ui,
    palette: &Palette,
    current_sort: HeavySort,
    usage_resp: &Response,
) -> Option<HeavySort> {
    let mut chosen = None;
    Popup::menu(usage_resp)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .frame(
            egui::Frame::popup(ui.style())
                .fill(palette.bg)
                .stroke(Stroke::new(theme::HAIRLINE, palette.line_strong))
                .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS)),
        )
        .show(|ui| {
            ui.set_min_width(SORT_MENU_WIDTH);
            let options = [
                (HeavySort::UsageTotal, "Total"),
                (HeavySort::UsageInput, "Input"),
                (HeavySort::UsageOutput, "Output"),
                (HeavySort::UsageCacheRead, "Cache read"),
                (HeavySort::UsageCacheWrite, "Cache write"),
            ];
            for (opt_sort, opt_label) in options {
                let is_sel = current_sort == opt_sort;
                let weight = if is_sel {
                    Weight::Semibold
                } else {
                    Weight::Regular
                };
                let color = if is_sel { palette.text } else { palette.text_2 };
                let btn = ui.add(
                    egui::Button::new(text(opt_label, TextSize::Small, weight, color))
                        .frame(false)
                        .min_size(vec2(SORT_OPTION_WIDTH, SORT_OPTION_HEIGHT)),
                );
                if btn.clicked() && current_sort != opt_sort {
                    chosen = Some(opt_sort);
                }
            }
        });
    chosen
}

fn format_turn_time(ts_ms: i64, now: DateTime<Local>) -> String {
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let today = now.date_naive();
    let d = dt.date_naive();
    if d == today {
        format!("today {}", dt.format("%H:%M"))
    } else if d < today && (today - d).num_days() <= 6 {
        dt.format("%a %H:%M").to_string()
    } else {
        format!("{} {}", d.day(), dt.format("%b %Y"))
    }
}

fn format_unpriced_tooltip(row: &HeavyRow) -> String {
    let mut out = String::from("Partly priced — unpriced models:");
    for entry in &row.unpriced_models {
        let _ = write!(
            out,
            "\n{}: {}",
            entry.model,
            theme::format_tokens(entry.tokens)
        );
    }
    out
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::too_many_lines
)]
fn render_heavy_row(
    ui: &mut Ui,
    palette: &Palette,
    model: &HeavyModel,
    row: &HeavyRow,
    idx: usize,
    row_x: Rangef,
    columns: &TableColumns,
    is_selected: bool,
    now: DateTime<Local>,
) -> bool {
    let clickable = matches!(model.tab, HeavyTab::Sessions | HeavyTab::Turns);
    let sense = if clickable {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (_, slot) = ui.allocate_space(vec2(row_x.span(), ROW_HEIGHT));
    let row_rect = Rect::from_x_y_ranges(row_x, slot.y_range());
    let resp = ui.interact(
        row_rect,
        ui.scope_id().with(("heavy_row", row.id.as_str())),
        sense,
    );

    let cost_str = row.cost.format_tray();
    let usage_str = theme::format_tokens(row.usage.total_tokens());
    let active_str = theme::format_duration(row.active_duration_ms.cast_signed());
    let dur_str = theme::format_duration(row.duration_ms.cast_signed());

    resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            if clickable {
                egui::Role::Button
            } else {
                egui::Role::Row
            },
            true,
            format!(
                "{} — {}, {}, {}, {}, {}",
                row.title, row.subtitle, row.agent, cost_str, usage_str, active_str
            ),
        )
    });

    if !ui.is_rect_visible(row_rect) {
        return clickable && resp.clicked();
    }

    if is_selected {
        ui.painter().rect_filled(
            row_rect.round_to_pixels(ui.painter().pixels_per_point()),
            CornerRadius::ZERO,
            palette.raised,
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(
            row_rect.round_to_pixels(ui.painter().pixels_per_point()),
            CornerRadius::ZERO,
            palette.hover,
        );
    }

    let line1_top = row_rect.top() + 7.0;
    let line2_top = line1_top + TextSize::Body.line_height() + 2.0;

    if model.tab == HeavyTab::Turns
        && let Some(ts_ms) = row.timestamp_ms
    {
        let time_str = format_turn_time(ts_ms, now);
        let time_g = galley(
            ui,
            text(&time_str, TextSize::Small, Weight::Regular, palette.text_3),
        );
        let title_probe = galley(
            ui,
            text(&row.title, TextSize::Body, Weight::Semibold, palette.text),
        );
        let time_w = time_g.size().x;
        let max_title_w = (columns.main.span() - time_w - 8.0).max(0.0);
        let used_title_w = title_probe.size().x.min(max_title_w);

        place(
            ui,
            Rect::from_x_y_ranges(
                Rangef::new(columns.main.min, columns.main.min + used_title_w),
                Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
            ),
            Align::Min,
            Label::new(text(
                &row.title,
                TextSize::Body,
                Weight::Semibold,
                palette.text,
            ))
            .truncate(),
        );
        let time_x = columns.main.min + used_title_w + 8.0;
        let time_top = line1_top + (TextSize::Body.line_height() - TextSize::Small.line_height());
        galley_at(ui, pos2(time_x, time_top), time_g);
    } else {
        place(
            ui,
            Rect::from_x_y_ranges(
                columns.main,
                Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
            ),
            Align::Min,
            Label::new(text(
                &row.title,
                TextSize::Body,
                Weight::Semibold,
                palette.text,
            ))
            .truncate(),
        );
    }

    place(
        ui,
        Rect::from_x_y_ranges(
            columns.main,
            Rangef::new(line2_top, line2_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            &row.subtitle,
            TextSize::Small,
            Weight::Regular,
            if model.prompts_hidden {
                palette.text_3
            } else {
                palette.text_2
            },
        ))
        .truncate(),
    );

    if let Some(agent_range) = columns.agent {
        let agent_dot_y = row_rect.top() + (ROW_HEIGHT - theme::DOT_SIZE) / 2.0;
        theme::dot(
            &mut child(
                ui,
                Rect::from_min_size(
                    pos2(agent_range.min, agent_dot_y),
                    Vec2::splat(theme::DOT_SIZE),
                ),
                Align::Min,
            ),
            theme::agent_color(palette, &row.agent),
        );
        let agent_label = if row.agent_count > 1 {
            format!("{} Agents", row.agent_count)
        } else {
            row.agent.clone()
        };
        let agent_text_top = row_rect.top() + (ROW_HEIGHT - TextSize::Small.line_height()) / 2.0;
        let agent_text_rect = Rect::from_x_y_ranges(
            Rangef::new(
                (agent_range.min + theme::DOT_SIZE + 6.0).min(agent_range.max),
                agent_range.max,
            ),
            Rangef::new(
                agent_text_top,
                agent_text_top + TextSize::Small.line_height(),
            ),
        );
        let agent_resp = place(
            ui,
            agent_text_rect,
            Align::Min,
            Label::new(text(
                &agent_label,
                TextSize::Small,
                Weight::Regular,
                palette.text,
            ))
            .truncate(),
        );
        if row.agent_count > 1 && !row.agents.is_empty() {
            agent_resp.on_hover_text(row.agents.join(", "));
        }
    }

    let draw_number_cell =
        |ui: &mut Ui, range: Rangef, val: &str, weight: Weight, is_sorted: bool| {
            let ratio = if is_sorted && model.max_sort_value > 0.0 {
                row.sort_metric(model.sort)
                    .map_or(0.0, |v| (v / model.max_sort_value).clamp(0.0, 1.0))
            } else {
                0.0
            };
            let has_bar = ratio > 0.0;
            let text_top = if has_bar {
                row_rect.top() + (ROW_HEIGHT - TextSize::Body.line_height() - 6.0) / 2.0
            } else {
                row_rect.top() + (ROW_HEIGHT - TextSize::Body.line_height()) / 2.0
            };
            let g = galley(ui, text(val, TextSize::Body, weight, palette.text));
            galley_at(ui, pos2(range.max - g.size().x, text_top), g);

            if has_bar {
                let bar_w = (ratio as f32 * range.span()).max(1.0);
                let bar_top = text_top + TextSize::Body.line_height() + 4.0;
                let bar_rect =
                    Rect::from_min_size(pos2(range.max - bar_w, bar_top), vec2(bar_w, 2.0))
                        .round_to_pixels(ui.painter().pixels_per_point());
                ui.painter()
                    .rect_filled(bar_rect, CornerRadius::ZERO, palette.text_3);
            }
        };

    draw_number_cell(
        ui,
        columns.cost,
        &cost_str,
        Weight::Semibold,
        model.sort == HeavySort::Cost,
    );
    if matches!(row.cost, CostSummary::Partial(_)) && !row.unpriced_models.is_empty() {
        let cost_hit = ui.interact(
            Rect::from_x_y_ranges(columns.cost, row_rect.y_range()),
            ui.scope_id().with(("heavy_cost_tip", idx)),
            Sense::hover(),
        );
        cost_hit.on_hover_text(format_unpriced_tooltip(row));
    }

    if let Some(usage_range) = columns.usage {
        draw_number_cell(
            ui,
            usage_range,
            &usage_str,
            Weight::Regular,
            model.sort.is_usage(),
        );
    }
    if let Some(active_range) = columns.active {
        draw_number_cell(
            ui,
            active_range,
            &active_str,
            Weight::Regular,
            model.sort == HeavySort::ActiveDuration,
        );
    }
    if let Some(dur_range) = columns.duration {
        draw_number_cell(
            ui,
            dur_range,
            &dur_str,
            Weight::Regular,
            model.sort == HeavySort::Duration,
        );
    }

    theme::hairline_at(ui.painter(), row_x, row_rect.bottom() - 1.0, palette.line);

    clickable && resp.clicked()
}

fn render_footer(
    ui: &mut Ui,
    palette: &Palette,
    model: &HeavyModel,
    content_x: Rangef,
) -> Option<HeavyAction> {
    let mut action = None;
    ui.add_space(MORE_TOP_GAP);
    let shown = model.rows.len();
    let total = model.total_count;
    let footer_rect = Rect::from_x_y_ranges(
        content_x,
        Rangef::new(ui.cursor().top(), ui.cursor().top() + theme::BUTTON_HEIGHT),
    );
    let (_, _) =
        ui.allocate_exact_size(vec2(content_x.span(), theme::BUTTON_HEIGHT), Sense::hover());

    let mut row_ui = child(ui, footer_rect, Align::Min);
    row_ui.spacing_mut().item_spacing = vec2(MORE_GAP, 0.0);

    if shown < total {
        if theme::outline_button(&mut row_ui, "Show 50 more", palette).clicked() {
            action = Some(HeavyAction::ShowMore);
        }
        let label_g = galley(
            &row_ui,
            text(
                format!("Showing {shown} of {total}"),
                TextSize::Small,
                Weight::Regular,
                palette.text_3,
            ),
        );
        let text_top = footer_rect.top() + (theme::BUTTON_HEIGHT - label_g.size().y) / 2.0;
        let label_left = row_ui.cursor().left();
        galley_at(&mut row_ui, pos2(label_left, text_top), label_g);
    } else if total > 0 {
        let label_g = galley(
            &row_ui,
            text(
                format!("Showing {shown} of {total}"),
                TextSize::Small,
                Weight::Regular,
                palette.text_3,
            ),
        );
        let text_top = footer_rect.top() + (theme::BUTTON_HEIGHT - label_g.size().y) / 2.0;
        galley_at(&mut row_ui, pos2(content_x.min, text_top), label_g);
    }

    action
}

fn galley_at(ui: &mut Ui, pos: Pos2, galley: Arc<Galley>) -> Response {
    let rect = Rect::from_min_size(pos, galley.size());
    place(ui, rect, Align::Min, Label::new(galley))
}

fn galley(ui: &Ui, rich: egui::RichText) -> Arc<Galley> {
    theme::galley(ui, rich)
}

fn child(ui: &mut Ui, rect: Rect, align: Align) -> Ui {
    let layout = if align == Align::Max {
        Layout::right_to_left(Align::Min)
    } else {
        Layout::left_to_right(Align::Min)
    };
    ui.new_child(UiBuilder::new().max_rect(rect).layout(layout))
}

fn place(ui: &mut Ui, rect: Rect, align: Align, widget: impl Widget) -> Response {
    child(ui, rect, align).add(widget)
}
