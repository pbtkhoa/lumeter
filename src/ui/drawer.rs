use std::fmt::Write as _;

use chrono::{DateTime, Datelike, Local, TimeZone};
use egui::emath::GuiRounding as _;
use egui::{
    Align, Color32, CornerRadius, Galley, Key, Label, Layout, Rangef, Rect, Response, Role,
    ScrollArea, Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, Widget, WidgetInfo, pos2, vec2,
};

use crate::model::Usage;
use crate::price::CostSummary;
use crate::query::{
    DetailBackgroundRow, DetailSnapshot, DetailSummary, DetailTurnRow, SessionDetailSnapshot,
    TurnDetailSnapshot, TurnRoleModelRow, UnpricedModelUsage,
};
use crate::ui::theme::{self, Palette, TextSize, Weight, text};

pub const DRAWER_WIDTH: f32 = 400.0;
const PAD_X: f32 = 24.0;
const PAD_BOTTOM: f32 = 20.0;
const TOP_ROW_HEIGHT: f32 = 44.0;
const CLOSE_SIZE: f32 = 28.0;
const META_TOP_GAP: f32 = 6.0;
const DOT_TEXT_GAP: f32 = 6.0;
const PROMPT_TOP_GAP: f32 = 8.0;
const FIGS_TOP_GAP: f32 = 18.0;
const FIGS_VAL_GAP: f32 = 2.0;
const FIGS_BOTTOM_GAP: f32 = 16.0;
const SECTION_TOP_GAP: f32 = 16.0;
const SECTION_BOTTOM_GAP: f32 = 4.0;
const KV_ROW_HEIGHT: f32 = 24.0;
const KV_VALUE_GAP: f32 = 16.0;
const KV_SHARE_WIDTH: f32 = 44.0;
const TURN_ROW_HEIGHT: f32 = 48.0;
const TURN_TIME_WIDTH: f32 = 40.0;
const TURN_COL_GAP: f32 = 10.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailAction {
    Close,
    BackToSession { session_id: String },
    OpenTurn { session_id: String, turn_id: String },
}

pub fn detail_drawer(
    ui: &mut Ui,
    palette: &Palette,
    snapshot: Option<&DetailSnapshot>,
    can_go_back: bool,
    suppress_escape: bool,
) -> Option<DetailAction> {
    let rect = ui.max_rect();
    ui.set_clip_rect(rect);
    let ppp = ui.ctx().pixels_per_point();
    ui.painter()
        .rect_filled(rect.round_to_pixels(ppp), CornerRadius::ZERO, palette.bg);
    ui.painter().vline(
        rect.left() + theme::HAIRLINE / 2.0,
        rect.y_range(),
        Stroke::new(theme::HAIRLINE, palette.line),
    );

    if !suppress_escape && ui.input(|i| i.key_pressed(Key::Escape)) {
        return Some(DetailAction::Close);
    }

    let inner = Rect::from_x_y_ranges(
        Rangef::new(rect.left() + PAD_X + theme::HAIRLINE, rect.right() - PAD_X),
        Rangef::new(rect.top(), rect.bottom() - PAD_BOTTOM),
    );
    let mut inner_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min)),
    );
    inner_ui.spacing_mut().item_spacing = Vec2::ZERO;

    let mut action = render_top_row(&mut inner_ui, palette, snapshot, can_go_back);
    let Some(snap) = snapshot else {
        inner_ui.add_space(SECTION_TOP_GAP);
        inner_ui.add(Label::new(text(
            "Loading…",
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        )));
        return action;
    };

    let now = Local::now();
    match snap {
        DetailSnapshot::Session(sess) => {
            render_session_header(&mut inner_ui, palette, sess, now);
            render_figures(&mut inner_ui, palette, &sess.summary);
            if let Some(scroll_act) = render_session_scroll(&mut inner_ui, palette, sess, now) {
                action = Some(scroll_act);
            }
        }
        DetailSnapshot::Turn(turn) => {
            render_turn_header(&mut inner_ui, palette, turn, now);
            render_figures(&mut inner_ui, palette, &turn.summary);
            render_turn_scroll(&mut inner_ui, palette, turn);
        }
    }

    action
}

