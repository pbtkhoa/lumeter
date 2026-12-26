use egui::emath::GuiRounding;
use egui::{
    Align, Color32, CornerRadius, Galley, Label, Layout, Pos2, Rangef, Rect, Response, ScrollArea,
    Sense, Stroke, Ui, UiBuilder, Vec2, Widget, pos2, vec2,
};
use std::sync::Arc;

use crate::price::CostSummary;
use crate::query::{
    AgentHistoryRow, ChartBucket, DeltaResult, Filter, HistoryMeasure, HistorySnapshot,
    PeriodSelection,
};
use crate::ui::filter::filter_button;
use crate::ui::period_segmented_control;
use crate::ui::theme::{self, Palette, TextSize, Weight, text};

const TOP_BAR: f32 = 52.0;
const PAGE_X: f32 = 28.0;
const PAGE_TOP: f32 = 6.0;
const PAGE_BOTTOM: f32 = 24.0;
const BUTTON_GAP: f32 = 8.0;

const TOTALS_HEIGHT: f32 = 64.0;
const TOTALS_GAP: f32 = 20.0;
const TOTAL_PADDING_RIGHT: f32 = 28.0;

const CHART_TOP_GAP: f32 = 18.0;
const CHART_HEIGHT: f32 = 204.0;
const CHART_LEFT_AXIS: f32 = 40.0;
const CHART_BOTTOM_AXIS: f32 = 22.0;
const CHART_TOP_MARGIN: f32 = 6.0;

const TABLE_TOP_GAP: f32 = 14.0;
const TABLE_HEADER_HEIGHT: f32 = 30.0;
const TABLE_ROW_HEIGHT: f32 = 36.0;
const COL_COST_WIDTH: f32 = 110.0;
const COL_USAGE_WIDTH: f32 = 110.0;
const COL_ACTIVE_WIDTH: f32 = 130.0;
const COL_SESSIONS_WIDTH: f32 = 90.0;

#[derive(Clone, Debug, PartialEq)]
pub enum HistoryAction {
    PeriodChanged(PeriodSelection),
    MeasureChanged(HistoryMeasure),
    OpenCustomPopover,
}

#[derive(Clone, Debug)]
pub struct HistoryModel {
    pub period: PeriodSelection,
    pub measure: HistoryMeasure,
    pub total_cost: CostSummary,
    pub cost_delta: DeltaResult,
    pub total_usage: crate::model::Usage,
    pub usage_delta: DeltaResult,
    pub total_active_duration_ms: u64,
    pub duration_delta: DeltaResult,
    pub comparison_label: String,
    pub chart_buckets: Vec<ChartBucket>,
    pub agent_rows: Vec<AgentHistoryRow>,
    pub scan_progress: Option<f32>,
}

impl HistoryModel {
    #[must_use]
    pub fn with_scan_progress(mut self, scan_progress: Option<f32>) -> Self {
        self.scan_progress = scan_progress;
        self
    }

    #[must_use]
    pub fn from_snapshot(
        snapshot: Option<&HistorySnapshot>,
        period: PeriodSelection,
        measure: HistoryMeasure,
    ) -> Self {
        if let Some(snap) = snapshot {
            Self {
                period: snap.period.clone(),
                measure,
                total_cost: snap.total_cost.clone(),
                cost_delta: snap.cost_delta.clone(),
                total_usage: snap.total_usage,
                usage_delta: snap.usage_delta.clone(),
                total_active_duration_ms: snap.total_active_duration_ms,
                duration_delta: snap.duration_delta.clone(),
                comparison_label: snap.comparison_label.clone(),
                chart_buckets: snap.chart_buckets.clone(),
                agent_rows: snap.agent_rows.clone(),
                scan_progress: None,
            }
        } else {
            Self {
                period,
                measure,
                total_cost: CostSummary::Known(0.0),
                cost_delta: DeltaResult::NotEnoughData,
                total_usage: crate::model::Usage::default(),
                usage_delta: DeltaResult::NotEnoughData,
                total_active_duration_ms: 0,
                duration_delta: DeltaResult::NotEnoughData,
                comparison_label: "against previous period".to_string(),
                chart_buckets: Vec::new(),
                agent_rows: vec![
                    AgentHistoryRow {
                        agent: "Claude Code".to_string(),
                        cost: CostSummary::Known(0.0),
                        unpriced_models: Vec::new(),
                        usage: crate::model::Usage::default(),
                        active_duration_ms: 0,
                        sessions_count: 0,
                    },
                    AgentHistoryRow {
                        agent: "Codex CLI".to_string(),
                        cost: CostSummary::Known(0.0),
                        unpriced_models: Vec::new(),
                        usage: crate::model::Usage::default(),
                        active_duration_ms: 0,
                        sessions_count: 0,
                    },
                    AgentHistoryRow {
                        agent: "Antigravity".to_string(),
                        cost: CostSummary::Known(0.0),
                        unpriced_models: Vec::new(),
                        usage: crate::model::Usage::default(),
                        active_duration_ms: 0,
                        sessions_count: 0,
                    },
                ],
                scan_progress: None,
            }
        }
    }
}

