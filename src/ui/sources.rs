use std::collections::HashSet;
use std::path::{Path, PathBuf};

use chrono::{Local, TimeZone};
use egui::{
    Align, Color32, CornerRadius, Frame, Label, Layout, Margin, Popup, PopupCloseBehavior, Rangef,
    Rect, RectAlign, Response, Role, ScrollArea, Sense, Stroke, Ui, UiBuilder, Vec2, Widget,
    WidgetInfo, pos2, vec2,
};

use crate::crash::Crash;
use crate::index::{HistoryCut, NEWER_INDEX_MESSAGE, ReadErrorLine};
use crate::model::FormatHealth;
use crate::otel::setup::{OtelLine, OtelPlan, OtelRefusal};
use crate::query::{
    HistoryInfo, SourceFolder, SourcesSnapshot, format_report_url, parse_local_date_start_ms,
    tilde_path,
};
use crate::quota::{active_quota_fetched_at_ms, format_quota_tooltip};
use crate::source::folders::FolderAgent;
use crate::ui::theme::{self, Palette, TextSize, Weight, text};

const PAGE_X: f32 = 28.0;
const PAGE_TOP: f32 = 6.0;
const PAGE_BOTTOM: f32 = 24.0;
const HEADING_GAP: f32 = 8.0;
const SECTION_GAP: f32 = 22.0;
const HEADER_ROW: f32 = 30.0;
const ROW: f32 = 36.0;
const TWO_LINE_ROW: f32 = 48.0;
const COLUMN_GAP: f32 = 16.0;
const SWITCH_COLUMN: f32 = theme::SWITCH_WIDTH;
const AGENT_WIDTH: f32 = 104.0;
const NARROW_AGENT_WIDTH: f32 = theme::DOT_SIZE * 2.0;
const NARROW_CONTENT: f32 = 760.0;
const SESSIONS_WIDTH: f32 = 64.0;
const LAST_READ_WIDTH: f32 = 84.0;
const QUOTA_WIDTH: f32 = 150.0;
const ACTIONS_WIDTH: f32 = 144.0;
const ACTION_GAP: f32 = 2.0;
const NOTICE_GAP: f32 = 8.0;
const DOT_TEXT_GAP: f32 = 6.0;
const ERROR_LIST_BOTTOM: f32 = 10.0;
const TWO_COL_GAP: f32 = 40.0;
const MENU_WIDTH: f32 = 176.0;
const MENU_GAP: f32 = 4.0;
const MENU_PAD: i8 = 4;
const OPTION_HEIGHT: f32 = 24.0;
const OPTION_INSET: f32 = 6.0;
const OPTION_RADIUS: u8 = 4;
const DIALOG_WIDTH: f32 = 340.0;
const OTEL_DIALOG_WIDTH: f32 = 520.0;
const LINES_PAD: i8 = 10;
const LINE_GAP: f32 = 2.0;

const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

pub const NO_AGENT_DATA: &str = "No Agent data found";
pub const LOOKED_IN: &str = "Looked in ~/.claude, ~/.codex, ~/.gemini";
pub const PROTECTED_SWITCH: &str = "Read folders that macOS protects";
pub const START_AT_LOGIN: &str = "Start at login";
pub const SHOW_FILE: &str = "Show file";
pub const PROTECTED_DENIED: &str = "macOS denied access, so Lumeter stopped reading these folders";
pub const SETTINGS_UNREADABLE: &str = "Settings could not be read";
pub const SETTINGS_UNREADABLE_DETAIL: &str =
    "Saved as settings.toml.bad; Lumeter is using defaults.";
pub const INDEX_CORRUPT: &str = "Index was corrupt";
pub const INDEX_CORRUPT_DETAIL: &str = "Saved as index.db.bad; scanning logs on disk again.";
pub const QUOTA_NOT_AVAILABLE: &str = "Not available";
pub const REFRESH_QUOTA: &str = "Refresh";
pub const READING: &str = "Reading\u{2026}";
pub const ADD_FOLDER: &str = "Add folder\u{2026}";
pub const FOLDERS_HEADING: &str = "Agents and data folders";
pub const OFF: &str = "Off";
pub const FOLDER_NOT_FOUND: &str = "Folder not found";
pub const GONE_KEPT: &str = "Its numbers are kept. Switch it off to hide them.";
pub const GONE_KEPT_HIDDEN: &str = "Its numbers are kept and hidden.";
pub const OLD_CODEX_FORMAT: &str = "They use the Codex format from before 0.153.";
pub const IN_PROTECTED_PLACE: &str = "In a folder macOS protects";
pub const TURN_ON_PROTECTED: &str = "Turn on reading protected folders to read it.";
pub const HISTORY_HEADING: &str = "History";
pub const INDEX_SIZE_LABEL: &str = "Index size";
pub const OLDEST_DAY_LABEL: &str = "Oldest day";
pub const DELETE_HISTORY: &str = "Delete history\u{2026}";
pub const DELETE_BEFORE_DATE: &str = "Before a date\u{2026}";
pub const DELETE_EVERYTHING: &str = "Everything\u{2026}";
pub const OTEL_HEADING: &str = "OTEL for Claude Code";
pub const OTEL_NO_EVENTS: &str = "No events yet";
pub const OTEL_NOT_AVAILABLE: &str = "Not available";
pub const OTEL_TURN_ON: &str = "Turn on";
pub const OTEL_CHANGE_FAILED: &str = "Could not change settings.json";
pub const OTEL_CONSENT: &str = "Lumeter saves a copy of settings.json in its own folder, then adds these lines under \"env\". Claude Code Sessions started after this send their OTEL events to Lumeter on 127.0.0.1. Turning OTEL off removes exactly these lines.";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum CodexRefreshState {
    #[default]
    Unavailable,
    Ready,
    Refreshing(PathBuf),
}

impl CodexRefreshState {
    #[must_use]
    pub fn from_available(available: bool) -> Self {
        if available {
            Self::Ready
        } else {
            Self::Unavailable
        }
    }

    #[must_use]
    pub const fn is_available(&self) -> bool {
        !matches!(self, Self::Unavailable)
    }

