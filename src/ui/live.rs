use std::sync::Arc;

use chrono::{Local, TimeZone};
use egui::{
    Align, CentralPanel, Color32, CornerRadius, Frame, Galley, Label, Layout, Panel, Pos2, Rangef,
    Rect, Response, Role, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, Widget, WidgetInfo, pos2,
    vec2,
};

use crate::query::{Filter, LiveSnapshot};
use crate::quota::{QuotaWindow, format_countdown, format_local_time, format_quota_tooltip};
use crate::ui::filter::filter_button;
use crate::ui::theme::{self, Palette, QuotaLevel, TextSize, Weight, text};

pub const SIDEBAR_WIDTH: f32 = 208.0;

const TRAFFIC_LIGHT_INSET: f32 = 12.0;
const SIDEBAR_PADDING: f32 = 12.0;
const SIDEBAR_BOTTOM: f32 = 16.0;
const NAV_TOP: f32 = 6.0;
const NAV_ROW: f32 = 30.0;
const NAV_GAP: f32 = 2.0;
const NAV_INSET: f32 = 10.0;
const FOOT_INSET: f32 = 10.0;
const TODAY_GAP: f32 = 2.0;
const QUOTA_TOP: f32 = 18.0;
const QUOTA_GAP: f32 = 14.0;
const QUOTA_METER_TOP: f32 = 6.0;
const QUOTA_SUB_TOP: f32 = 5.0;
const DOT_TEXT_GAP: f32 = 6.0;
const QUOTA_TEXT_GAP: f32 = 8.0;

const TOP_BAR: f32 = 52.0;
const PAGE_X: f32 = 28.0;
const PAGE_TOP: f32 = 6.0;
const PAGE_BOTTOM: f32 = 24.0;
const BUTTON_GAP: f32 = 8.0;

const FIGURE_GAP: f32 = 56.0;
const FIGURE_ROW_GAP: f32 = 2.0;
const FIGURE_UNIT_GAP: f32 = 4.0;
const FIGURES_BOTTOM: f32 = 22.0;
const FIGURE_MIN_GAP: f32 = 16.0;
const FIGURE_WRAP_GAP: f32 = 24.0;
const FIGURE_WRAP_ROW_GAP: f32 = 12.0;

const ROW_INSET: f32 = 12.0;
const HEADER_ROW: f32 = 30.0;
const SESSION_ROW: f32 = 56.0;
const COLUMN_GAP: f32 = 20.0;
const STATE_WIDTH: f32 = 104.0;
const TURN_WIDTH: f32 = 108.0;
const SESSION_WIDTH: f32 = 108.0;
const SPARK_WIDTH: f32 = 89.0;
const SPARK_HEIGHT: f32 = 22.0;
const SPARKLINE_MIN_CONTENT: f32 = 700.0;
const MAIN_DOT_COLUMN: f32 = 18.0;
const TITLE_GAP: f32 = 8.0;
const SUBLINE_TOP: f32 = 18.0;
const DURATION_WIDTH: f32 = 46.0;
const NUMBER_SPLIT_GAP: f32 = 8.0;

const EMPTY_TOP: f32 = 36.0;
const EMPTY_TEXT_WIDTH: f32 = 380.0;
const EMPTY_LINE: f32 = 18.0;
const EMPTY_TITLE_GAP: f32 = 6.0;
const EMPTY_BUTTON_GAP: f32 = 16.0;

const NO_QUOTA: &str = "No Quota available";
const EMPTY_TITLE: &str = "Nothing is running";
const EMPTY_BODY: &str =
    "Sessions appear here while an Agent works. Everything that already finished is in History.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavItem {
    Live,
    History,
    Heavy,
    Sources,
}