pub struct HistoryTopBarOutput {
    pub action: Option<HistoryAction>,
    pub filter: Response,
    pub hide: Response,
    pub export: Response,
}

pub fn history_top_bar(
    ui: &mut Ui,
    palette: &Palette,
    current_period: &PeriodSelection,
    filter: &Filter,
    hidden: bool,
) -> HistoryTopBarOutput {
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
    let filter = filter_button(&mut buttons, palette, filter);

    let mut action = None;
    if let Some(period_action) = period_segmented_control(&mut buttons, palette, current_period) {
        action = Some(match period_action {
            crate::ui::PeriodControlAction::Changed(p) => HistoryAction::PeriodChanged(p),
            crate::ui::PeriodControlAction::OpenCustom => HistoryAction::OpenCustomPopover,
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
            "History",
            TextSize::Title,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    );

    HistoryTopBarOutput {
        action,
        filter,
        hide,
        export,
    }
}

pub fn history_page(ui: &mut Ui, palette: &Palette, model: &HistoryModel) -> Option<HistoryAction> {
    let mut chosen_action = None;

    let scan_line = Rect::from_x_y_ranges(
        Rangef::new(
            ui.max_rect().left() + PAGE_X,
            ui.max_rect().right() - PAGE_X,
        ),
        Rangef::new(ui.cursor().top(), ui.cursor().top() + 2.0),
    );

    ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(PAGE_TOP);

            let content_x = Rangef::new(
                ui.max_rect().left() + PAGE_X,
                ui.max_rect().right() - PAGE_X,
            );

            if let Some(act) = render_totals(ui, palette, model, content_x) {
                chosen_action = Some(act);
            }

            ui.add_space(CHART_TOP_GAP);

            render_chart(ui, palette, model, content_x);

            ui.add_space(TABLE_TOP_GAP);

            render_agent_table(ui, palette, model, content_x);

            ui.add_space(PAGE_BOTTOM);
        });

    if let Some(fraction) = model.scan_progress {
        ui.painter()
            .rect_filled(scan_line, CornerRadius::ZERO, palette.line_strong);
        let fill = Rect::from_min_size(
            scan_line.min,
            vec2(scan_line.width() * fraction.clamp(0.0, 1.0), 2.0),
        );
        ui.painter()
            .rect_filled(fill, CornerRadius::ZERO, palette.text_2);
    }

    chosen_action
}