    #[must_use]
    pub const fn is_refreshing(&self) -> bool {
        matches!(self, Self::Refreshing(_))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HistoryDeleteState {
    #[default]
    Idle,
    Deleting,
}

impl HistoryDeleteState {
    #[must_use]
    pub const fn is_deleting(self) -> bool {
        matches!(self, Self::Deleting)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum IndexStatus {
    #[default]
    Ok,
    Corrupt(PathBuf),
    NewerVersion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelDialog {
    pub folder: PathBuf,
    pub plan: OtelPlan,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtelFailure {
    pub folder: PathBuf,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtelState {
    pub on: Vec<PathBuf>,
    pub managed: bool,
    pub dialog: Option<OtelDialog>,
    pub failure: Option<OtelFailure>,
}

impl OtelState {
    #[must_use]
    pub fn is_on(&self, folder: &Path) -> bool {
        self.on.iter().any(|on| on == folder)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtelDialogChoice {
    TurnOn,
    Close,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourcesState {
    pub reading: HashSet<PathBuf>,
    pub codex_refresh: CodexRefreshState,
    pub selected: Option<PathBuf>,
    pub read_protected: bool,
    pub protected_denied: bool,
    pub settings_unreadable: bool,
    pub index_status: IndexStatus,
    pub start_at_login: Option<bool>,
    pub crash: Option<Crash>,
    pub history_delete: HistoryDeleteState,
    pub app_dir: Option<PathBuf>,
    pub otel: OtelState,
}

impl SourcesState {
    #[must_use]
    pub fn notices(&self) -> usize {
        usize::from(self.protected_denied)
            + usize::from(self.settings_unreadable)
            + usize::from(!matches!(self.index_status, IndexStatus::Ok))
            + usize::from(self.crash.is_some())
    }
}

pub struct SourcesView<'a> {
    pub snapshot: Option<&'a SourcesSnapshot>,
    pub state: &'a SourcesState,
    pub expanded: &'a HashSet<PathBuf>,
    pub home: Option<&'a Path>,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourcesAction {
    Rescan(PathBuf),
    RefreshQuota(PathBuf),
    OpenFolder(PathBuf),
    ToggleReadErrors(PathBuf),
    Report(String),
    SetReadProtected(bool),
    SetStartAtLogin(bool),
    ShowFile(PathBuf),
    SetFolderOn(PathBuf, bool),
    AddFolder,
    OpenDeleteBeforeDate,
    OpenDeleteEverything,
    TurnOnOtel(PathBuf),
    TurnOffOtel(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeleteHistoryDialog {
    BeforeDate { date: String },
    Everything,
}

#[must_use]
#[expect(clippy::cast_precision_loss)]
pub fn format_index_size(bytes: u64) -> String {
    if bytes < 1_000 {
        format!("{bytes} B")
    } else if bytes < 1_000_000 {
        format!("{:.1} KB", bytes as f64 / 1_000.0)
    } else if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1_000_000.0)
    } else {
        format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
    }
}

#[must_use]
pub fn oldest_day_label(oldest_day_ms: Option<i64>) -> String {
    let Some(ms) = oldest_day_ms else {
        return "None".to_string();
    };
    let Some(dt) = Local.timestamp_millis_opt(ms).single() else {
        return "None".to_string();
    };
    dt.format("%-d %b %Y").to_string()
}

#[must_use]
pub fn last_read_label(last_read_ms: Option<i64>, now_ms: i64) -> String {
    let Some(at) = last_read_ms else {
        return "Never".to_string();
    };
    let ago = (now_ms - at).max(0);
    if ago < MINUTE_MS {
        "Just now".to_string()
    } else if ago < HOUR_MS {
        format!("{} min ago", ago / MINUTE_MS)
    } else if ago < DAY_MS {
        format!("{} h ago", ago / HOUR_MS)
    } else {
        format!("{} d ago", ago / DAY_MS)
    }
}

#[must_use]
pub fn otel_status_label(
    on: bool,
    managed: bool,
    last_event_ms: Option<i64>,
    now_ms: i64,
) -> String {
    if !on {
        return if managed { OTEL_NOT_AVAILABLE } else { OFF }.to_string();
    }
    let Some(at) = last_event_ms else {
        return OTEL_NO_EVENTS.to_string();
    };
    if now_ms - at < MINUTE_MS {
        "Last event just now".to_string()
    } else {
        format!("Last event {}", last_read_label(Some(at), now_ms))
    }
}

#[must_use]
pub fn otel_switch_label(path: &str) -> String {
    format!("OTEL for {path}")
}

#[must_use]
pub fn quota_status_label(fetched_at_ms: Option<i64>, now_ms: i64) -> String {
    let Some(at) = fetched_at_ms else {
        return QUOTA_NOT_AVAILABLE.to_string();
    };
    let ago = (now_ms - at).max(0);
    if ago < MINUTE_MS {
        "Updated just now".to_string()
    } else if ago < HOUR_MS {
        format!("Updated {} min ago", ago / MINUTE_MS)
    } else if ago < DAY_MS {
        format!("Updated {} h ago", ago / HOUR_MS)
    } else {
        format!("Updated {} d ago", ago / DAY_MS)
    }
}

#[must_use]
pub fn format_count(count: u64) -> String {
    let digits = count.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

fn plural(count: u64, one: &str, many: &str) -> String {
    let noun = if count == 1 { one } else { many };
    format!("{} {noun}", format_count(count))
}

#[must_use]
pub fn read_errors_fact(total: u64) -> String {
    let verb = if total == 1 { "line" } else { "lines" };
    format!("{} {verb} could not be read", format_count(total))
}

#[must_use]
pub fn read_error_line(error: &ReadErrorLine) -> String {
    if error.line == 0 {
        format!("{} \u{b7} {}", error.file_name, error.kind)
    } else {
        format!("{}:{} \u{b7} {}", error.file_name, error.line, error.kind)
    }
}

#[must_use]
pub fn format_change_fact(health: &FormatHealth) -> String {
    format!(
        "Format may have changed in {} {}",
        health.agent, health.version
    )
}

#[must_use]
pub fn format_change_counters(health: &FormatHealth) -> String {
    let mut parts = Vec::new();
    if health.sessions_without_usage >= FormatHealth::FEWEST_SESSIONS_WITHOUT_USAGE
        && health.sessions_without_usage * 2 >= health.sessions_with_turns
    {
        let verb = if health.sessions_without_usage == 1 {
            "has"
        } else {
            "have"
        };
        parts.push(format!(
            "{} {verb} Turns but no Usage.",
            plural(health.sessions_without_usage, "Session", "Sessions")
        ));
    }
    if health.malformed_lines > 0 {
        let verb = if health.malformed_lines == 1 {
            "is"
        } else {
            "are"
        };
        parts.push(format!(
            "{} {verb} malformed.",
            plural(health.malformed_lines, "line", "lines")
        ));
    }
    parts.join(" ")
}

#[must_use]
pub fn protected_fact(sessions: u64) -> String {
    let verb = if sessions == 1 { "is" } else { "are" };
    format!(
        "{} in macOS-protected folders {verb} grouped by folder",
        plural(sessions, "Session", "Sessions")
    )
}

#[must_use]
pub fn os_label() -> String {
    format!("macOS ({})", std::env::consts::ARCH)
}

struct Columns {
    switch: Rangef,
    agent: Rangef,
    narrow: bool,
    folder: Rangef,
    sessions: Rangef,
    last_read: Rangef,
    quota: Rangef,
    actions: Rangef,
}

impl Columns {
    fn compute(content: Rangef) -> Self {
        let actions = Rangef::new(content.max - ACTIONS_WIDTH, content.max);
        let quota = Rangef::new(
            actions.min - COLUMN_GAP - QUOTA_WIDTH,
            actions.min - COLUMN_GAP,
        );
        let last_read = Rangef::new(
            quota.min - COLUMN_GAP - LAST_READ_WIDTH,
            quota.min - COLUMN_GAP,
        );
        let sessions = Rangef::new(
            last_read.min - COLUMN_GAP - SESSIONS_WIDTH,
            last_read.min - COLUMN_GAP,
        );
        let narrow = content.span() < NARROW_CONTENT;
        let switch = Rangef::new(content.min, content.min + SWITCH_COLUMN);
        let agent_width = if narrow {
            NARROW_AGENT_WIDTH
        } else {
            AGENT_WIDTH
        };
        let agent = Rangef::new(
            switch.max + COLUMN_GAP,
            switch.max + COLUMN_GAP + agent_width,
        );
        let folder = Rangef::new(
            agent.max + COLUMN_GAP,
            (sessions.min - COLUMN_GAP).max(agent.max + COLUMN_GAP),
        );
        Self {
            switch,
            agent,
            narrow,
            folder,
            sessions,
            last_read,
            quota,
            actions,
        }
    }
}

pub fn sources_page(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
) -> Option<SourcesAction> {
    let area = ui.available_rect_before_wrap();
    let content = Rangef::new(area.left() + PAGE_X, area.right() - PAGE_X);
    let mut action = None;
    ScrollArea::vertical()
        .id_salt("sources")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            ui.add_space(PAGE_TOP);
            if top_notices(ui, palette, view, content, &mut action) {
                ui.add_space(SECTION_GAP);
            }
            folders_section(ui, palette, view, content, &mut action);
            ui.add_space(SECTION_GAP);
            if otel_section(ui, palette, view, content, &mut action) {
                ui.add_space(SECTION_GAP);
            }
            history_and_settings_section(ui, palette, view, content, &mut action);
            ui.add_space(PAGE_BOTTOM);
        });
    action
}

fn top_notices(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) -> bool {
    let mut notices: Vec<(String, Option<String>, Option<&Path>)> = Vec::new();
    match &view.state.index_status {
        IndexStatus::Ok => {}
        IndexStatus::NewerVersion => {
            notices.push((NEWER_INDEX_MESSAGE.to_string(), None, None));
        }
        IndexStatus::Corrupt(bad_path) => {
            notices.push((
                INDEX_CORRUPT.to_string(),
                Some(INDEX_CORRUPT_DETAIL.to_string()),
                Some(bad_path.as_path()),
            ));
        }
    }
    if let Some(crash) = &view.state.crash {
        notices.push((
            crash_fact(crash.at.timestamp_millis(), view.now_ms),
            Some(format!("Saved as {}", tilde_path(&crash.path, view.home))),
            Some(&crash.path),
        ));
    }
    if view.state.settings_unreadable {
        notices.push((
            SETTINGS_UNREADABLE.to_string(),
            Some(SETTINGS_UNREADABLE_DETAIL.to_string()),
            None,
        ));
    }
    if let Some(snapshot) = view.snapshot
        && snapshot.legacy_sessions > 0
    {
        let verb = if snapshot.legacy_sessions == 1 {
            "has"
        } else {
            "have"
        };
        notices.push((
            format!(
                "{} from an older reader {verb} an unknown long-context split",
                plural(snapshot.legacy_sessions, "Session", "Sessions")
            ),
            Some(
                "Their original log files are no longer on disk, so their rows stay at standard tier."
                    .to_string(),
            ),
            None,
        ));
    }
    for (index, (fact, detail, file)) in notices.iter().enumerate() {
        let row = allocate_row(ui, content, ROW);
        if index > 0 {
            theme::hairline_at(ui.painter(), content, row.top(), palette.line);
        }
        let clicked = notice_text(
            ui,
            palette,
            row,
            &NoticeText {
                fact,
                fact_color: palette.warn,
                fact_weight: Weight::Medium,
                detail: detail.as_deref(),
                detail_color: palette.text_2,
                link: file.map(|_| SHOW_FILE),
            },
        )
        .is_some_and(|response| response.clicked());
        if clicked && let Some(file) = file {
            *action = Some(SourcesAction::ShowFile(file.to_path_buf()));
        }
    }
    if !notices.is_empty() {
        let rule = allocate_row(ui, content, theme::HAIRLINE);
        theme::hairline_at(ui.painter(), content, rule.top(), palette.line);
    }
    !notices.is_empty()
}

fn section_heading(ui: &mut Ui, palette: &Palette, content: Rangef, title: &str) {
    let rect = allocate_row(ui, content, TextSize::Body.line_height());
    place(
        ui,
        rect,
        Align::Min,
        Label::new(text(title, TextSize::Body, Weight::Semibold, palette.text)).truncate(),
    );
    ui.add_space(HEADING_GAP);
}

fn folders_section(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) {
    if heading_with_button(ui, palette, content, FOLDERS_HEADING, ADD_FOLDER) {
        *action = Some(SourcesAction::AddFolder);
    }
    let columns = Columns::compute(content);
    header_row(ui, palette, content, &columns);
    let Some(snapshot) = view.snapshot else {
        return;
    };
    if snapshot.folders.is_empty() {
        no_agent_data_row(ui, palette, content);
        return;
    }
    for (index, folder) in snapshot.folders.iter().enumerate() {
        folder_row(ui, palette, view, folder, content, &columns, action);
        folder_notice(ui, palette, folder, content);
        not_counted_notice(ui, palette, folder, content);
        read_errors_notice(ui, palette, view, folder, content, action);
        if snapshot.last_folder_of(&folder.agent) == Some(index) {
            for health in snapshot
                .changed_formats
                .iter()
                .filter(|health| health.agent == folder.agent)
            {
                format_notice(ui, palette, health, content, action);
            }
        }
    }
}

fn otel_section(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) -> bool {
    let Some(snapshot) = view.snapshot else {
        return false;
    };
    let claude_name = FolderAgent::ClaudeCode.name();
    let mut folders = snapshot
        .folders
        .iter()
        .filter(|folder| folder.agent == claude_name)
        .peekable();
    if folders.peek().is_none() {
        return false;
    }
    section_heading(ui, palette, content, OTEL_HEADING);
    let columns = Columns::compute(content);
    for folder in folders {
        otel_row(ui, palette, view, folder, content, &columns, action);
        if let Some(failure) = view
            .state
            .otel
            .failure
            .as_ref()
            .filter(|failure| failure.folder == folder.path)
        {
            otel_notice(ui, palette, content, OTEL_CHANGE_FAILED, &failure.reason);
        }
    }
    if view.state.otel.managed {
        let refusal = OtelRefusal::ManagedEndpoint;
        otel_notice(ui, palette, content, &refusal.fact(), refusal.detail());
    }
    true
}

fn otel_row(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    folder: &SourceFolder,
    content: Rangef,
    columns: &Columns,
    action: &mut Option<SourcesAction>,
) {
    let otel = &view.state.otel;
    let on = otel.is_on(&folder.path);
    let available = !otel.managed && !folder.dimmed() && !folder.gone;
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    let text_top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let line = Rangef::new(text_top, text_top + TextSize::Small.line_height());

    let path = tilde_path(&folder.path, view.home);
    let switch_top = row.top() + (ROW - theme::SWITCH_HEIGHT) / 2.0;
    let mut switch_ui = child(
        ui,
        Rect::from_min_size(
            pos2(columns.switch.min, switch_top),
            vec2(theme::SWITCH_WIDTH, theme::SWITCH_HEIGHT),
        ),
        Align::Min,
    );
    if !on && !available {
        switch_ui.disable();
    }
    let quiet = !on && !available;
    if theme::switch(&mut switch_ui, &otel_switch_label(&path), on, palette).clicked() {
        *action = Some(if on {
            SourcesAction::TurnOffOtel(folder.path.clone())
        } else {
            SourcesAction::TurnOnOtel(folder.path.clone())
        });
    }

    let path_color = if quiet {
        palette.text_3
    } else {
        palette.text_2
    };
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(
                columns.agent.min,
                (columns.quota.min - COLUMN_GAP).max(columns.agent.min),
            ),
            line,
        ),
        Align::Min,
        Label::new(text(&path, TextSize::Small, Weight::Regular, path_color)).truncate(),
    )
    .on_hover_text(folder.path.to_string_lossy());

    let status = otel_status_label(on, otel.managed, folder.otel_last_event_ms, view.now_ms);
    let status_color = if on { palette.text } else { palette.text_3 };
    place(
        ui,
        Rect::from_x_y_ranges(Rangef::new(columns.quota.min, columns.actions.max), line),
        Align::Min,
        Label::new(text(
            &status,
            TextSize::Small,
            Weight::Regular,
            status_color,
        ))
        .truncate(),
    );
}

fn otel_notice(ui: &mut Ui, palette: &Palette, content: Rangef, fact: &str, detail: &str) {
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    notice_text(
        ui,
        palette,
        row,
        &NoticeText {
            fact,
            fact_color: palette.warn,
            fact_weight: Weight::Medium,
            detail: Some(detail),
            detail_color: palette.text_2,
            link: None,
        },
    );
}

fn dialog_window(ui: &Ui, palette: &Palette, title: &str, width: f32, body: impl FnOnce(&mut Ui)) {
    egui::Window::new(title)
        .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
        .resizable(false)
        .collapsible(false)
        .title_bar(false)
        .fixed_size(vec2(width, 0.0))
        .frame(
            Frame::window(ui.style())
                .fill(palette.bg)
                .stroke(Stroke::new(theme::HAIRLINE, palette.line_strong))
                .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS))
                .inner_margin(Margin::same(16)),
        )
        .show(ui.ctx(), |ui| {
            ui.spacing_mut().item_spacing = vec2(8.0, 0.0);
            body(ui);
        });
}

#[must_use]
pub fn otel_dialog(
    ui: &Ui,
    palette: &Palette,
    dialog: &OtelDialog,
    home: Option<&Path>,
    armed: bool,
) -> Option<OtelDialogChoice> {
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        return Some(OtelDialogChoice::Close);
    }
    let path = tilde_path(&dialog.folder, home);
    let mut choice = None;
    dialog_window(ui, palette, "OTEL", OTEL_DIALOG_WIDTH, |ui| {
        choice = match &dialog.plan {
            OtelPlan::Add(lines) => otel_consent_body(ui, palette, &path, lines),
            OtelPlan::Refused(refusal) => otel_refusal_body(ui, palette, &path, refusal),
        };
    });
    choice.filter(|choice| armed || *choice != OtelDialogChoice::TurnOn)
}

fn otel_consent_body(
    ui: &mut Ui,
    palette: &Palette,
    path: &str,
    lines: &[OtelLine],
) -> Option<OtelDialogChoice> {
    let mut choice = None;
    ui.add(Label::new(text(
        format!("Turn on OTEL for {path}"),
        TextSize::Body,
        Weight::Semibold,
        palette.text,
    )));
    ui.add_space(8.0);
    ui.add(
        Label::new(text(
            OTEL_CONSENT,
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .wrap(),
    );
    ui.add_space(12.0);
    Frame::new()
        .fill(palette.raised)
        .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS))
        .inner_margin(Margin::same(LINES_PAD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = vec2(0.0, LINE_GAP);
            for line in lines {
                ui.add(
                    Label::new(text(
                        line.json(),
                        TextSize::Small,
                        Weight::Regular,
                        palette.text,
                    ))
                    .wrap(),
                );
            }
        });
    ui.add_space(14.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if theme::outline_button(ui, OTEL_TURN_ON, palette).clicked() {
            choice = Some(OtelDialogChoice::TurnOn);
        }
        if theme::ghost_button(ui, "Cancel", palette).clicked() {
            choice = Some(OtelDialogChoice::Close);
        }
    });
    choice
}

fn otel_refusal_body(
    ui: &mut Ui,
    palette: &Palette,
    path: &str,
    refusal: &OtelRefusal,
) -> Option<OtelDialogChoice> {
    let mut choice = None;
    ui.add(Label::new(text(
        format!("OTEL stays off for {path}"),
        TextSize::Body,
        Weight::Semibold,
        palette.text,
    )));
    ui.add_space(8.0);
    ui.add(
        Label::new(text(
            refusal.fact(),
            TextSize::Small,
            Weight::Medium,
            palette.warn,
        ))
        .wrap(),
    );
    ui.add_space(4.0);
    ui.add(
        Label::new(text(
            refusal.detail(),
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .wrap(),
    );
    ui.add_space(14.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if theme::outline_button(ui, "Close", palette).clicked() {
            choice = Some(OtelDialogChoice::Close);
        }
    });
    choice
}

fn heading_with_button(
    ui: &mut Ui,
    palette: &Palette,
    content: Rangef,
    title: &str,
    button: &str,
) -> bool {
    let height = TextSize::Body.line_height().max(theme::SMALL_BUTTON_HEIGHT);
    let rect = allocate_row(ui, content, height);
    let title_top = rect.top() + (height - TextSize::Body.line_height()) / 2.0;
    place(
        ui,
        Rect::from_x_y_ranges(
            content,
            Rangef::new(title_top, title_top + TextSize::Body.line_height()),
        ),
        Align::Min,
        Label::new(text(title, TextSize::Body, Weight::Semibold, palette.text)).truncate(),
    );
    let button_top = rect.top() + (height - theme::SMALL_BUTTON_HEIGHT) / 2.0;
    let clicked = theme::small_ghost_button(
        &mut child(
            ui,
            Rect::from_x_y_ranges(
                content,
                Rangef::new(button_top, button_top + theme::SMALL_BUTTON_HEIGHT),
            ),
            Align::Max,
        ),
        button,
        palette,
    )
    .clicked();
    ui.add_space(HEADING_GAP - (height - TextSize::Body.line_height()) / 2.0);
    clicked
}

fn header_row(ui: &mut Ui, palette: &Palette, content: Rangef, columns: &Columns) {
    let row = allocate_row(ui, content, HEADER_ROW);
    let top = row.top() + (HEADER_ROW - TextSize::Caption.line_height()) / 2.0;
    let cell = |range: Rangef| {
        Rect::from_x_y_ranges(
            range,
            Rangef::new(top, top + TextSize::Caption.line_height()),
        )
    };
    let caption = |label: &str| {
        Label::new(text(
            label,
            TextSize::Caption,
            Weight::Medium,
            palette.text_3,
        ))
        .truncate()
    };
    if !columns.narrow {
        place(ui, cell(columns.agent), Align::Min, caption("Agent"));
    }
    place(ui, cell(columns.folder), Align::Min, caption("Data folder"));
    place(ui, cell(columns.sessions), Align::Max, caption("Sessions"));
    place(
        ui,
        cell(columns.last_read),
        Align::Max,
        caption("Last read"),
    );
    place(ui, cell(columns.quota), Align::Min, caption("Quota"));
}

fn no_agent_data_row(ui: &mut Ui, palette: &Palette, content: Rangef) {
    let row = allocate_row(ui, content, TWO_LINE_ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    let line = TextSize::Small.line_height();
    let top = row.top() + (TWO_LINE_ROW - 2.0 * line) / 2.0;
    place(
        ui,
        Rect::from_x_y_ranges(content, Rangef::new(top, top + line)),
        Align::Min,
        Label::new(text(
            NO_AGENT_DATA,
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .truncate(),
    );
    place(
        ui,
        Rect::from_x_y_ranges(content, Rangef::new(top + line, top + 2.0 * line)),
        Align::Min,
        Label::new(text(
            LOOKED_IN,
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .truncate(),
    );
}

fn folder_marks(
    ui: &mut Ui,
    palette: &Palette,
    folder: &SourceFolder,
    columns: &Columns,
    row: Rect,
    label: &str,
) -> bool {
    let switch_top = row.top() + (ROW - theme::SWITCH_HEIGHT) / 2.0;
    let switch = theme::switch(
        &mut child(
            ui,
            Rect::from_min_size(
                pos2(columns.switch.min, switch_top),
                vec2(theme::SWITCH_WIDTH, theme::SWITCH_HEIGHT),
            ),
            Align::Min,
        ),
        label,
        !folder.off,
        palette,
    );
    let dot_top = row.top() + (ROW - theme::DOT_SIZE) / 2.0;
    theme::dot(
        &mut child(
            ui,
            Rect::from_min_size(
                pos2(columns.agent.min, dot_top),
                Vec2::splat(theme::DOT_SIZE),
            ),
            Align::Min,
        ),
        if folder.dimmed() {
            palette.text_3
        } else {
            theme::agent_color(palette, &folder.agent)
        },
    );
    switch.clicked()
}

fn folder_row(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    folder: &SourceFolder,
    content: Rangef,
    columns: &Columns,
    action: &mut Option<SourcesAction>,
) {
    let row = allocate_row(ui, content, ROW);
    if view.state.selected.as_ref() == Some(&folder.path) {
        ui.painter().rect_filled(
            Rect::from_x_y_ranges(content, row.y_range()),
            0.0,
            palette.raised,
        );
    }
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    let text_top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let line = Rangef::new(text_top, text_top + TextSize::Small.line_height());
    let small = |value: &str, color: Color32| {
        Label::new(text(value, TextSize::Small, Weight::Regular, color)).truncate()
    };
    let dimmed = folder.dimmed();
    let tone = |color: Color32| if dimmed { palette.text_3 } else { color };

    let path = tilde_path(&folder.path, view.home);
    if folder_marks(ui, palette, folder, columns, row, &path) {
        *action = Some(SourcesAction::SetFolderOn(folder.path.clone(), folder.off));
    }
    if !columns.narrow {
        place(
            ui,
            Rect::from_x_y_ranges(
                Rangef::new(
                    (columns.agent.min + theme::DOT_SIZE + DOT_TEXT_GAP).min(columns.agent.max),
                    columns.agent.max,
                ),
                line,
            ),
            Align::Min,
            small(&folder.agent, tone(palette.text)),
        );
    }

    let folder_response = place(
        ui,
        Rect::from_x_y_ranges(columns.folder, line),
        Align::Min,
        small(&path, tone(palette.text_2)),
    );
    folder_response.on_hover_text(folder.path.to_string_lossy());

    place(
        ui,
        Rect::from_x_y_ranges(columns.sessions, line),
        Align::Max,
        small(&format_count(folder.sessions), tone(palette.text)),
    );

    let reading = view.state.reading.contains(&folder.path);
    let last_read = if folder.off {
        OFF.to_string()
    } else if reading {
        READING.to_string()
    } else {
        last_read_label(folder.last_read_ms, view.now_ms)
    };
    place(
        ui,
        Rect::from_x_y_ranges(columns.last_read, line),
        Align::Max,
        small(&last_read, tone(palette.text)),
    );
    folder_quota_cell(
        ui,
        palette,
        view,
        folder,
        Rect::from_x_y_ranges(columns.quota, line),
        dimmed,
        action,
    );

    let button_top = row.top() + (ROW - theme::SMALL_BUTTON_HEIGHT) / 2.0;
    let mut buttons = child(
        ui,
        Rect::from_x_y_ranges(
            columns.actions,
            Rangef::new(button_top, button_top + theme::SMALL_BUTTON_HEIGHT),
        ),
        Align::Max,
    );
    buttons.spacing_mut().item_spacing = vec2(ACTION_GAP, 0.0);
    if theme::small_ghost_button(&mut buttons, "Open folder", palette).clicked() {
        *action = Some(SourcesAction::OpenFolder(folder.path.clone()));
    }
    let rescan = buttons
        .add_enabled_ui(!reading && !dimmed && !folder.gone, |ui| {
            theme::small_ghost_button(ui, "Rescan", palette)
        })
        .inner;
    if rescan.clicked() {
        *action = Some(SourcesAction::Rescan(folder.path.clone()));
    }
}

fn folder_quota_cell(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    folder: &SourceFolder,
    cell: Rect,
    dimmed: bool,
    action: &mut Option<SourcesAction>,
) {
    let quota_col = cell.x_range();
    let line = cell.y_range();
    let fetched_at_ms = active_quota_fetched_at_ms(&folder.quota_windows, view.now_ms);
    let quota_label = quota_status_label(fetched_at_ms, view.now_ms);
    let show_refresh =
        folder.agent == FolderAgent::Codex.name() && view.state.codex_refresh.is_available();
    let refresh_width = if show_refresh {
        theme::galley(
            ui,
            text(
                REFRESH_QUOTA,
                TextSize::Small,
                Weight::Regular,
                palette.text,
            ),
        )
        .size()
        .x + NOTICE_GAP
    } else {
        0.0
    };
    let status_max = (quota_col.max - refresh_width).max(quota_col.min);
    let status_color = if dimmed {
        palette.text_3
    } else {
        palette.text_2
    };
    let status_width = theme::galley(
        ui,
        text(&quota_label, TextSize::Small, Weight::Regular, status_color),
    )
    .size()
    .x;
    let quota_response = place(
        ui,
        Rect::from_x_y_ranges(Rangef::new(quota_col.min, status_max), line),
        Align::Min,
        Label::new(text(
            &quota_label,
            TextSize::Small,
            Weight::Regular,
            status_color,
        ))
        .truncate(),
    );
    if let Some(now) = Local.timestamp_millis_opt(view.now_ms).single()
        && let Some(tip) = format_quota_tooltip(&folder.quota_windows, view.now_ms, now)
    {
        quota_response.on_hover_text(tip);
    }
    if show_refresh {
        let link_left =
            quota_col.min + status_width.min((status_max - quota_col.min).max(0.0)) + NOTICE_GAP;
        let enabled = !dimmed && !folder.gone && !view.state.codex_refresh.is_refreshing();
        let mut link_ui = child(
            ui,
            Rect::from_x_y_ranges(Rangef::new(link_left, quota_col.max.max(link_left)), line),
            Align::Min,
        );
        let refresh_resp = link_ui
            .add_enabled_ui(enabled, |ui| theme::link(ui, REFRESH_QUOTA, palette))
            .inner;
        if refresh_resp.clicked() {
            *action = Some(SourcesAction::RefreshQuota(folder.path.clone()));
        }
    }
}

fn folder_notice(ui: &mut Ui, palette: &Palette, folder: &SourceFolder, content: Rangef) {
    let (fact, detail, quiet) = if folder.gone && folder.off {
        (FOLDER_NOT_FOUND, GONE_KEPT_HIDDEN, true)
    } else if folder.gone {
        (FOLDER_NOT_FOUND, GONE_KEPT, false)
    } else if folder.blocked && !folder.off {
        (IN_PROTECTED_PLACE, TURN_ON_PROTECTED, false)
    } else {
        return;
    };
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    notice_text(
        ui,
        palette,
        row,
        &NoticeText {
            fact,
            fact_color: if quiet { palette.text_3 } else { palette.warn },
            fact_weight: Weight::Medium,
            detail: Some(detail),
            detail_color: if quiet {
                palette.text_3
            } else {
                palette.text_2
            },
            link: None,
        },
    );
}

#[must_use]
pub fn not_counted_fact(sessions: u64) -> String {
    let noun = if sessions == 1 { "Session" } else { "Sessions" };
    format!("{} {noun} not counted", format_count(sessions))
}

fn not_counted_notice(ui: &mut Ui, palette: &Palette, folder: &SourceFolder, content: Rangef) {
    if folder.sessions_not_counted == 0 {
        return;
    }
    let quiet = folder.dimmed();
    let fact = not_counted_fact(folder.sessions_not_counted);
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    notice_text(
        ui,
        palette,
        row,
        &NoticeText {
            fact: &fact,
            fact_color: if quiet { palette.text_3 } else { palette.warn },
            fact_weight: Weight::Medium,
            detail: Some(OLD_CODEX_FORMAT),
            detail_color: if quiet {
                palette.text_3
            } else {
                palette.text_2
            },
            link: None,
        },
    );
}

fn read_errors_notice(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    folder: &SourceFolder,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) {
    if folder.read_errors_total == 0 {
        return;
    }
    let expanded = view.expanded.contains(&folder.path);
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    let fact = read_errors_fact(folder.read_errors_total);
    let toggle = if expanded { "Show less" } else { "Show" };
    let clicked = notice_text(
        ui,
        palette,
        row,
        &NoticeText {
            fact: &fact,
            fact_color: palette.warn,
            fact_weight: Weight::Medium,
            detail: None,
            detail_color: palette.text_2,
            link: Some(toggle),
        },
    )
    .is_some_and(|response| response.clicked());
    if clicked {
        *action = Some(SourcesAction::ToggleReadErrors(folder.path.clone()));
    }
    if !expanded {
        return;
    }
    let line = TextSize::Small.line_height();
    for error in &folder.read_errors {
        let rect = allocate_row(ui, content, line);
        place(
            ui,
            rect,
            Align::Min,
            Label::new(text(
                read_error_line(error),
                TextSize::Small,
                Weight::Regular,
                palette.text_2,
            ))
            .truncate(),
        );
    }
    ui.add_space(ERROR_LIST_BOTTOM);
}

fn format_notice(
    ui: &mut Ui,
    palette: &Palette,
    health: &FormatHealth,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) {
    let row = allocate_row(ui, content, ROW);
    theme::hairline_at(ui.painter(), content, row.top(), palette.line);
    let fact = format_change_fact(health);
    let counters = format_change_counters(health);
    let clicked = notice_text(
        ui,
        palette,
        row,
        &NoticeText {
            fact: &fact,
            fact_color: palette.warn,
            fact_weight: Weight::Medium,
            detail: Some(&counters),
            detail_color: palette.text_2,
            link: Some("Report"),
        },
    )
    .is_some_and(|response| response.clicked());
    if clicked {
        *action = Some(SourcesAction::Report(format_report_url(
            health,
            env!("CARGO_PKG_VERSION"),
            &os_label(),
        )));
    }
}

fn history_and_settings_section(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    content: Rangef,
    action: &mut Option<SourcesAction>,
) {
    let col_width = ((content.span() - TWO_COL_GAP) / 2.0).max(0.0);
    let history_col = Rangef::new(content.min, content.min + col_width);
    let settings_col = Rangef::new(
        (history_col.max + TWO_COL_GAP).min(content.max),
        content.max,
    );
    let top = ui.cursor().top();
    let max_bottom = top + 10_000.0;

    let mut left_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_x_y_ranges(
                history_col,
                Rangef::new(top, max_bottom),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    left_ui.spacing_mut().item_spacing = Vec2::ZERO;
    history_section(&mut left_ui, palette, view, history_col, action);

    let mut right_ui = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_x_y_ranges(
                settings_col,
                Rangef::new(top, max_bottom),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    right_ui.spacing_mut().item_spacing = Vec2::ZERO;
    settings_section(&mut right_ui, palette, view, settings_col, action);

    let height = (left_ui.cursor().top().max(right_ui.cursor().top()) - top).max(0.0);
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
}

fn history_section(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    column: Rangef,
    action: &mut Option<SourcesAction>,
) {
    section_heading(ui, palette, column, HISTORY_HEADING);
    let history: Option<&HistoryInfo> = view.snapshot.map(|s| &s.history);
    let size_text = history.map_or_else(
        || "\u{2014}".to_string(),
        |info| format_index_size(info.index_size_bytes),
    );
    value_row(
        ui,
        palette,
        column,
        INDEX_SIZE_LABEL,
        &size_text,
        palette.text,
    );

    let (oldest_text, oldest_color) = match history.and_then(|info| info.oldest_day_ms) {
        Some(ms) => (oldest_day_label(Some(ms)), palette.text),
        None if history.is_some() => ("None".to_string(), palette.text_3),
        None => ("\u{2014}".to_string(), palette.text_3),
    };
    value_row(
        ui,
        palette,
        column,
        OLDEST_DAY_LABEL,
        &oldest_text,
        oldest_color,
    );

    let full_index_path = history.and_then(|info| info.index_path.as_deref());
    let display_dir = full_index_path
        .map(|p| p.parent().unwrap_or(p))
        .or(view.state.app_dir.as_deref());
    let path_label =
        display_dir.map_or_else(|| "\u{2014}".to_string(), |dir| tilde_path(dir, view.home));
    let row = allocate_row(ui, column, ROW);
    theme::hairline_at(ui.painter(), column, row.top(), palette.line);
    let button_top = row.top() + (ROW - theme::BUTTON_HEIGHT) / 2.0;
    let mut btn_ui = child(
        ui,
        Rect::from_x_y_ranges(
            column,
            Rangef::new(button_top, button_top + theme::BUTTON_HEIGHT),
        ),
        Align::Max,
    );
    let button_resp = btn_ui
        .add_enabled_ui(!view.state.history_delete.is_deleting(), |ui| {
            theme::outline_button(ui, DELETE_HISTORY, palette)
        })
        .inner;
    let button_left = button_resp.rect.left();
    let text_top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let path_resp = place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(column.min, (button_left - COLUMN_GAP).max(column.min)),
            Rangef::new(text_top, text_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(
            &path_label,
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .truncate(),
    );
    if let Some(full) = full_index_path {
        path_resp.on_hover_text(full.to_string_lossy());
    }
    if let Some(choice) = delete_history_menu(&button_resp, palette) {
        *action = Some(choice);
    }
}

fn value_row(
    ui: &mut Ui,
    palette: &Palette,
    column: Rangef,
    label: &str,
    value: &str,
    value_color: Color32,
) {
    let row = allocate_row(ui, column, ROW);
    theme::hairline_at(ui.painter(), column, row.top(), palette.line);
    let text_top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let line = Rangef::new(text_top, text_top + TextSize::Small.line_height());
    let val_galley = theme::galley(
        ui,
        text(value, TextSize::Small, Weight::Medium, value_color),
    );
    let val_left = (column.max - val_galley.size().x).max(column.min);
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(column.min, (val_left - COLUMN_GAP).max(column.min)),
            line,
        ),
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
        Rect::from_x_y_ranges(Rangef::new(val_left, column.max), line),
        Align::Max,
        Label::new(text(value, TextSize::Small, Weight::Medium, value_color)).truncate(),
    );
}

fn delete_history_menu(button: &Response, palette: &Palette) -> Option<SourcesAction> {
    let frame = Frame::new()
        .fill(palette.bg)
        .stroke(Stroke::new(theme::HAIRLINE, palette.line_strong))
        .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS))
        .inner_margin(Margin::same(MENU_PAD));
    let content_width = MENU_WIDTH - 2.0 * f32::from(MENU_PAD) - 2.0 * theme::HAIRLINE;
    Popup::from_toggle_button_response(button)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .align(RectAlign::BOTTOM_END)
        .align_alternatives(&[
            RectAlign::TOP_END,
            RectAlign::BOTTOM_START,
            RectAlign::TOP_START,
        ])
        .gap(MENU_GAP)
        .width(content_width)
        .frame(frame)
        .accessible_name(DELETE_HISTORY)
        .show(|ui| {
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let before = menu_option_row(ui, palette, DELETE_BEFORE_DATE);
            let all = menu_option_row(ui, palette, DELETE_EVERYTHING);
            if before {
                Some(SourcesAction::OpenDeleteBeforeDate)
            } else if all {
                Some(SourcesAction::OpenDeleteEverything)
            } else {
                None
            }
        })
        .and_then(|inner| inner.inner)
}

fn menu_option_row(ui: &mut Ui, palette: &Palette, label: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), OPTION_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        if hovered {
            painter.rect_filled(rect, CornerRadius::same(OPTION_RADIUS), palette.hover);
        }
        let color = if hovered {
            palette.text
        } else {
            palette.text_2
        };
        let text_top = rect.center().y - TextSize::Small.line_height() / 2.0;
        let text_rect = Rect::from_x_y_ranges(
            Rangef::new(rect.left() + OPTION_INSET, rect.right() - OPTION_INSET),
            Rangef::new(text_top, text_top + TextSize::Small.line_height()),
        );
        ui.new_child(UiBuilder::new().max_rect(text_rect))
            .add(Label::new(text(label, TextSize::Small, Weight::Regular, color)).truncate());
    }
    response.clicked()
}

pub fn delete_history_dialog(
    ui: &Ui,
    palette: &Palette,
    dialog: &mut Option<DeleteHistoryDialog>,
    now_ms: i64,
) -> Option<HistoryCut> {
    let current = dialog.as_mut()?;
    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
        *dialog = None;
        return None;
    }
    let mut confirmed = None;
    let mut close = false;
    dialog_window(
        ui,
        palette,
        "Delete history",
        DIALOG_WIDTH,
        |ui| match current {
            DeleteHistoryDialog::BeforeDate { date } => {
                (confirmed, close) = before_date_dialog_body(ui, palette, date);
            }
            DeleteHistoryDialog::Everything => {
                (confirmed, close) = everything_dialog_body(ui, palette, now_ms);
            }
        },
    );
    if close {
        *dialog = None;
    }
    confirmed
}

fn before_date_dialog_body(
    ui: &mut Ui,
    palette: &Palette,
    date: &mut String,
) -> (Option<HistoryCut>, bool) {
    let mut confirmed = None;
    let mut close = false;
    ui.add(Label::new(text(
        "Delete history before a date",
        TextSize::Body,
        Weight::Semibold,
        palette.text,
    )));
    ui.add_space(8.0);
    ui.add(
        Label::new(text(
            "Removes saved history before this date across every data folder. Logs still on disk below it will not be imported again.",
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .wrap(),
    );
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.add(Label::new(text(
            "Date",
            TextSize::Small,
            Weight::Medium,
            palette.text_2,
        )));
        theme::search_field(ui, date, "YYYY-MM-DD", 140.0, palette);
    });
    let cutoff = parse_local_date_start_ms(date);
    if !date.trim().is_empty() && cutoff.is_none() {
        ui.add_space(6.0);
        ui.add(Label::new(text(
            "Enter a date as YYYY-MM-DD",
            TextSize::Caption,
            Weight::Regular,
            palette.warn,
        )));
    }
    ui.add_space(14.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        let delete_btn = ui
            .add_enabled_ui(cutoff.is_some(), |ui| {
                theme::outline_button(ui, "Delete", palette)
            })
            .inner;
        if delete_btn.clicked()
            && let Some(ms) = cutoff
        {
            confirmed = Some(HistoryCut::Before(ms));
            close = true;
        }
        if theme::ghost_button(ui, "Cancel", palette).clicked() {
            close = true;
        }
    });
    (confirmed, close)
}

fn everything_dialog_body(
    ui: &mut Ui,
    palette: &Palette,
    now_ms: i64,
) -> (Option<HistoryCut>, bool) {
    let mut confirmed = None;
    let mut close = false;
    ui.add(Label::new(text(
        "Delete all history?",
        TextSize::Body,
        Weight::Semibold,
        palette.text,
    )));
    ui.add_space(8.0);
    ui.add(
        Label::new(text(
            "Removes all saved history across every data folder. Logs currently on disk will not be imported again.",
            TextSize::Small,
            Weight::Regular,
            palette.text_2,
        ))
        .wrap(),
    );
    ui.add_space(14.0);
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        if theme::outline_button(ui, "Delete everything", palette).clicked() {
            confirmed = Some(HistoryCut::All(now_ms));
            close = true;
        }
        if theme::ghost_button(ui, "Cancel", palette).clicked() {
            close = true;
        }
    });
    (confirmed, close)
}

fn settings_section(
    ui: &mut Ui,
    palette: &Palette,
    view: &SourcesView<'_>,
    column: Rangef,
    action: &mut Option<SourcesAction>,
) {
    section_heading(ui, palette, column, "Settings");
    let login_on = view.state.start_at_login.unwrap_or(false);
    if switch_row(
        ui,
        palette,
        column,
        START_AT_LOGIN,
        login_on,
        view.state.start_at_login.is_some(),
    ) {
        *action = Some(SourcesAction::SetStartAtLogin(!login_on));
    }
    if switch_row(
        ui,
        palette,
        column,
        PROTECTED_SWITCH,
        view.state.read_protected,
        true,
    ) {
        *action = Some(SourcesAction::SetReadProtected(!view.state.read_protected));
    }

    let unresolved = view
        .snapshot
        .map_or(0, |snapshot| snapshot.unresolved_protected_sessions);
    if unresolved > 0 {
        let fact = protected_fact(unresolved);
        wrapped_notice_row(ui, palette, column, &fact, palette.text_2, Weight::Regular);
    }
    if view.state.protected_denied {
        wrapped_notice_row(
            ui,
            palette,
            column,
            PROTECTED_DENIED,
            palette.warn,
            Weight::Medium,
        );
    }
}

fn wrapped_notice_row(
    ui: &mut Ui,
    palette: &Palette,
    column: Rangef,
    fact: &str,
    color: Color32,
    weight: Weight,
) {
    let width = theme::galley(ui, text(fact, TextSize::Small, weight, color))
        .size()
        .x;
    if width <= column.span() {
        let row = allocate_row(ui, column, ROW);
        theme::hairline_at(ui.painter(), column, row.top(), palette.line);
        notice_text(
            ui,
            palette,
            row,
            &NoticeText {
                fact,
                fact_color: color,
                fact_weight: weight,
                detail: None,
                detail_color: palette.text_2,
                link: None,
            },
        );
        return;
    }
    let row = allocate_row(ui, column, TWO_LINE_ROW);
    theme::hairline_at(ui.painter(), column, row.top(), palette.line);
    let line = TextSize::Small.line_height() * 2.0;
    let top = row.top() + (TWO_LINE_ROW - line) / 2.0;
    place(
        ui,
        Rect::from_x_y_ranges(column, Rangef::new(top, top + line)),
        Align::Min,
        Label::new(text(fact, TextSize::Small, weight, color)).wrap(),
    );
}

fn switch_row(
    ui: &mut Ui,
    palette: &Palette,
    column: Rangef,
    label: &str,
    on: bool,
    enabled: bool,
) -> bool {
    let row = allocate_row(ui, column, ROW);
    theme::hairline_at(ui.painter(), column, row.top(), palette.line);
    let text_top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let switch_left = column.max - theme::SWITCH_WIDTH;
    let label_color = if enabled {
        palette.text_2
    } else {
        palette.text_3
    };
    place(
        ui,
        Rect::from_x_y_ranges(
            Rangef::new(column.min, (switch_left - COLUMN_GAP).max(column.min)),
            Rangef::new(text_top, text_top + TextSize::Small.line_height()),
        ),
        Align::Min,
        Label::new(text(label, TextSize::Small, Weight::Regular, label_color)).truncate(),
    );
    let switch_top = row.top() + (ROW - theme::SWITCH_HEIGHT) / 2.0;
    let mut switch_ui = child(
        ui,
        Rect::from_min_size(
            pos2(switch_left, switch_top),
            vec2(theme::SWITCH_WIDTH, theme::SWITCH_HEIGHT),
        ),
        Align::Min,
    );
    if !enabled {
        switch_ui.disable();
    }
    theme::switch(&mut switch_ui, label, on, palette).clicked()
}

#[must_use]
pub fn crash_fact(crashed_ms: i64, now_ms: i64) -> String {
    use chrono::{Local, TimeZone};
    let (Some(at), Some(now)) = (
        Local.timestamp_millis_opt(crashed_ms).single(),
        Local.timestamp_millis_opt(now_ms).single(),
    ) else {
        return "Lumeter crashed".to_string();
    };
    let clock = at.format("%H:%M");
    let days = (now.date_naive() - at.date_naive()).num_days();
    match days {
        0 => format!("Lumeter crashed at {clock} today"),
        1 => format!("Lumeter crashed at {clock} yesterday"),
        _ => format!("Lumeter crashed at {clock} on {}", at.format("%-d %b")),
    }
}

struct NoticeText<'a> {
    fact: &'a str,
    fact_color: Color32,
    fact_weight: Weight,
    detail: Option<&'a str>,
    detail_color: Color32,
    link: Option<&'a str>,
}