impl NavItem {
    pub const ALL: [Self; 4] = [Self::Live, Self::History, Self::Heavy, Self::Sources];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Live => "Live",
            Self::History => "History",
            Self::Heavy => "Heavy",
            Self::Sources => "Sources",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SessionState {
    Working,
    WaitingForYou,
    Idle,
}

impl SessionState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Working => "Working",
            Self::WaitingForYou => "Waiting for you",
            Self::Idle => "Idle",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuotaReading {
    Used {
        percent: u8,
        window: String,
        resets: String,
    },
    Exhausted {
        resets_at: String,
    },
    Unavailable,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuotaLine {
    pub agent: String,
    pub label: String,
    pub reading: QuotaReading,
    pub tooltip: Option<String>,
}

#[must_use]
pub fn quota_lines_from_snapshot(snapshot: &LiveSnapshot) -> Vec<QuotaLine> {
    let now = Local
        .timestamp_millis_opt(snapshot.now_ms)
        .single()
        .unwrap_or_else(Local::now);
    snapshot
        .quotas
        .iter()
        .map(|account| {
            if let Some(window) = QuotaWindow::tightest_window(&account.windows, snapshot.now_ms) {
                let resets = if window.resets_at_ms > 0 {
                    format_countdown(window.resets_at_ms, snapshot.now_ms)
                } else {
                    String::new()
                };
                return QuotaLine {
                    agent: account.agent.clone(),
                    label: account.label.clone(),
                    reading: QuotaReading::Used {
                        percent: window.rounded_percent(),
                        window: window.label.clone(),
                        resets,
                    },
                    tooltip: format_quota_tooltip(&account.windows, snapshot.now_ms, now),
                };
            }
            if let Some(exhausted) =
                QuotaWindow::active_exhausted(&account.windows, snapshot.now_ms)
            {
                return QuotaLine {
                    agent: account.agent.clone(),
                    label: account.label.clone(),
                    reading: QuotaReading::Exhausted {
                        resets_at: format_local_time(exhausted.resets_at_ms, now),
                    },
                    tooltip: format_quota_tooltip(&account.windows, snapshot.now_ms, now),
                };
            }
            QuotaLine {
                agent: account.agent.clone(),
                label: account.label.clone(),
                reading: QuotaReading::Unavailable,
                tooltip: None,
            }
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarModel {
    pub active: NavItem,
    pub live_sessions: usize,
    pub sources_attention: usize,
    pub today_cost: String,
    pub quotas: Vec<QuotaLine>,
}

impl SidebarModel {
    #[must_use]
    pub fn from_snapshot(
        snapshot: Option<&LiveSnapshot>,
        active: NavItem,
        detected_agents: &[String],
    ) -> Self {
        let live_sessions = snapshot.map_or(0, |s| s.sessions.len());
        let sources_attention = snapshot.map_or(0, |s| s.sources_notices);
        let today_cost =
            snapshot.map_or_else(|| "$0.00".to_string(), |s| s.formatted_today_cost.clone());

        let quotas = if let Some(s) = snapshot {
            quota_lines_from_snapshot(s)
        } else {
            let mut agents = Vec::new();
            for agent in detected_agents {
                if !agents.contains(agent) {
                    agents.push(agent.clone());
                }
            }
            if agents.is_empty() {
                agents.push("Claude Code".to_string());
            }
            agents
                .into_iter()
                .map(|agent| QuotaLine {
                    agent: agent.clone(),
                    label: agent,
                    reading: QuotaReading::Unavailable,
                    tooltip: None,
                })
                .collect()
        };

        Self {
            active,
            live_sessions,
            sources_attention,
            today_cost,
            quotas,
        }
    }

    #[must_use]
    pub fn with_app_notices(mut self, notices: usize) -> Self {
        self.sources_attention += notices;
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveSession {
    pub session_id: String,
    pub agent: String,
    pub project: String,
    pub state: SessionState,
    pub prompt: String,
    pub prompt_hidden: bool,
    pub turn_cost: String,
    pub turn_tokens: u64,
    pub turn_duration_ms: i64,
    pub session_cost: String,
    pub session_tokens: u64,
    pub session_duration_ms: i64,
    pub cost_per_minute: [f64; 30],
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveModel {
    pub burn_per_minute: f64,
    pub sessions: Vec<LiveSession>,
    pub quotas: Vec<QuotaLine>,
}

impl LiveModel {
    #[must_use]
    pub fn from_snapshot(snapshot: Option<&LiveSnapshot>) -> Self {
        let Some(snapshot) = snapshot else {
            return Self {
                burn_per_minute: 0.0,
                sessions: Vec::new(),
                quotas: Vec::new(),
            };
        };

        let burn_per_minute: f64 = snapshot
            .sessions
            .iter()
            .map(|sess| sess.sparkline_cost_per_minute[25..].iter().sum::<f64>() / 5.0)
            .sum();

        let sessions: Vec<LiveSession> = snapshot
            .sessions
            .iter()
            .map(|item| {
                let state = match item.state {
                    crate::source::claude::live::LiveSessionState::Working => SessionState::Working,
                    crate::source::claude::live::LiveSessionState::WaitingForYou => {
                        SessionState::WaitingForYou
                    }
                    crate::source::claude::live::LiveSessionState::Idle => SessionState::Idle,
                };
                LiveSession {
                    session_id: item.session_id.clone(),
                    agent: item.agent.clone(),
                    project: item.project_name.clone(),
                    state,
                    prompt: item.prompt_line.clone().unwrap_or_else(|| "—".to_string()),
                    prompt_hidden: snapshot.hidden,
                    turn_cost: item.turn_cost.format_tray(),
                    turn_tokens: item.turn_usage.input_tokens
                        + item.turn_usage.output_tokens
                        + item.turn_usage.cache_read_tokens
                        + item.turn_usage.cache_creation_5m
                        + item.turn_usage.cache_creation_1h,
                    turn_duration_ms: item.turn_duration_ms,
                    session_cost: item.session_cost.format_tray(),
                    session_tokens: item.session_usage.input_tokens
                        + item.session_usage.output_tokens
                        + item.session_usage.cache_read_tokens
                        + item.session_usage.cache_creation_5m
                        + item.session_usage.cache_creation_1h,
                    session_duration_ms: item.session_duration_ms,
                    cost_per_minute: item.sparkline_cost_per_minute,
                }
            })
            .collect();

        Self {
            burn_per_minute,
            sessions,
            quotas: quota_lines_from_snapshot(snapshot),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveAction {
    OpenSession(usize),
    OpenHistory,
}

pub struct TopBarResponse {
    pub filter: Response,
    pub hide: Response,
}

pub struct LiveWindowOutput {
    pub nav: Option<NavItem>,
    pub top_bar: TopBarResponse,
    pub action: Option<LiveAction>,
}

pub fn live_window(
    ui: &mut Ui,
    palette: &Palette,
    sidebar_model: &SidebarModel,
    live_model: &LiveModel,
) -> LiveWindowOutput {
    let nav = sidebar(ui, palette, sidebar_model);
    CentralPanel::default()
        .frame(Frame::new().fill(palette.bg))
        .show(ui, |ui| {
            let top_bar = top_bar(
                ui,
                palette,
                NavItem::Live.label(),
                &Filter::default(),
                false,
            );
            let action = live_page(ui, palette, live_model, false, None);
            LiveWindowOutput {
                nav,
                top_bar,
                action,
            }
        })
        .inner
}

pub fn sidebar(ui: &mut Ui, palette: &Palette, model: &SidebarModel) -> Option<NavItem> {
    let panel = Panel::left("lumeter_sidebar")
        .exact_size(SIDEBAR_WIDTH)
        .resizable(false)
        .show_separator_line(false)
        .frame(Frame::new().fill(palette.side))
        .show(ui, |ui| sidebar_contents(ui, palette, model));
    let outer = panel.response.rect;
    ui.painter().vline(
        outer.right() - theme::HAIRLINE / 2.0,
        outer.y_range(),
        Stroke::new(theme::HAIRLINE, palette.line),
    );
    panel.inner
}

fn sidebar_contents(ui: &mut Ui, palette: &Palette, model: &SidebarModel) -> Option<NavItem> {
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let area = ui.max_rect();
    let x = Rangef::new(
        area.left() + SIDEBAR_PADDING,
        area.right() - SIDEBAR_PADDING - theme::HAIRLINE,
    );
    let mut clicked = None;
    let mut top = area.top() + TRAFFIC_LIGHT_INSET + NAV_TOP;
    for item in NavItem::ALL {
        let row = Rect::from_x_y_ranges(x, Rangef::new(top, top + NAV_ROW));
        if nav_row(ui, palette, model, item, row).clicked() {
            clicked = Some(item);
        }
        top += NAV_ROW + NAV_GAP;
    }
    let foot = Rangef::new(x.min + FOOT_INSET, x.max - FOOT_INSET);
    sidebar_foot(ui, palette, model, foot, area.bottom() - SIDEBAR_BOTTOM);
    clicked
}

fn nav_row(
    ui: &mut Ui,
    palette: &Palette,
    model: &SidebarModel,
    item: NavItem,
    row: Rect,
) -> Response {
    let response = ui.interact(row, ui.scope_id().with(("nav", item)), Sense::click());
    let active = item == model.active;
    response.widget_info(|| WidgetInfo::selected(Role::Tab, true, active, item.label()));
    if active {
        ui.painter()
            .rect_filled(row, CornerRadius::same(6), palette.raised);
    }
    let (label_color, label_weight) = if active {
        (palette.text, Weight::Semibold)
    } else if response.hovered() {
        (palette.text, Weight::Medium)
    } else {
        (palette.text_2, Weight::Medium)
    };
    let inner = row.shrink2(vec2(
        NAV_INSET,
        (NAV_ROW - TextSize::Body.line_height()) / 2.0,
    ));
    place(
        ui,
        inner,
        Align::Min,
        Label::new(text(
            item.label(),
            TextSize::Body,
            label_weight,
            label_color,
        ))
        .extend(),
    );
    let badge = match item {
        NavItem::Live if model.live_sessions > 0 => Some((model.live_sessions, false)),
        NavItem::Sources if model.sources_attention > 0 => Some((model.sources_attention, true)),
        NavItem::Live | NavItem::History | NavItem::Heavy | NavItem::Sources => None,
    };
    if let Some((count, attention)) = badge {
        let (color, weight) = if attention {
            (palette.warn, Weight::Semibold)
        } else if active {
            (palette.text_2, Weight::Medium)
        } else {
            (palette.text_3, Weight::Medium)
        };
        place(
            ui,
            inner,
            Align::Max,
            Label::new(text(count.to_string(), TextSize::Small, weight, color)).extend(),
        );
    }
    response
}

fn sidebar_foot(ui: &mut Ui, palette: &Palette, model: &SidebarModel, x: Rangef, bottom: f32) {
    let quotas: f32 = model
        .quotas
        .iter()
        .enumerate()
        .map(|(index, line)| quota_height(line) + if index > 0 { QUOTA_GAP } else { 0.0 })
        .sum();
    let height = TextSize::Small.line_height()
        + TODAY_GAP
        + TextSize::Figure.line_height()
        + QUOTA_TOP
        + quotas;
    let mut top = bottom - height;
    place(
        ui,
        line_rect(x, top, TextSize::Small),
        Align::Min,
        Label::new(text(
            "Today",
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .extend(),
    );
    top += TextSize::Small.line_height() + TODAY_GAP;
    place(
        ui,
        line_rect(x, top, TextSize::Figure),
        Align::Min,
        Label::new(text(
            model.today_cost.as_str(),
            TextSize::Figure,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    );
    top += TextSize::Figure.line_height() + QUOTA_TOP;
    for (index, line) in model.quotas.iter().enumerate() {
        if index > 0 {
            top += QUOTA_GAP;
        }
        quota_block(ui, palette, line, x, top, palette.side);
        top += quota_height(line);
    }
}

pub(crate) fn quota_height(line: &QuotaLine) -> f32 {
    let head = TextSize::Small.line_height() + QUOTA_SUB_TOP + TextSize::Caption.line_height();
    match line.reading {
        QuotaReading::Used { .. } => head + QUOTA_METER_TOP + theme::METER_HEIGHT,
        QuotaReading::Exhausted { .. } | QuotaReading::Unavailable => head,
    }
}

pub(crate) fn quota_block(
    ui: &mut Ui,
    palette: &Palette,
    line: &QuotaLine,
    x: Rangef,
    top: f32,
    meter_gap: Color32,
) {
    let head = line_rect(x, top, TextSize::Small);
    let dot_top = top + (TextSize::Small.line_height() - theme::DOT_SIZE) / 2.0;
    theme::dot(
        &mut child(
            ui,
            Rect::from_min_size(pos2(x.min, dot_top), Vec2::splat(theme::DOT_SIZE)),
            Align::Min,
        ),
        theme::agent_color(palette, &line.agent),
    );
    let mut name_rect = head;
    name_rect.min.x += theme::DOT_SIZE + DOT_TEXT_GAP;
    match &line.reading {
        QuotaReading::Used { .. } => quota_used_block(ui, palette, line, x, top, meter_gap),
        QuotaReading::Exhausted { resets_at } => {
            quota_name(ui, palette, name_rect, &line.label);
            let sub_top = top + TextSize::Small.line_height() + QUOTA_SUB_TOP;
            place(
                ui,
                line_rect(x, sub_top, TextSize::Caption),
                Align::Min,
                Label::new(text(
                    format!("Used up, resets at {resets_at}"),
                    TextSize::Caption,
                    Weight::Medium,
                    palette.crit,
                ))
                .truncate(),
            );
        }
        QuotaReading::Unavailable => {
            quota_name(ui, palette, name_rect, &line.label);
            let sub_top = top + TextSize::Small.line_height() + QUOTA_SUB_TOP;
            caption_pair(ui, palette, x, sub_top, NO_QUOTA, None);
        }
    }
    if let Some(tip) = &line.tooltip {
        let block_rect = Rect::from_x_y_ranges(x, Rangef::new(top, top + quota_height(line)));
        ui.interact(
            block_rect,
            ui.scope_id().with(("quota_tip", &line.label)),
            Sense::hover(),
        )
        .on_hover_text(tip);
    }
}

fn quota_name(ui: &mut Ui, palette: &Palette, rect: Rect, label: &str) {
    place(
        ui,
        rect,
        Align::Min,
        Label::new(text(label, TextSize::Small, Weight::Medium, palette.text)).truncate(),
    );
}

fn quota_used_block(
    ui: &mut Ui,
    palette: &Palette,
    line: &QuotaLine,
    x: Rangef,
    top: f32,
    meter_gap: Color32,
) {
    let QuotaReading::Used {
        percent,
        window,
        resets,
    } = &line.reading
    else {
        return;
    };
    let head = line_rect(x, top, TextSize::Small);
    let mut name_rect = head;
    name_rect.min.x += theme::DOT_SIZE + DOT_TEXT_GAP;
    let level = QuotaLevel::from_percent(f32::from(*percent));
    let (color, weight) = match level {
        QuotaLevel::Normal => (palette.text_2, Weight::Regular),
        QuotaLevel::High | QuotaLevel::Critical => (level.color(palette), Weight::Semibold),
    };
    let used = place(
        ui,
        head,
        Align::Max,
        Label::new(text(
            format!("{percent}% used"),
            TextSize::Small,
            weight,
            color,
        ))
        .extend(),
    );
    name_rect.max.x = used.rect.left() - QUOTA_TEXT_GAP;
    quota_name(ui, palette, name_rect, &line.label);
    let meter_top = top + TextSize::Small.line_height() + QUOTA_METER_TOP;
    let mut meter_ui = child(
        ui,
        Rect::from_x_y_ranges(x, Rangef::new(meter_top, meter_top + theme::METER_HEIGHT)),
        Align::Min,
    );
    theme::quota_meter(
        &mut meter_ui,
        x.span(),
        f32::from(*percent) / 100.0,
        level,
        palette,
        meter_gap,
    );
    let sub_top = meter_top + theme::METER_HEIGHT + QUOTA_SUB_TOP;
    caption_pair(
        ui,
        palette,
        x,
        sub_top,
        window,
        (!resets.is_empty()).then_some(resets),
    );
}

fn caption_pair(
    ui: &mut Ui,
    palette: &Palette,
    x: Rangef,
    top: f32,
    left: &str,
    right: Option<&str>,
) {
    let rect = line_rect(x, top, TextSize::Caption);
    let mut left_rect = rect;
    if let Some(right) = right {
        let placed = place(
            ui,
            rect,
            Align::Max,
            Label::new(text(
                right,
                TextSize::Caption,
                Weight::Regular,
                palette.text_3,
            ))
            .extend(),
        );
        left_rect.max.x = placed.rect.left() - QUOTA_TEXT_GAP;
    }
    place(
        ui,
        left_rect,
        Align::Min,
        Label::new(text(
            left,
            TextSize::Caption,
            Weight::Regular,
            palette.text_3,
        ))
        .truncate(),
    );
}

pub fn title_bar(ui: &mut Ui, palette: &Palette, title: &str) {
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width(), TOP_BAR), Sense::hover());
    let title_top = bar.top() + (TOP_BAR - TextSize::Title.line_height()) / 2.0;
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(bar.left() + PAGE_X, bar.right() - PAGE_X),
            Rangef::new(title_top, title_top + TextSize::Title.line_height()),
        ),
        Align::Min,
        Label::new(text(title, TextSize::Title, Weight::Semibold, palette.text)).truncate(),
    );
}

pub fn top_bar(
    ui: &mut Ui,
    palette: &Palette,
    title: &str,
    filter: &Filter,
    hidden: bool,
) -> TopBarResponse {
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
    let hide = theme::hide_toggle(&mut buttons, hidden, palette);
    let filter = filter_button(&mut buttons, palette, filter);
    let title_right = filter.rect.left() - BUTTON_GAP;
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(content.min, title_right),
            Rangef::new(title_top, title_top + TextSize::Title.line_height()),
        ),
        Align::Min,
        Label::new(text(title, TextSize::Title, Weight::Semibold, palette.text)).truncate(),
    );
    TopBarResponse { filter, hide }
}

pub fn live_page(
    ui: &mut Ui,
    palette: &Palette,
    model: &LiveModel,
    drawer_open: bool,
    selected_session_id: Option<&str>,
) -> Option<LiveAction> {
    let area = ui.available_rect_before_wrap();
    let content = Rangef::new(area.left() + PAGE_X, area.right() - PAGE_X);
    let figures_top = area.top() + PAGE_TOP;
    let figures_height = figures(
        ui,
        palette,
        model,
        Pos2::new(content.min, figures_top),
        content.span(),
    );
    let rows_top = figures_top + figures_height + FIGURES_BOTTOM;
    let rows = Rect::from_x_y_ranges(
        Rangef::new(content.min - ROW_INSET, content.max + ROW_INSET),
        Rangef::new(rows_top, area.bottom()),
    );
    ui.advance_cursor_after_rect(area);
    if model.sessions.is_empty() {
        empty_state(ui, palette, rows)
    } else {
        session_table(
            ui,
            palette,
            &model.sessions,
            rows,
            drawer_open,
            selected_session_id,
        )
    }
}

struct Figure {
    caption: &'static str,
    value: String,
    unit: &'static str,
    size: TextSize,
    color: Color32,
}

#[allow(clippy::too_many_lines)]
fn figures(ui: &mut Ui, palette: &Palette, model: &LiveModel, origin: Pos2, max_width: f32) -> f32 {
    let running = model.sessions.len();
    let waiting = model
        .sessions
        .iter()
        .filter(|session| session.state == SessionState::WaitingForYou)
        .count();
    let burning = model.burn_per_minute >= 0.005;
    let items = [
        Figure {
            caption: "Burning now",
            value: format!("${:.2}", model.burn_per_minute.max(0.0)),
            unit: "/min",
            size: TextSize::Hero,
            color: if burning {
                palette.text
            } else {
                palette.text_3
            },
        },
        Figure {
            caption: "Running",
            value: running.to_string(),
            unit: sessions_unit(running),
            size: TextSize::Figure,
            color: if running > 0 {
                palette.text
            } else {
                palette.text_3
            },
        },
        Figure {
            caption: "Waiting for you",
            value: waiting.to_string(),
            unit: sessions_unit(waiting),
            size: TextSize::Figure,
            color: if waiting > 0 {
                palette.warn
            } else {
                palette.text_3
            },
        },
    ];
    let laid_out: Vec<[Arc<Galley>; 3]> = items
        .iter()
        .map(|item| {
            [
                theme::galley(
                    ui,
                    text(
                        item.caption,
                        TextSize::Small,
                        Weight::Regular,
                        palette.text_3,
                    ),
                ),
                theme::galley(
                    ui,
                    text(item.value.as_str(), item.size, Weight::Semibold, item.color),
                ),
                theme::galley(
                    ui,
                    text(item.unit, TextSize::Body, Weight::Regular, palette.text_2),
                ),
            ]
        })
        .collect();
    let shared_baseline = laid_out
        .iter()
        .flat_map(|[_, value, unit]| [theme::baseline(value), theme::baseline(unit)])
        .fold(0.0_f32, f32::max);
    let value_row = laid_out
        .iter()
        .flat_map(|[_, value, unit]| {
            [
                shared_baseline - theme::baseline(value) + value.size().y,
                shared_baseline - theme::baseline(unit) + unit.size().y,
            ]
        })
        .fold(0.0_f32, f32::max);
    let row_height = TextSize::Small.line_height() + FIGURE_ROW_GAP + value_row;
    let item_widths: Vec<f32> = laid_out
        .iter()
        .map(|[caption, value, unit]| {
            caption
                .size()
                .x
                .max(value.size().x + FIGURE_UNIT_GAP + unit.size().x)
        })
        .collect();
    let sum_widths: f32 = item_widths.iter().sum();
    let gap_count =
        f32::from(u8::try_from(item_widths.len().saturating_sub(1).max(1)).unwrap_or(u8::MAX));
    let fits_single_row = sum_widths + gap_count * FIGURE_MIN_GAP <= max_width;
    let gap = if sum_widths + gap_count * FIGURE_GAP <= max_width {
        FIGURE_GAP
    } else if fits_single_row {
        ((max_width - sum_widths) / gap_count).max(FIGURE_MIN_GAP)
    } else {
        FIGURE_WRAP_GAP
    };

    let mut row_y = origin.y;
    let mut x = origin.x;
    for (idx, [caption, value, unit]) in laid_out.into_iter().enumerate() {
        let item_w = item_widths[idx];
        if !fits_single_row && idx > 0 && x + item_w > origin.x + max_width {
            x = origin.x;
            row_y += row_height + FIGURE_WRAP_ROW_GAP;
        }
        let value_top = row_y + TextSize::Small.line_height() + FIGURE_ROW_GAP;
        let value_width = value.size().x;
        let value_y = value_top + shared_baseline - theme::baseline(&value);
        let unit_y = value_top + shared_baseline - theme::baseline(&unit);
        let unit_x = x + value_width + FIGURE_UNIT_GAP;
        galley_at(ui, pos2(x, row_y), caption);
        galley_at(ui, pos2(x, value_y), value);
        galley_at(ui, pos2(unit_x, unit_y), unit);
        x += item_w + gap;
    }
    (row_y - origin.y) + row_height
}

const fn sessions_unit(count: usize) -> &'static str {
    if count == 1 { "Session" } else { "Sessions" }
}

struct Columns {
    main: Rangef,
    state: Option<Rangef>,
    turn: Option<Rangef>,
    session: Rangef,
    spark: Option<Rangef>,
}

impl Columns {
    fn new(content: Rangef, drawer_open: bool) -> Self {
        if drawer_open {
            let session_w = SESSION_WIDTH.min(content.span());
            let session = Rangef::new(content.max - session_w, content.max);
            let main = Rangef::new(content.min, (session.min - COLUMN_GAP).max(content.min));
            return Self {
                main,
                state: None,
                turn: None,
                session,
                spark: None,
            };
        }
        let with_spark = content.span() >= SPARKLINE_MIN_CONTENT;
        let mut fixed = STATE_WIDTH + TURN_WIDTH + SESSION_WIDTH + 3.0 * COLUMN_GAP;
        if with_spark {
            fixed += SPARK_WIDTH + COLUMN_GAP;
        }
        let main_width = (content.span() - fixed).max(0.0);
        let mut left = content.min;
        let mut take = |width: f32| {
            let column = Rangef::new(left, left + width);
            left += width + COLUMN_GAP;
            column
        };
        let main = take(main_width);
        let state = Some(take(STATE_WIDTH));
        let turn = Some(take(TURN_WIDTH));
        let session = take(SESSION_WIDTH);
        let spark = with_spark.then(|| take(SPARK_WIDTH));
        Self {
            main,
            state,
            turn,
            session,
            spark,
        }
    }
}

fn session_table(
    ui: &mut Ui,
    palette: &Palette,
    sessions: &[LiveSession],
    rows: Rect,
    drawer_open: bool,
    selected_session_id: Option<&str>,
) -> Option<LiveAction> {
    let header = Rect::from_x_y_ranges(
        rows.x_range(),
        Rangef::new(rows.top(), rows.top() + HEADER_ROW),
    );
    let content = Rangef::new(rows.left() + ROW_INSET, rows.right() - ROW_INSET);
    header_row(ui, palette, header, &Columns::new(content, drawer_open));
    let body = Rect::from_x_y_ranges(rows.x_range(), Rangef::new(header.bottom(), rows.bottom()));
    let mut body_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(body)
            .layout(Layout::top_down(Align::Min)),
    );
    ScrollArea::vertical()
        .id_salt("live_sessions")
        .auto_shrink([false, false])
        .show(&mut body_ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let mut action = None;
            for (index, session) in sessions.iter().enumerate() {
                let (row, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), SESSION_ROW), Sense::click());
                response.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        true,
                        format!(
                            "{}, {}, {}",
                            session.project,
                            session.agent,
                            session.state.label()
                        ),
                    )
                });
                let content = Rangef::new(row.left() + ROW_INSET, row.right() - ROW_INSET);
                let is_selected = selected_session_id.is_some_and(|id| id == session.session_id);
                session_row(
                    ui,
                    palette,
                    session,
                    row,
                    &response,
                    &Columns::new(content, drawer_open),
                    is_selected,
                );
                if response.clicked() {
                    action = Some(LiveAction::OpenSession(index));
                }
            }
            ui.add_space(PAGE_BOTTOM);
            action
        })
        .inner
}

fn header_row(ui: &mut Ui, palette: &Palette, header: Rect, columns: &Columns) {
    theme::hairline_at(ui.painter(), header.x_range(), header.top(), palette.line);
    theme::hairline_at(
        ui.painter(),
        header.x_range(),
        header.bottom() - theme::HAIRLINE,
        palette.line,
    );
    let top = header.top() + (HEADER_ROW - TextSize::Caption.line_height()) / 2.0;
    let mut cells = vec![(columns.main, Align::Min, "Project and current Turn")];
    if let Some(state) = columns.state {
        cells.push((state, Align::Min, "State"));
    }
    if let Some(turn) = columns.turn {
        cells.push((turn, Align::Max, "This Turn"));
    }
    cells.push((columns.session, Align::Max, "Session"));
    if let Some(spark) = columns.spark {
        cells.push((spark, Align::Max, "Last 30 min"));
    }
    for (column, align, label) in cells {
        place(
            ui,
            line_rect(column, top, TextSize::Caption),
            align,
            Label::new(text(
                label,
                TextSize::Caption,
                Weight::Medium,
                palette.text_3,
            ))
            .truncate(),
        );
    }
}

fn session_row(
    ui: &mut Ui,
    palette: &Palette,
    session: &LiveSession,
    row: Rect,
    response: &Response,
    columns: &Columns,
    is_selected: bool,
) {
    if !ui.is_rect_visible(row) {
        return;
    }
    if is_selected {
        ui.painter()
            .rect_filled(row, CornerRadius::ZERO, palette.raised);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(row, CornerRadius::ZERO, palette.hover);
    }
    theme::hairline_at(
        ui.painter(),
        row.x_range(),
        row.bottom() - theme::HAIRLINE,
        palette.line,
    );
    let inner = row.height() - theme::HAIRLINE;
    let two_lines = SUBLINE_TOP + TextSize::Small.line_height();
    let block_top = row.top() + ((inner - two_lines) / 2.0).floor();
    project_cell(ui, palette, session, columns.main, block_top);
    if let Some(state_col) = columns.state {
        let state_top = row.top() + (inner - TextSize::Small.line_height()) / 2.0;
        let (state_color, state_weight) = match session.state {
            SessionState::Working => (palette.text, Weight::Medium),
            SessionState::WaitingForYou => (palette.warn, Weight::Semibold),
            SessionState::Idle => (palette.text_3, Weight::Medium),
        };
        place(
            ui,
            line_rect(state_col, state_top, TextSize::Small),
            Align::Min,
            Label::new(text(
                session.state.label(),
                TextSize::Small,
                state_weight,
                state_color,
            ))
            .truncate(),
        );
    }
    let number_top = row.top() + (inner - two_lines) / 2.0;
    if let Some(turn_col) = columns.turn {
        number_cell(
            ui,
            palette,
            turn_col,
            number_top,
            [
                session.turn_cost.as_str(),
                &theme::format_tokens(session.turn_tokens),
                &theme::format_duration(session.turn_duration_ms),
            ],
        );
    }
    number_cell(
        ui,
        palette,
        columns.session,
        number_top,
        [
            session.session_cost.as_str(),
            &theme::format_tokens(session.session_tokens),
            &theme::format_duration(session.session_duration_ms),
        ],
    );
    if let Some(spark) = columns.spark {
        let spark_top = row.top() + (inner - SPARK_HEIGHT) / 2.0;
        let mut spark_ui = child(
            ui,
            Rect::from_x_y_ranges(spark, Rangef::new(spark_top, spark_top + SPARK_HEIGHT)),
            Align::Max,
        );
        theme::sparkline(
            &mut spark_ui,
            &session.cost_per_minute,
            theme::agent_color(palette, &session.agent),
            palette.line_strong,
            SPARK_HEIGHT,
        );
    }
}

fn project_cell(ui: &mut Ui, palette: &Palette, session: &LiveSession, column: Rangef, top: f32) {
    let dot_top = top + (TextSize::Body.line_height() - theme::DOT_SIZE) / 2.0;
    theme::dot(
        &mut child(
            ui,
            Rect::from_min_size(pos2(column.min, dot_top), Vec2::splat(theme::DOT_SIZE)),
            Align::Min,
        ),
        theme::agent_color(palette, &session.agent),
    );
    let text_left = column.min + MAIN_DOT_COLUMN;
    let agent = theme::galley(
        ui,
        text(
            session.agent.as_str(),
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ),
    );
    let project = theme::galley(
        ui,
        text(
            session.project.as_str(),
            TextSize::Body,
            Weight::Semibold,
            palette.text,
        ),
    );
    let project_room = (column.max - text_left - TITLE_GAP - agent.size().x).max(0.0);
    let project_rect = place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(text_left, text_left + project_room),
            Rangef::new(top, top + TextSize::Body.line_height()),
        ),
        Align::Min,
        Label::new(text(
            session.project.as_str(),
            TextSize::Body,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    )
    .rect;
    let agent_top = top + theme::baseline(&project) - theme::baseline(&agent);
    galley_at(ui, pos2(project_rect.right() + TITLE_GAP, agent_top), agent);
    let prompt_top = top + SUBLINE_TOP;
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(text_left, column.max),
            Rangef::new(prompt_top, prompt_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            session.prompt.as_str(),
            TextSize::Small,
            Weight::Regular,
            if session.prompt_hidden {
                palette.text_3
            } else {
                palette.text_2
            },
        ))
        .truncate(),
    );
}