fn render_top_row(
    ui: &mut Ui,
    palette: &Palette,
    snapshot: Option<&DetailSnapshot>,
    can_go_back: bool,
) -> Option<DetailAction> {
    let (row_rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), TOP_ROW_HEIGHT), Sense::hover());
    let mut action = None;

    let close_rect = Rect::from_min_size(
        pos2(
            row_rect.right() - CLOSE_SIZE,
            row_rect.center().y - CLOSE_SIZE / 2.0,
        ),
        Vec2::splat(CLOSE_SIZE),
    );
    if close_button(ui, palette, close_rect).clicked() {
        action = Some(DetailAction::Close);
    }

    let left_range = Rangef::new(row_rect.left(), close_rect.left() - 8.0);
    let mut left_x = left_range.min;

    if can_go_back && let Some(DetailSnapshot::Turn(turn)) = snapshot {
        let btn_top = row_rect.center().y - theme::BUTTON_HEIGHT / 2.0;
        let btn_rect = Rect::from_x_y_ranges(
            left_range,
            Rangef::new(btn_top, btn_top + theme::BUTTON_HEIGHT),
        );
        let mut btn_ui = child(ui, btn_rect, Align::Min);
        let back_resp = theme::ghost_button(&mut btn_ui, "← Session", palette);
        if back_resp.clicked() {
            action = Some(DetailAction::BackToSession {
                session_id: turn.session_id.clone(),
            });
        }
        left_x = back_resp.rect.right() + 8.0;
    }

    let caption = match snapshot {
        Some(DetailSnapshot::Turn(_)) => "Turn",
        Some(DetailSnapshot::Session(_)) | None => "Session",
    };
    let cap_top = row_rect.center().y - TextSize::Small.line_height() / 2.0;
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(left_x, left_range.max),
            Rangef::new(cap_top, cap_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            caption,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .truncate(),
    );

    action
}