fn render_totals(
    ui: &mut Ui,
    palette: &Palette,
    model: &HistoryModel,
    content_x: Rangef,
) -> Option<HistoryAction> {
    let top = ui.cursor().top();
    let (totals_rect, _) =
        ui.allocate_exact_size(vec2(content_x.span(), TOTALS_HEIGHT), Sense::hover());

    let baseline_y = totals_rect.bottom() - 1.0;
    theme::hairline_at(ui.painter(), content_x, baseline_y, palette.line);

    let mut action = None;
    let mut cur_x = content_x.min;

    let items = [
        (
            HistoryMeasure::Cost,
            "Cost",
            model.total_cost.format_tray(),
            &model.cost_delta,
        ),
        (
            HistoryMeasure::Usage,
            "Usage",
            theme::format_tokens(model.total_usage.total_tokens()),
            &model.usage_delta,
        ),
        (
            HistoryMeasure::ActiveDuration,
            "Active Duration",
            theme::format_duration(model.total_active_duration_ms.cast_signed()),
            &model.duration_delta,
        ),
    ];

    for (measure, caption, val_str, delta) in items {
        let is_sel = model.measure == measure;
        let delta_str = if is_sel {
            delta.format_with_comparison(&model.comparison_label)
        } else {
            delta.format_short()
        };

        let cap_galley = galley(
            ui,
            text(caption, TextSize::Small, Weight::Regular, palette.text_3),
        );
        let val_galley = galley(
            ui,
            text(
                &val_str,
                TextSize::Figure,
                Weight::Semibold,
                if is_sel { palette.text } else { palette.text_2 },
            ),
        );
        let delta_galley = galley(
            ui,
            text(&delta_str, TextSize::Small, Weight::Regular, palette.text_3),
        );

        let width = cap_galley
            .size()
            .x
            .max(val_galley.size().x)
            .max(delta_galley.size().x)
            + TOTAL_PADDING_RIGHT;

        let item_rect = Rect::from_x_y_ranges(
            Rangef::new(cur_x, cur_x + width),
            Rangef::new(top, baseline_y),
        );

        let resp = ui.allocate_rect(item_rect, Sense::click());
        resp.widget_info(|| {
            egui::WidgetInfo::selected(
                egui::Role::Tab,
                true,
                is_sel,
                format!("{caption}: {val_str}, {delta_str}"),
            )
        });
        if resp.clicked() && !is_sel {
            action = Some(HistoryAction::MeasureChanged(measure));
        }

        let cap_top = top;
        let val_top = cap_top + TextSize::Small.line_height();
        let delta_top = val_top + TextSize::Figure.line_height();

        ui.painter()
            .galley(pos2(cur_x, cap_top), cap_galley, palette.text_3);
        ui.painter().galley(
            pos2(cur_x, val_top),
            val_galley,
            if is_sel { palette.text } else { palette.text_2 },
        );
        ui.painter()
            .galley(pos2(cur_x, delta_top), delta_galley, palette.text_3);

        if is_sel {
            let underline_rect = Rect::from_x_y_ranges(
                Rangef::new(cur_x, cur_x + width - TOTAL_PADDING_RIGHT),
                Rangef::new(baseline_y - 1.0, baseline_y + 1.0),
            );
            ui.painter()
                .rect_filled(underline_rect, CornerRadius::ZERO, palette.ink);
        }

        cur_x += width + TOTALS_GAP;
    }

    action
}