fn number_cell(
    ui: &mut Ui,
    palette: &Palette,
    column: Rangef,
    top: f32,
    [cost, tokens, duration]: [&str; 3],
) {
    place(
        ui,
        line_rect(column, top, TextSize::Body),
        Align::Max,
        Label::new(text(cost, TextSize::Body, Weight::Semibold, palette.text)).extend(),
    );
    let sub_top = top + SUBLINE_TOP;
    let duration_column = Rangef::new(column.max - DURATION_WIDTH, column.max);
    let tokens_column = Rangef::new(column.min, duration_column.min - NUMBER_SPLIT_GAP);
    place(
        ui,
        line_rect(tokens_column, sub_top, TextSize::Small),
        Align::Max,
        Label::new(text(
            tokens,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .extend(),
    );
    place(
        ui,
        line_rect(duration_column, sub_top, TextSize::Small),
        Align::Max,
        Label::new(text(
            duration,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .extend(),
    );
}

fn empty_state(ui: &mut Ui, palette: &Palette, rows: Rect) -> Option<LiveAction> {
    let content = Rangef::new(rows.left() + ROW_INSET, rows.right() - ROW_INSET);
    theme::hairline_at(ui.painter(), content, rows.top(), palette.line);
    let title_top = rows.top() + EMPTY_TOP;
    place(
        ui,
        line_rect(content, title_top, TextSize::Title),
        Align::Min,
        Label::new(text(
            EMPTY_TITLE,
            TextSize::Title,
            Weight::Semibold,
            palette.text,
        ))
        .wrap(),
    );
    let body_top = title_top + TextSize::Title.line_height() + EMPTY_TITLE_GAP;
    let body_width = EMPTY_TEXT_WIDTH.min(content.span());
    let body = place(
        ui,
        Rect::from_min_size(
            pos2(content.min, body_top),
            vec2(body_width, rows.bottom() - body_top),
        ),
        Align::Min,
        Label::new(
            text(EMPTY_BODY, TextSize::Body, Weight::Regular, palette.text_2)
                .line_height(Some(EMPTY_LINE)),
        )
        .wrap(),
    );
    let button_top = body.rect.bottom() + EMPTY_BUTTON_GAP;
    let mut button_ui = child(
        ui,
        Rect::from_min_size(
            pos2(content.min, button_top),
            vec2(content.span(), theme::BUTTON_HEIGHT),
        ),
        Align::Min,
    );
    theme::outline_button(&mut button_ui, "Open History", palette)
        .clicked()
        .then_some(LiveAction::OpenHistory)
}

fn line_rect(x: Rangef, top: f32, size: TextSize) -> Rect {
    Rect::from_x_y_ranges(x, Rangef::new(top, top + size.line_height()))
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

fn galley_at(ui: &mut Ui, pos: Pos2, galley: Arc<Galley>) -> Response {
    let rect = Rect::from_min_size(pos, galley.size());
    place(ui, rect, Align::Min, Label::new(galley))
}