fn close_button(ui: &mut Ui, palette: &Palette, rect: Rect) -> Response {
    let response = ui.allocate_rect(rect, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Close detail"));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = response.hovered();
    let ppp = ui.ctx().pixels_per_point();
    let fill = if hovered {
        palette.raised
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect(
        rect.round_to_pixels(ppp),
        CornerRadius::same(theme::CONTROL_RADIUS),
        fill,
        Stroke::new(theme::HAIRLINE, palette.line_strong),
        StrokeKind::Inside,
    );
    let color = if hovered {
        palette.text
    } else {
        palette.text_2
    };
    let g = theme::galley(ui, text("×", TextSize::Title, Weight::Regular, color));
    let pos = pos2(
        rect.center().x - g.size().x / 2.0,
        rect.center().y - g.size().y / 2.0,
    );
    ui.painter().galley(pos, g, color);
    response
}

fn render_session_header(
    ui: &mut Ui,
    palette: &Palette,
    sess: &SessionDetailSnapshot,
    now: DateTime<Local>,
) {
    render_title_and_meta(
        ui,
        palette,
        &sess.summary,
        &format_session_meta(&sess.summary, now),
    );
}

fn render_turn_header(
    ui: &mut Ui,
    palette: &Palette,
    turn: &TurnDetailSnapshot,
    now: DateTime<Local>,
) {
    render_title_and_meta(
        ui,
        palette,
        &turn.summary,
        &format_turn_meta(&turn.summary, now),
    );
    ui.add_space(PROMPT_TOP_GAP);
    let prompt = turn.prompt_line.as_deref().unwrap_or("—");
    ui.add(
        Label::new(text(
            prompt,
            TextSize::Body,
            Weight::Regular,
            if turn.summary.hidden {
                palette.text_3
            } else {
                palette.text_2
            },
        ))
        .wrap(),
    );
}

fn render_title_and_meta(ui: &mut Ui, palette: &Palette, summary: &DetailSummary, meta_text: &str) {
    let width = ui.available_width();
    let (title_rect, _) =
        ui.allocate_exact_size(vec2(width, TextSize::Figure.line_height()), Sense::hover());
    place(
        ui,
        title_rect,
        Align::Min,
        Label::new(text(
            &summary.project_name,
            TextSize::Figure,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    );

    ui.add_space(META_TOP_GAP);
    let (meta_rect, _) =
        ui.allocate_exact_size(vec2(width, TextSize::Small.line_height()), Sense::hover());
    let dot_top = meta_rect.top() + (TextSize::Small.line_height() - theme::DOT_SIZE) / 2.0;
    theme::dot(
        &mut child(
            ui,
            Rect::from_min_size(
                pos2(meta_rect.left(), dot_top),
                Vec2::splat(theme::DOT_SIZE),
            ),
            Align::Min,
        ),
        theme::agent_color(palette, &summary.agent),
    );
    let meta_text_rect = Rect::from_x_y_ranges(
        Rangef::new(
            meta_rect.left() + theme::DOT_SIZE + DOT_TEXT_GAP,
            meta_rect.right(),
        ),
        meta_rect.y_range(),
    );
    place(
        ui,
        meta_text_rect,
        Align::Min,
        Label::new(text(
            meta_text,
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .truncate(),
    );
}

fn render_figures(ui: &mut Ui, palette: &Palette, summary: &DetailSummary) {
    ui.add_space(FIGS_TOP_GAP);
    let row_h = TextSize::Small.line_height() + FIGS_VAL_GAP + TextSize::Title.line_height();
    let (figs_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::hover());

    let items = [
        ("Cost", summary.cost.format_tray(), true),
        (
            "Usage",
            theme::format_tokens(summary.usage.total_tokens()),
            false,
        ),
        (
            "Active Duration",
            theme::format_duration(summary.active_duration_ms.cast_signed()),
            false,
        ),
        (
            "Duration",
            theme::format_duration(summary.duration_ms.cast_signed()),
            false,
        ),
    ];

    let cols: Vec<(std::sync::Arc<Galley>, std::sync::Arc<Galley>, f32, bool)> = items
        .iter()
        .map(|(cap, val, is_cost)| {
            let cap_g = theme::galley(
                ui,
                text(*cap, TextSize::Small, Weight::Regular, palette.text_3),
            );
            let val_g = theme::galley(
                ui,
                text(val, TextSize::Title, Weight::Semibold, palette.text),
            );
            let w = cap_g.size().x.max(val_g.size().x);
            (cap_g, val_g, w, *is_cost)
        })
        .collect();

    let total_cols_w: f32 = cols.iter().map(|(_, _, w, _)| *w).sum();
    let gap = ((figs_rect.width() - total_cols_w) / 3.0).max(8.0);
    let mut cur_x = figs_rect.left();
    let val_top = figs_rect.top() + TextSize::Small.line_height() + FIGS_VAL_GAP;

    for (cap_g, val_g, w, is_cost) in cols {
        let cap_rect = Rect::from_min_size(pos2(cur_x, figs_rect.top()), cap_g.size());
        place(ui, cap_rect, Align::Min, Label::new(cap_g));

        let val_rect = Rect::from_min_size(pos2(cur_x, val_top), val_g.size());
        place(ui, val_rect, Align::Min, Label::new(val_g));
        if is_cost
            && matches!(summary.cost, CostSummary::Partial(_))
            && !summary.unpriced_models.is_empty()
        {
            let tip_rect =
                Rect::from_x_y_ranges(Rangef::new(cur_x, cur_x + w), figs_rect.y_range());
            let tip_hit = ui.interact(
                tip_rect,
                ui.scope_id().with("drawer_summary_cost_tip"),
                Sense::hover(),
            );
            tip_hit.on_hover_text(format_unpriced_tooltip(&summary.unpriced_models));
        }
        cur_x += w + gap;
    }

    ui.add_space(FIGS_BOTTOM_GAP);
    theme::hairline(ui, palette.line);
}

fn render_session_scroll(
    ui: &mut Ui,
    palette: &Palette,
    sess: &SessionDetailSnapshot,
    now: DateTime<Local>,
) -> Option<DetailAction> {
    let mut action = None;
    ScrollArea::vertical()
        .id_salt(("detail_session_scroll", sess.session_id.as_str()))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            render_token_breakdown(ui, palette, sess.summary.usage);
            render_section_heading(ui, palette, "Turns by Cost");

            let has_bg = sess.background.is_some();
            let turn_count = sess.turns.len();
            for (idx, turn) in sess.turns.iter().enumerate() {
                let draw_line = idx + 1 < turn_count || has_bg;
                if render_session_turn_row(ui, palette, turn, sess.summary.hidden, draw_line, now) {
                    action = Some(DetailAction::OpenTurn {
                        session_id: sess.session_id.clone(),
                        turn_id: turn.turn_id.clone(),
                    });
                }
            }
            if let Some(bg) = &sess.background {
                render_background_row(ui, palette, bg);
            }
        });
    action
}

fn render_turn_scroll(ui: &mut Ui, palette: &Palette, turn: &TurnDetailSnapshot) {
    ScrollArea::vertical()
        .id_salt(("detail_turn_scroll", turn.turn_id.as_str()))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            render_token_breakdown(ui, palette, turn.summary.usage);
            let total_tokens = turn.summary.usage.total_tokens();
            if !turn.main_models.is_empty() {
                render_section_heading(ui, palette, "Main agent");
                render_role_model_rows(ui, palette, &turn.main_models, total_tokens);
            }
            if !turn.subagent_models.is_empty() {
                render_section_heading(ui, palette, "Subagents");
                render_role_model_rows(ui, palette, &turn.subagent_models, total_tokens);
            }
        });
}

fn render_section_heading(ui: &mut Ui, palette: &Palette, title: &str) {
    ui.add_space(SECTION_TOP_GAP);
    let (rect, _) = ui.allocate_exact_size(
        vec2(ui.available_width(), TextSize::Small.line_height()),
        Sense::hover(),
    );
    place(
        ui,
        rect,
        Align::Min,
        Label::new(text(title, TextSize::Small, Weight::Semibold, palette.text)).truncate(),
    );
    ui.add_space(SECTION_BOTTOM_GAP);
}

fn render_token_breakdown(ui: &mut Ui, palette: &Palette, usage: Usage) {
    render_section_heading(ui, palette, "Usage by token type");
    let total = usage.total_tokens();
    let rows = [
        ("Cache read", usage.cache_read_tokens),
        ("Cache write", usage.cache_write_tokens()),
        ("Input", usage.input_tokens),
        ("Output", usage.output_tokens),
    ];

    for (label, value) in rows {
        let (rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), KV_ROW_HEIGHT), Sense::hover());
        if !ui.is_rect_visible(rect) {
            continue;
        }
        let share_str = format_share_percent(value, total);
        let val_str = theme::format_tokens(value);
        let share_range = Rangef::new(rect.right() - KV_SHARE_WIDTH, rect.right());
        let val_g = theme::galley(
            ui,
            text(&val_str, TextSize::Small, Weight::Medium, palette.text),
        );
        let val_right = share_range.min - KV_VALUE_GAP;
        let val_range = Rangef::new((val_right - val_g.size().x).max(rect.left()), val_right);
        let label_range = Rangef::new(rect.left(), (val_range.min - 8.0).max(rect.left()));

        let top = rect.top() + (KV_ROW_HEIGHT - TextSize::Small.line_height()) / 2.0;
        let y_range = Rangef::new(top, top + TextSize::Small.line_height());

        place(
            ui,
            Rect::from_x_y_ranges(label_range, y_range),
            Align::Min,
            Label::new(text(
                label,
                TextSize::Small,
                Weight::Regular,
                palette.text_2,
            ))
            .truncate(),
        );
        place(
            ui,
            Rect::from_x_y_ranges(val_range, y_range),
            Align::Max,
            Label::new(val_g),
        );
        place(
            ui,
            Rect::from_x_y_ranges(share_range, y_range),
            Align::Max,
            Label::new(text(
                &share_str,
                TextSize::Small,
                Weight::Regular,
                palette.text_3,
            )),
        );
    }
}