fn nice_chart_scale(max_val: f64, measure: HistoryMeasure) -> f64 {
    if measure == HistoryMeasure::ActiveDuration {
        if max_val <= 0.0 {
            return 3.0 * 3_600_000.0;
        }
        let nice_ms: [f64; 18] = [
            3.0 * 60_000.0,
            6.0 * 60_000.0,
            9.0 * 60_000.0,
            15.0 * 60_000.0,
            30.0 * 60_000.0,
            45.0 * 60_000.0,
            60.0 * 60_000.0,
            90.0 * 60_000.0,
            3.0 * 3_600_000.0,
            6.0 * 3_600_000.0,
            9.0 * 3_600_000.0,
            12.0 * 3_600_000.0,
            15.0 * 3_600_000.0,
            18.0 * 3_600_000.0,
            24.0 * 3_600_000.0,
            30.0 * 3_600_000.0,
            45.0 * 3_600_000.0,
            60.0 * 3_600_000.0,
        ];
        for candidate in nice_ms {
            if candidate >= max_val {
                return candidate;
            }
        }
        let hours = (max_val / 3_600_000.0).ceil();
        let step_hours = ((hours / 3.0).ceil() * 3.0).max(3.0);
        return step_hours * 3_600_000.0;
    }

    if max_val <= 0.0 {
        return 30.0;
    }
    let nice_multipliers = [
        3.0, 6.0, 9.0, 12.0, 15.0, 18.0, 24.0, 30.0, 45.0, 60.0, 75.0, 90.0, 120.0, 150.0, 240.0,
        300.0, 450.0, 600.0, 750.0, 900.0,
    ];

    let mut exponent = 1.0;
    while max_val > 900.0 * exponent {
        exponent *= 10.0;
    }
    while max_val < 3.0 * exponent && exponent > 0.001 {
        exponent /= 10.0;
    }

    for &base in &nice_multipliers {
        let candidate = base * exponent;
        if candidate >= max_val {
            return candidate;
        }
    }

    (max_val * 1.2).ceil()
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_scale_label(val: f64, step: f64, measure: HistoryMeasure) -> String {
    match measure {
        HistoryMeasure::Cost => {
            let whole_steps = (step - step.round()).abs() < 0.005;
            if val > 0.0 && !whole_steps {
                format!("${val:.2}")
            } else {
                format!("${:.0}", val.round())
            }
        }
        HistoryMeasure::Usage => {
            let tokens = val.round() as u64;
            let full = theme::format_tokens(tokens);
            full.strip_suffix(" tok").unwrap_or(&full).to_string()
        }
        HistoryMeasure::ActiveDuration => {
            let ms = val.round() as i64;
            if ms == 0 {
                "0m".to_string()
            } else {
                let total_min = ms / 60_000;
                if total_min >= 60 && total_min % 60 == 0 {
                    format!("{}h", total_min / 60)
                } else {
                    theme::format_duration(ms)
                }
            }
        }
    }
}

#[allow(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]
fn render_chart(ui: &mut Ui, palette: &Palette, model: &HistoryModel, content_x: Rangef) {
    let (chart_rect, chart_resp) =
        ui.allocate_exact_size(vec2(content_x.span(), CHART_HEIGHT), Sense::hover());
    chart_resp.widget_info(|| {
        egui::WidgetInfo::labeled(
            egui::Role::Image,
            true,
            format!(
                "{} bar chart by period and agent",
                match model.measure {
                    HistoryMeasure::Cost => "Cost",
                    HistoryMeasure::Usage => "Usage",
                    HistoryMeasure::ActiveDuration => "Active Duration",
                }
            ),
        )
    });

    let plot_left = chart_rect.left() + CHART_LEFT_AXIS;
    let plot_right = chart_rect.right();
    let plot_top = chart_rect.top() + CHART_TOP_MARGIN;
    let plot_bottom = chart_rect.bottom() - CHART_BOTTOM_AXIS;
    let plot_height = plot_bottom - plot_top;
    let plot_width = plot_right - plot_left;

    let mut raw_max = 0.0f64;
    for b in &model.chart_buckets {
        let total = match model.measure {
            HistoryMeasure::Cost => b.claude_cost + b.codex_cost + b.antigravity_cost,
            HistoryMeasure::Usage => {
                (b.claude_tokens + b.codex_tokens + b.antigravity_tokens) as f64
            }
            HistoryMeasure::ActiveDuration => {
                (b.claude_active_ms + b.codex_active_ms + b.antigravity_active_ms) as f64
            }
        };
        raw_max = raw_max.max(total);
    }

    let max_scale = nice_chart_scale(raw_max, model.measure);

    let grid_lines: Vec<(f32, Color32, Arc<Galley>)> = [0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]
        .into_iter()
        .map(|fraction| {
            let y = (plot_bottom - (fraction as f32 * plot_height)).round();
            let is_base = fraction == 0.0;
            let stroke_color = if is_base {
                palette.line_strong
            } else {
                palette.line
            };
            let val = fraction * max_scale;
            let label = format_scale_label(val, max_scale / 3.0, model.measure);
            let g = galley(
                ui,
                text(&label, TextSize::Caption, Weight::Regular, palette.text_3),
            );
            (y, stroke_color, g)
        })
        .collect();

    let x_labels: Vec<Arc<Galley>> = model
        .chart_buckets
        .iter()
        .map(|b| {
            let label_weight = if b.is_now {
                Weight::Semibold
            } else {
                Weight::Regular
            };
            let label_color = if b.is_now {
                palette.text
            } else {
                palette.text_3
            };
            galley(
                ui,
                text(&b.label, TextSize::Caption, label_weight, label_color),
            )
        })
        .collect();

    let mut label_placements: Vec<(Pos2, Arc<Galley>)> = Vec::new();

    for (y, stroke_color, g) in grid_lines {
        ui.painter().line_segment(
            [pos2(plot_left, y), pos2(plot_right, y)],
            Stroke::new(1.0, stroke_color),
        );
        let label_pos = pos2(plot_left - 8.0 - g.size().x, y - g.size().y / 2.0);
        label_placements.push((label_pos, g));
    }

    let num_buckets = model.chart_buckets.len();
    if num_buckets == 0 {
        for (pos, g) in label_placements {
            galley_at(ui, pos, g);
        }
        return;
    }

    let step = plot_width / num_buckets as f32;
    let bar_width = if num_buckets == 7 {
        44.0f32
    } else {
        (step - 4.0).clamp(4.0, 44.0)
    };

    let now_reserve_range = model
        .chart_buckets
        .iter()
        .enumerate()
        .find(|(_, b)| b.is_now)
        .map(|(idx, _)| {
            let cx = plot_left + (idx as f32 + 0.5) * step;
            let w = x_labels[idx].size().x;
            Rangef::new(cx - w / 2.0 - 6.0, cx + w / 2.0 + 6.0)
        });

    let mut last_label_right = f32::NEG_INFINITY;

    for (i, b) in model.chart_buckets.iter().enumerate() {
        let center_x = plot_left + (i as f32 + 0.5) * step;
        let left_x = (center_x - bar_width / 2.0).round();
        let right_x = left_x + bar_width;

        let (v_claude, v_codex, v_antigravity) = match model.measure {
            HistoryMeasure::Cost => (b.claude_cost, b.codex_cost, b.antigravity_cost),
            HistoryMeasure::Usage => (
                b.claude_tokens as f64,
                b.codex_tokens as f64,
                b.antigravity_tokens as f64,
            ),
            HistoryMeasure::ActiveDuration => (
                b.claude_active_ms as f64,
                b.codex_active_ms as f64,
                b.antigravity_active_ms as f64,
            ),
        };

        let to_height = |v: f64| -> f32 {
            if v > 0.0 {
                let h = ((v / max_scale) * f64::from(plot_height)) as f32;
                h.max(2.0)
            } else {
                0.0
            }
        };

        let h_claude = to_height(v_claude);
        let h_codex = to_height(v_codex);
        let h_ag = to_height(v_antigravity);

        let mut cur_y = plot_bottom;

        if h_claude > 0.0 {
            let rect = Rect::from_min_max(pos2(left_x, cur_y - h_claude), pos2(right_x, cur_y));
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, palette.claude);
            cur_y -= h_claude;
        }

        if h_codex > 0.0 {
            let rect = Rect::from_min_max(pos2(left_x, cur_y - h_codex), pos2(right_x, cur_y));
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, palette.codex);
            cur_y -= h_codex;
        }

        if h_ag > 0.0 {
            let rect = Rect::from_min_max(pos2(left_x, cur_y - h_ag), pos2(right_x, cur_y));
            ui.painter()
                .rect_filled(rect, CornerRadius::ZERO, palette.antigravity);
        }

        let x_g = &x_labels[i];
        let lx = center_x - x_g.size().x / 2.0;
        let rx = center_x + x_g.size().x / 2.0;
        let collides_now =
            !b.is_now && now_reserve_range.is_some_and(|nr| rx > nr.min && lx < nr.max);
        if b.is_now || (!collides_now && lx >= last_label_right + 6.0) {
            let x_pos = pos2(lx, plot_bottom + 5.0);
            label_placements.push((x_pos, x_g.clone()));
            last_label_right = rx;
        }
    }

    for (pos, g) in label_placements {
        galley_at(ui, pos, g);
    }
}