fn notice_text(
    ui: &mut Ui,
    palette: &Palette,
    row: Rect,
    notice: &NoticeText<'_>,
) -> Option<Response> {
    let top = row.top() + (ROW - TextSize::Small.line_height()) / 2.0;
    let line = Rangef::new(top, top + TextSize::Small.line_height());
    let fact = text(
        notice.fact,
        TextSize::Small,
        notice.fact_weight,
        notice.fact_color,
    );
    let link_width = notice.link.map_or(0.0, |label| {
        theme::galley(
            ui,
            text(label, TextSize::Small, Weight::Regular, palette.text),
        )
        .size()
        .x + NOTICE_GAP
    });
    let text_right = (row.right() - link_width).max(row.left());
    let fact_width = theme::galley(ui, fact.clone()).size().x;
    let fact_response = place(
        ui,
        Rect::from_x_y_ranges(Rangef::new(row.left(), text_right), line),
        Align::Min,
        Label::new(fact).truncate(),
    );
    let mut end = row.left() + fact_width.min(fact_response.rect.width().max(0.0));
    if let Some(detail) = notice.detail {
        let left = (end + NOTICE_GAP).min(text_right);
        let response = place(
            ui,
            Rect::from_x_y_ranges(Rangef::new(left, text_right), line),
            Align::Min,
            Label::new(text(
                detail,
                TextSize::Small,
                Weight::Regular,
                notice.detail_color,
            ))
            .truncate(),
        );
        end = response.rect.right();
    }
    let label = notice.link?;
    let left = end + NOTICE_GAP;
    let mut link_ui = child(
        ui,
        Rect::from_x_y_ranges(Rangef::new(left, row.right().max(left)), line),
        Align::Min,
    );
    Some(theme::link(&mut link_ui, label, palette))
}

fn allocate_row(ui: &mut Ui, x: Rangef, height: f32) -> Rect {
    let top = ui.cursor().top();
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    Rect::from_x_y_ranges(x, Rangef::new(top, top + height))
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