fn render_turn_time(ui: &mut Ui, palette: &Palette, rect: Rect, ts_ms: i64, now: DateTime<Local>) {
    let clock = format_clock_only(ts_ms);
    let resp = place(
        ui,
        rect,
        Align::Min,
        Label::new(text(
            &clock,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        )),
    );
    let full_time = format_time_label(ts_ms, now);
    if full_time != format!("today {clock}") {
        resp.on_hover_text(full_time);
    }
}

fn render_session_turn_row(
    ui: &mut Ui,
    palette: &Palette,
    turn: &DetailTurnRow,
    prompt_hidden: bool,
    draw_line: bool,
    now: DateTime<Local>,
) -> bool {
    let (row_rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), TURN_ROW_HEIGHT), Sense::click());
    let prompt_text = turn.prompt_line.as_deref().unwrap_or("—");
    let cost_str = turn.cost.format_tray();
    resp.widget_info(|| {
        WidgetInfo::labeled(Role::Button, true, format!("{prompt_text}, {cost_str}"))
    });

    if !ui.is_rect_visible(row_rect) {
        return resp.clicked();
    }

    if resp.hovered() {
        ui.painter().rect_filled(
            row_rect.round_to_pixels(ui.painter().pixels_per_point()),
            CornerRadius::ZERO,
            palette.hover,
        );
    }

    let line1_top = row_rect.top() + 7.0;
    let line2_top = line1_top + TextSize::Body.line_height() + 2.0;

    if let Some(ts_ms) = turn.started_ms {
        let time_rect = Rect::from_x_y_ranges(
            Rangef::new(row_rect.left(), row_rect.left() + TURN_TIME_WIDTH),
            Rangef::new(line1_top, line1_top + TextSize::Small.line_height()),
        );
        render_turn_time(ui, palette, time_rect, ts_ms, now);
    }

    let cost_g = theme::galley(
        ui,
        text(&cost_str, TextSize::Body, Weight::Semibold, palette.text),
    );
    let cost_w = cost_g.size().x;
    let cost_range = Rangef::new(
        (row_rect.right() - cost_w).max(row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP),
        row_rect.right(),
    );
    let cost_rect = Rect::from_x_y_ranges(
        cost_range,
        Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
    );
    let cost_resp = place(ui, cost_rect, Align::Max, Label::new(cost_g));
    if matches!(turn.cost, CostSummary::Partial(_)) && !turn.unpriced_models.is_empty() {
        cost_resp.on_hover_text(format_unpriced_tooltip(&turn.unpriced_models));
    }

    let mid_range = Rangef::new(
        row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP,
        (cost_range.min - TURN_COL_GAP).max(row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP),
    );
    place(
        ui,
        Rect::from_x_y_ranges(
            mid_range,
            Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
        ),
        Align::Min,
        Label::new(text(
            prompt_text,
            TextSize::Body,
            Weight::Regular,
            if prompt_hidden {
                palette.text_3
            } else {
                palette.text
            },
        ))
        .truncate(),
    );

    let active_str = theme::format_duration(turn.active_duration_ms.cast_signed());
    let dur_str = theme::format_duration(turn.duration_ms.cast_signed());
    let usage_str = theme::format_tokens(turn.usage.total_tokens());
    let mut sub_line = format!("{active_str} active · {dur_str} · {usage_str}");
    if turn.still_running {
        sub_line.push_str(", still running");
    }
    place(
        ui,
        Rect::from_x_y_ranges(
            mid_range,
            Rangef::new(line2_top, line2_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            &sub_line,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .truncate(),
    );

    if draw_line {
        theme::hairline_at(
            ui.painter(),
            row_rect.x_range(),
            row_rect.bottom() - theme::HAIRLINE,
            palette.line,
        );
    }

    resp.clicked()
}

fn render_background_row(ui: &mut Ui, palette: &Palette, bg: &DetailBackgroundRow) {
    let (row_rect, _) =
        ui.allocate_exact_size(vec2(ui.available_width(), TURN_ROW_HEIGHT), Sense::hover());
    if !ui.is_rect_visible(row_rect) {
        return;
    }

    let line1_top = row_rect.top() + 7.0;
    let line2_top = line1_top + TextSize::Body.line_height() + 2.0;

    let cost_str = bg.cost.format_tray();
    let cost_g = theme::galley(
        ui,
        text(&cost_str, TextSize::Body, Weight::Semibold, palette.text),
    );
    let cost_range = Rangef::new(
        (row_rect.right() - cost_g.size().x).max(row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP),
        row_rect.right(),
    );
    let cost_rect = Rect::from_x_y_ranges(
        cost_range,
        Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
    );
    let cost_resp = place(ui, cost_rect, Align::Max, Label::new(cost_g));
    if matches!(bg.cost, CostSummary::Partial(_)) && !bg.unpriced_models.is_empty() {
        cost_resp.on_hover_text(format_unpriced_tooltip(&bg.unpriced_models));
    }

    let mid_range = Rangef::new(
        row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP,
        (cost_range.min - TURN_COL_GAP).max(row_rect.left() + TURN_TIME_WIDTH + TURN_COL_GAP),
    );
    place(
        ui,
        Rect::from_x_y_ranges(
            mid_range,
            Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
        ),
        Align::Min,
        Label::new(text(
            "Background Usage",
            TextSize::Body,
            Weight::Regular,
            palette.text,
        ))
        .truncate(),
    );
    let sub_line = format!(
        "{} not tied to any Turn",
        theme::format_tokens(bg.usage.total_tokens())
    );
    place(
        ui,
        Rect::from_x_y_ranges(
            mid_range,
            Rangef::new(line2_top, line2_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            &sub_line,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .truncate(),
    );
}

fn render_role_model_rows(
    ui: &mut Ui,
    palette: &Palette,
    rows: &[TurnRoleModelRow],
    total_tokens: u64,
) {
    for (idx, row) in rows.iter().enumerate() {
        let (row_rect, _) =
            ui.allocate_exact_size(vec2(ui.available_width(), TURN_ROW_HEIGHT), Sense::hover());
        if !ui.is_rect_visible(row_rect) {
            continue;
        }
        let line1_top = row_rect.top() + 7.0;
        let line2_top = line1_top + TextSize::Body.line_height() + 2.0;

        let cost_str = row.cost.format_tray();
        let cost_g = theme::galley(
            ui,
            text(&cost_str, TextSize::Body, Weight::Semibold, palette.text),
        );
        let cost_range = Rangef::new(
            (row_rect.right() - cost_g.size().x).max(row_rect.left()),
            row_rect.right(),
        );
        let cost_rect = Rect::from_x_y_ranges(
            cost_range,
            Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
        );
        let cost_resp = place(ui, cost_rect, Align::Max, Label::new(cost_g));
        if matches!(row.cost, CostSummary::Partial(_)) && !row.unpriced_models.is_empty() {
            cost_resp.on_hover_text(format_unpriced_tooltip(&row.unpriced_models));
        }

        let name_range = Rangef::new(
            row_rect.left(),
            (cost_range.min - TURN_COL_GAP).max(row_rect.left()),
        );
        place(
            ui,
            Rect::from_x_y_ranges(
                name_range,
                Rangef::new(line1_top, line1_top + TextSize::Body.line_height()),
            ),
            Align::Min,
            Label::new(text(
                &row.model,
                TextSize::Body,
                Weight::Regular,
                palette.text,
            ))
            .truncate(),
        );

        let tokens = row.usage.total_tokens();
        let sub_line = format!(
            "{} · {}",
            theme::format_tokens(tokens),
            format_share_percent(tokens, total_tokens)
        );
        place(
            ui,
            Rect::from_x_y_ranges(
                row_rect.x_range(),
                Rangef::new(line2_top, line2_top + TextSize::Small.line_height()),
            ),
            Align::Min,
            Label::new(text(
                &sub_line,
                TextSize::Small,
                Weight::Regular,
                palette.text_3,
            ))
            .truncate(),
        );

        if idx + 1 < rows.len() {
            theme::hairline_at(
                ui.painter(),
                row_rect.x_range(),
                row_rect.bottom() - theme::HAIRLINE,
                palette.line,
            );
        }
    }
}

fn format_session_meta(summary: &DetailSummary, now: DateTime<Local>) -> String {
    let mut out = summary.agent.clone();
    if let Some(ts) = summary.started_ms {
        let _ = write!(out, ", started {}", format_time_label(ts, now));
    }
    if summary.still_running {
        out.push_str(", still running");
    }
    out
}

fn format_turn_meta(summary: &DetailSummary, now: DateTime<Local>) -> String {
    let mut out = summary.agent.clone();
    if let Some(ts) = summary.started_ms {
        let _ = write!(out, ", {}", format_time_label(ts, now));
    }
    if summary.still_running {
        out.push_str(", still running");
    }
    out
}

fn format_time_label(ts_ms: i64, now: DateTime<Local>) -> String {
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

fn format_clock_only(ts_ms: i64) -> String {
    Local
        .timestamp_millis_opt(ts_ms)
        .single()
        .map_or_else(String::new, |dt| dt.format("%H:%M").to_string())
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_share_percent(part: u64, total: u64) -> String {
    if total == 0 || part == 0 {
        return "0%".to_string();
    }
    let pct = (part as f64 / total as f64) * 100.0;
    if pct >= 1.0 {
        format!("{pct:.0}%")
    } else if pct >= 0.05 {
        format!("{pct:.1}%")
    } else {
        "<0.1%".to_string()
    }
}

fn format_unpriced_tooltip(models: &[UnpricedModelUsage]) -> String {
    let mut out = String::from("Partly priced — unpriced models:");
    for entry in models {
        let _ = write!(
            out,
            "\n{}: {}",
            entry.model,
            theme::format_tokens(entry.tokens)
        );
    }
    out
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
    use super::format_share_percent;

    #[test]
    fn test_format_share_percent() {
        assert_eq!(format_share_percent(0, 100), "0%");
        assert_eq!(format_share_percent(50, 0), "0%");
        assert_eq!(format_share_percent(97, 100), "97%");
        assert_eq!(format_share_percent(2, 100), "2%");
        assert_eq!(format_share_percent(6, 1000), "0.6%");
        assert_eq!(format_share_percent(1, 10_000), "<0.1%");
    }
}