fn render_agent_table(ui: &mut Ui, palette: &Palette, model: &HistoryModel, content_x: Rangef) {
    let (head_rect, _) =
        ui.allocate_exact_size(vec2(content_x.span(), TABLE_HEADER_HEIGHT), Sense::hover());

    let col_sessions = Rangef::new(content_x.max - COL_SESSIONS_WIDTH, content_x.max);
    let col_active = Rangef::new(col_sessions.min - COL_ACTIVE_WIDTH, col_sessions.min);
    let col_usage = Rangef::new(col_active.min - COL_USAGE_WIDTH, col_active.min);
    let col_cost = Rangef::new(col_usage.min - COL_COST_WIDTH, col_usage.min);
    let col_agent = Rangef::new(content_x.min, col_cost.min);

    let head_mid_y =
        head_rect.top() + (TABLE_HEADER_HEIGHT - TextSize::Caption.line_height()) / 2.0;

    let draw_head_cell = |ui: &mut Ui, range: Rangef, label: &str, align: Align| {
        let g = galley(
            ui,
            text(label, TextSize::Caption, Weight::Medium, palette.text_3),
        );
        let x = match align {
            Align::Min => range.min,
            Align::Center => range.min + (range.span() - g.size().x) / 2.0,
            Align::Max => range.max - g.size().x,
        };
        galley_at(ui, pos2(x, head_mid_y), g);
    };

    draw_head_cell(ui, col_agent, "Agent", Align::Min);
    draw_head_cell(ui, col_cost, "Cost", Align::Max);
    draw_head_cell(ui, col_usage, "Usage", Align::Max);
    draw_head_cell(ui, col_active, "Active Duration", Align::Max);
    draw_head_cell(ui, col_sessions, "Sessions", Align::Max);

    theme::hairline_at(
        ui.painter(),
        content_x,
        head_rect.bottom() - 1.0,
        palette.line,
    );

    for row in &model.agent_rows {
        let (r_rect, resp) =
            ui.allocate_exact_size(vec2(content_x.span(), TABLE_ROW_HEIGHT), Sense::hover());

        let cost_str = row.cost.format_tray();
        let usage_str = theme::format_tokens(row.usage.total_tokens());
        let dur_str = theme::format_duration(row.active_duration_ms.cast_signed());
        let sess_str = row.sessions_count.to_string();

        resp.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::Role::Row,
                true,
                format!(
                    "{}: {}, {}, {}, {} sessions",
                    row.agent, cost_str, usage_str, dur_str, sess_str
                ),
            )
        });

        if resp.hovered() {
            ui.painter().rect_filled(
                r_rect.round_to_pixels(ui.painter().pixels_per_point()),
                CornerRadius::ZERO,
                palette.hover,
            );
        }

        let mid_y = r_rect.top() + (TABLE_ROW_HEIGHT - TextSize::Small.line_height()) / 2.0;

        let dot_pos = pos2(
            col_agent.min,
            r_rect.top() + (TABLE_ROW_HEIGHT - theme::DOT_SIZE) / 2.0,
        );
        theme::dot(
            &mut child(
                ui,
                Rect::from_min_size(dot_pos, Vec2::splat(theme::DOT_SIZE)),
                Align::Min,
            ),
            theme::agent_color(palette, &row.agent),
        );

        let name_x = col_agent.min + theme::DOT_SIZE + 10.0;
        let name_g = galley(
            ui,
            text(&row.agent, TextSize::Small, Weight::Medium, palette.text),
        );
        galley_at(ui, pos2(name_x, mid_y), name_g);

        let body_y = r_rect.top() + (TABLE_ROW_HEIGHT - TextSize::Body.line_height()) / 2.0;
        let cells = [
            (col_cost.max, &cost_str, Weight::Semibold),
            (col_usage.max, &usage_str, Weight::Regular),
            (col_active.max, &dur_str, Weight::Regular),
            (col_sessions.max, &sess_str, Weight::Regular),
        ];
        for (right, value, weight) in cells {
            number_cell(ui, palette, right, body_y, value, weight);
        }

        theme::hairline_at(ui.painter(), content_x, r_rect.bottom() - 1.0, palette.line);
    }
}

fn number_cell(ui: &mut Ui, palette: &Palette, right: f32, top: f32, value: &str, weight: Weight) {
    let g = galley(ui, text(value, TextSize::Body, weight, palette.text));
    galley_at(ui, pos2(right - g.size().x, top), g);
}

fn galley_at(ui: &mut Ui, pos: egui::Pos2, galley: Arc<Galley>) -> Response {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn cost_labels(max_scale: f64) -> Vec<String> {
        [0.0, 1.0 / 3.0, 2.0 / 3.0, 1.0]
            .into_iter()
            .map(|f| format_scale_label(f * max_scale, max_scale / 3.0, HistoryMeasure::Cost))
            .collect()
    }

    #[test]
    fn cost_axis_labels_never_repeat() {
        assert_eq!(cost_labels(2.4), ["$0", "$0.80", "$1.60", "$2.40"]);
        assert_eq!(cost_labels(0.3), ["$0", "$0.10", "$0.20", "$0.30"]);
        assert_eq!(cost_labels(24.0), ["$0", "$8", "$16", "$24"]);
        assert_eq!(cost_labels(7.5), ["$0", "$2.50", "$5.00", "$7.50"]);
    }
}
