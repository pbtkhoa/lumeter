use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
use winit::window::WindowId;

use crate::crash::{Crash, recent_crash};
use crate::index::{HistoryCut, Index, NEWER_INDEX_MESSAGE};
use crate::ingest::{IngestEvent, IngestSender, IngestSetup, ScanProgress, spawn_ingest};
use crate::instance::{Instance, Message};
use crate::login::LoginEntry;
use crate::otel::setup::{
    OtelPlan, OtelRefusal, OtelSetupError, OtelSetupPaths, managed_endpoint_fixed, plan_otel,
    turn_off_otel, turn_on_otel,
};
use crate::project::ProtectedAccess;
use crate::query::{
    ExportKind, ExportOutcome, ExportRequest, Filter, LiveSnapshot, QueryRequest, QueryResponse,
    QuerySlot, spawn_query_thread,
};
use crate::quota::codex::{
    CodexRefreshController, DEFAULT_REFRESH_TIMEOUT, find_codex_binary, refresh_codex_quota,
};
use crate::settings::SettingsFile;
use crate::source::folders::{DataFolder, FolderAgent, FolderOrigin, FolderSet};
use crate::source::watch::WatchHandle;
use crate::source::watch::spawn_watch_thread;
use crate::ui::popover::{PopoverEvent, PopoverWindow};
use crate::ui::sources::{
    CodexRefreshState, HistoryDeleteState, IndexStatus, OtelDialog, OtelFailure, OtelState,
    SourcesState,
};
use crate::ui::window::{DashboardSetup, DashboardWindow, FilterState};

#[derive(Debug)]
pub enum AppEvent {
    Response(Box<QueryResponse>),
    AccessKit(egui_winit::accesskit_winit::Event),
    TrayIcon(tray_icon::TrayIconEvent),
    Menu(MenuEvent),
    IndexChanged,
    IndexRecovered(PathBuf),
    QuotaChanged,
    Scan(Option<ScanProgress>),
    OneMinuteTick,
    OpenDashboard,
    RefreshPage,
    RefreshDetail,
    ToggleHide,
    Export(ExportKind),
    Rescan(PathBuf),
    Rescanned(PathBuf),
    DeleteHistory(crate::index::HistoryCut),
    HistoryDeleted,
    RefreshCodexQuota(PathBuf),
    CodexQuotaRefreshDone,
    SetFolderOn(PathBuf, bool),
    AddFolder,
    SetReadProtected(bool),
    SetStartAtLogin(bool),
    PlanOtel(PathBuf),
    ConfirmOtel(PathBuf),
    CloseOtelDialog,
    TurnOffOtel(PathBuf),
    ProtectedDenied,
    Quit,
}

impl From<egui_winit::accesskit_winit::Event> for AppEvent {
    fn from(event: egui_winit::accesskit_winit::Event) -> Self {
        Self::AccessKit(event)
    }
}

pub struct TrayApp {
    tray: Option<TrayIcon>,
    tray_title: String,
    dashboard: Option<DashboardWindow>,
    popover: Option<PopoverWindow>,
    query_slot: Arc<QuerySlot>,
    folders: FolderSet,
    watch: Option<WatchHandle>,
    initial_title: String,
    open_dashboard_id: Option<MenuId>,
    quit_id: Option<MenuId>,
    open_dashboard: bool,
    scan: Option<ScanProgress>,
    proxy: EventLoopProxy<AppEvent>,
    last_live_query: Instant,
    last_closed_popover: Instant,
    last_live_snapshot: Option<LiveSnapshot>,
    filter_state: FilterState,
    settings: SettingsFile,
    export_dir: Option<PathBuf>,
    home_dir: PathBuf,
    sources_state: SourcesState,
    protected: Arc<ProtectedAccess>,
    ingest: Option<IngestSender>,
    codex_refresh: CodexRefreshController,
    login: Option<LoginEntry>,
    app_dir: PathBuf,
    otel_paths: OtelSetupPaths,
    newer_index_version: bool,
}

pub struct TraySetup {
    pub folders: FolderSet,
    pub initial_title: String,
    pub open_dashboard: bool,
    pub settings: SettingsFile,
    pub home_dir: PathBuf,
    pub protected: Arc<ProtectedAccess>,
    pub ingest: Option<IngestSender>,
    pub login: Option<LoginEntry>,
    pub app_dir: PathBuf,
    pub otel_paths: OtelSetupPaths,
    pub index_status: IndexStatus,
}

pub const NO_AGENT_DATA_IN_FOLDER: &str =
    "No Claude Code, Codex or Antigravity data in this folder";

const LIVE_THROTTLE: Duration = Duration::from_secs(5);
const SCAN_LINE_AFTER: Duration = Duration::from_secs(1);

impl TrayApp {
    #[must_use]
    pub fn new(
        query_slot: Arc<QuerySlot>,
        proxy: EventLoopProxy<AppEvent>,
        setup: TraySetup,
    ) -> Self {
        let TraySetup {
            folders,
            initial_title,
            open_dashboard,
            settings,
            home_dir,
            protected,
            ingest,
            login,
            app_dir,
            otel_paths,
            index_status,
        } = setup;
        let newer_index_version = matches!(index_status, IndexStatus::NewerVersion);
        query_slot.set_hide(settings.settings().hide);
        let downloads_dir = home_dir.join("Downloads");
        let sources_state = SourcesState {
            codex_refresh: CodexRefreshState::from_available(
                !newer_index_version && find_codex_binary(Some(&home_dir)).is_some(),
            ),
            read_protected: settings.settings().read_protected_folders,
            settings_unreadable: settings.was_unreadable(),
            index_status,
            start_at_login: login.as_ref().map(|_| settings.settings().start_at_login),
            crash: recent_crash(&app_dir, chrono::Utc::now()),
            app_dir: Some(app_dir.clone()),
            otel: OtelState {
                on: settings
                    .settings()
                    .otel_folders
                    .iter()
                    .map(|entry| entry.path.clone())
                    .collect(),
                managed: managed_endpoint_fixed(&otel_paths.managed_dir),
                ..OtelState::default()
            },
            ..SourcesState::default()
        };
        Self {
            tray: None,
            tray_title: String::new(),
            dashboard: None,
            popover: None,
            query_slot,
            folders,
            watch: None,
            initial_title,
            open_dashboard_id: None,
            quit_id: None,
            open_dashboard,
            scan: None,
            proxy,
            last_live_query: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
            last_closed_popover: Instant::now()
                .checked_sub(Duration::from_secs(10))
                .unwrap_or_else(Instant::now),
            last_live_snapshot: None,
            filter_state: FilterState::default(),
            settings,
            export_dir: downloads_dir.is_dir().then_some(downloads_dir),
            home_dir,
            sources_state,
            protected,
            ingest,
            codex_refresh: CodexRefreshController::new(),
            login,
            app_dir,
            otel_paths,
            newer_index_version,
        }
    }

    fn check_crash(&mut self) {
        let crash: Option<Crash> = recent_crash(&self.app_dir, chrono::Utc::now());
        if self.sources_state.crash != crash {
            self.sources_state.crash = crash;
            self.push_sources_state();
        }
    }

    fn set_start_at_login(&mut self, on: bool) {
        let Some(entry) = &self.login else {
            return;
        };
        let _ = self
            .settings
            .update(|settings| settings.start_at_login = on);
        let _ = entry.sync(on);
        self.sources_state.start_at_login = Some(on);
        self.push_sources_state();
    }

    fn plan_otel(&mut self, folder: PathBuf) {
        if FolderAgent::detect(&folder) != FolderAgent::ClaudeCode {
            return;
        }
        self.sources_state.otel.failure = None;
        let plan = plan_otel(&folder, &self.otel_paths);
        self.open_otel_dialog(folder, plan);
        self.push_sources_state();
    }

    fn open_otel_dialog(&mut self, folder: PathBuf, plan: OtelPlan) {
        self.sources_state.otel.managed =
            matches!(plan, OtelPlan::Refused(OtelRefusal::ManagedEndpoint));
        self.sources_state.otel.dialog = Some(OtelDialog { folder, plan });
    }

    fn confirm_otel(&mut self, folder: PathBuf) {
        let shown = match self.sources_state.otel.dialog.take() {
            Some(OtelDialog {
                folder: shown_folder,
                plan: OtelPlan::Add(lines),
            }) if shown_folder == folder => lines,
            _ => {
                self.push_sources_state();
                return;
            }
        };
        let now_ms = chrono::Utc::now().timestamp_millis();
        match turn_on_otel(
            &mut self.settings,
            &folder,
            &self.otel_paths,
            &shown,
            now_ms,
        ) {
            Ok(()) => {
                if !self.sources_state.otel.is_on(&folder) {
                    self.sources_state.otel.on.push(folder);
                }
                self.sync_otel();
            }
            Err(OtelSetupError::Refused(refusal)) => {
                self.open_otel_dialog(folder, OtelPlan::Refused(refusal));
            }
            Err(OtelSetupError::Changed(plan)) => self.open_otel_dialog(folder, plan),
            Err(err) => self.otel_failed(folder, &err),
        }
        self.push_sources_state();
    }

    fn close_otel_dialog(&mut self) {
        if self.sources_state.otel.dialog.take().is_some() {
            self.push_sources_state();
        }
    }

    fn turn_off_otel(&mut self, folder: &Path) {
        self.sources_state.otel.failure = None;
        match turn_off_otel(&mut self.settings, folder) {
            Ok(()) => {
                self.sources_state.otel.on.retain(|on| on != folder);
                self.sync_otel();
            }
            Err(err) => self.otel_failed(folder.to_path_buf(), &err),
        }
        self.push_sources_state();
    }

    fn sync_otel(&self) {
        if let Some(ingest) = &self.ingest {
            ingest.sync_otel();
        }
    }

    fn otel_failed(&mut self, folder: PathBuf, err: &OtelSetupError) {
        self.sources_state.otel.failure = Some(OtelFailure {
            folder,
            reason: err.to_string(),
        });
    }

    fn check_managed_otel(&mut self) {
        let managed = managed_endpoint_fixed(&self.otel_paths.managed_dir);
        if self.sources_state.otel.managed != managed {
            self.sources_state.otel.managed = managed;
            self.push_sources_state();
        }
    }

    fn push_sources_state(&mut self) {
        if let Some(dashboard) = &mut self.dashboard {
            dashboard.set_sources_state(self.sources_state.clone());
        }
    }

    fn rescan(&mut self, folder: PathBuf) {
        let Some(ingest) = &self.ingest else {
            return;
        };
        if !self.folders.read().contains(&folder) {
            return;
        }
        if self.sources_state.reading.insert(folder.clone()) {
            ingest.rescan(folder);
            self.push_sources_state();
        }
    }

    fn refresh_codex_quota(&mut self, folder: PathBuf) {
        if self.codex_refresh.is_running() {
            return;
        }
        let Some(ingest) = self.ingest.clone() else {
            return;
        };
        if !self.folders.read().contains(&folder) {
            return;
        }
        let Some(codex_bin) = find_codex_binary(Some(&self.home_dir)) else {
            if self.sources_state.codex_refresh != CodexRefreshState::Unavailable {
                self.sources_state.codex_refresh = CodexRefreshState::Unavailable;
                self.push_sources_state();
            }
            return;
        };
        self.sources_state.codex_refresh = CodexRefreshState::Refreshing(folder.clone());
        self.push_sources_state();
        let controller = self.codex_refresh.clone();
        let proxy = self.proxy.clone();
        thread::spawn(move || {
            if let Ok(windows) = refresh_codex_quota(
                &codex_bin,
                Some(&folder),
                DEFAULT_REFRESH_TIMEOUT,
                &controller,
                crate::ingest::now_ms,
            ) {
                ingest.store_quota(folder, FolderAgent::Codex.name(), windows);
            }
            let _ = proxy.send_event(AppEvent::CodexQuotaRefreshDone);
        });
    }

    fn codex_quota_refresh_done(&mut self) {
        if self.sources_state.codex_refresh.is_refreshing() {
            self.sources_state.codex_refresh = CodexRefreshState::from_available(
                find_codex_binary(Some(&self.home_dir)).is_some(),
            );
            self.push_sources_state();
        }
    }

    fn sync_folders(&mut self) {
        self.query_slot.set_hidden_folders(self.folders.hidden());
        self.query_slot.set_listed_folders(self.folders.listed());
        if let Some(ingest) = &self.ingest {
            ingest.set_folders(self.folders.scan_folders());
        }
        self.restart_watch();
        self.last_live_snapshot = None;
        self.refresh(false);
    }

    fn restart_watch(&mut self) {
        if let Some(mut watch) = self.watch.take() {
            watch.stop();
        }
        let Some(ingest) = self.ingest.clone() else {
            return;
        };
        let watched = crate::source::folders::watch_paths(&self.folders.read());
        self.watch = Some(spawn_watch_thread(watched, move |changed| {
            ingest.changed(changed);
        }));
    }

    fn set_folder_on(&mut self, folder: &Path, on: bool) {
        let _ = self
            .settings
            .update(|settings| settings.set_off(folder, !on));
        self.folders
            .set_off(self.settings.settings().off_folders.clone());
        self.sync_folders();
        if on && self.folders.read().iter().any(|read| read == folder) {
            self.rescan(folder.to_path_buf());
        }
    }

    fn check_folders(&mut self) {
        let gone_before = self.folders.gone_paths();
        let returned = self.folders.check();
        if gone_before == self.folders.gone_paths() {
            return;
        }
        self.sync_folders();
        for folder in returned {
            if self.folders.read().contains(&folder) {
                self.rescan(folder);
            }
        }
    }

    fn drop_emptied_folders(&mut self, snapshot: &crate::query::SourcesSnapshot) {
        let emptied =
            crate::query::SourcesSnapshot::emptied_folders(&self.folders.listed(), snapshot);
        if emptied.is_empty() {
            return;
        }
        for folder in &emptied {
            let _ = self
                .settings
                .update(|settings| settings.forget_folder(folder));
            self.folders.remove(folder);
        }
        self.sync_folders();
    }

    fn add_folder(&mut self) {
        let Some(dashboard) = &self.dashboard else {
            return;
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Add folder")
            .set_parent(dashboard.window());
        if self.home_dir.is_dir() {
            dialog = dialog.set_directory(&self.home_dir);
        }
        let Some(path) = dialog.pick_folder() else {
            return;
        };
        if let Some(listed) = self.folders.find(&path) {
            self.sources_state.selected = Some(listed.path.clone());
            self.push_sources_state();
            return;
        }
        let Some(agent) = FolderAgent::of_folder(&path) else {
            let alert = rfd::MessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title("Add folder")
                .set_description(NO_AGENT_DATA_IN_FOLDER)
                .set_buttons(rfd::MessageButtons::Ok)
                .set_parent(dashboard.window());
            let _ = alert.show();
            return;
        };
        let _ = self.settings.update(|settings| {
            if !settings.added_folders.contains(&path) {
                settings.added_folders.push(path.clone());
            }
        });
        self.folders.add(DataFolder {
            agent,
            path: path.clone(),
            origin: FolderOrigin::Added,
            protected_place: false,
        });
        self.sources_state.selected = Some(path.clone());
        self.sync_folders();
        if self.folders.read().contains(&path) {
            self.rescan(path);
        }
    }

    fn rescanned(&mut self, folder: &Path) {
        if self.sources_state.reading.remove(folder) {
            self.push_sources_state();
        }
    }

    fn delete_history(&mut self, cut: HistoryCut) {
        let Some(ingest) = &self.ingest else {
            return;
        };
        if !self.sources_state.history_delete.is_deleting() {
            self.sources_state.history_delete = HistoryDeleteState::Deleting;
            ingest.delete_history(cut);
            self.push_sources_state();
        }
    }

    fn index_recovered(&mut self, bad_path: PathBuf) {
        self.sources_state.index_status = IndexStatus::Corrupt(bad_path);
        self.push_sources_state();
        self.query_slot.reopen_index();
        self.last_live_snapshot = None;
        self.refresh(false);
    }

    fn history_deleted(&mut self) {
        if self.sources_state.history_delete.is_deleting() {
            self.sources_state.history_delete = HistoryDeleteState::Idle;
            self.push_sources_state();
        }
        self.last_live_snapshot = None;
        self.refresh(false);
    }

    fn set_read_protected(&mut self, on: bool) {
        let _ = self
            .settings
            .update(|settings| settings.read_protected_folders = on);
        self.protected.set_allowed(on);
        let blocked_before = self.folders.read();
        self.folders.set_read_protected(on);
        if blocked_before != self.folders.read() {
            self.sync_folders();
            for folder in self.folders.read() {
                if !blocked_before.contains(&folder) {
                    self.rescan(folder);
                }
            }
        }
        self.sources_state.read_protected = on;
        if on {
            self.sources_state.protected_denied = false;
            if let Some(ingest) = &self.ingest {
                ingest.resolve_protected();
            }
        }
        self.push_sources_state();
    }

    fn protected_denied(&mut self) {
        let _ = self
            .settings
            .update(|settings| settings.read_protected_folders = false);
        self.protected.set_allowed(false);
        self.folders.set_read_protected(false);
        self.sync_folders();
        self.sources_state.read_protected = false;
        self.sources_state.protected_denied = true;
        self.push_sources_state();
        self.refresh(false);
    }

    fn hides(&self) -> bool {
        self.settings.settings().hide
    }

    fn toggle_hide(&mut self) {
        let hide = !self.hides();
        let _ = self.settings.update(|settings| settings.hide = hide);
        self.query_slot.set_hide(hide);
        self.last_live_snapshot = None;
        if let Some(dashboard) = &mut self.dashboard {
            dashboard.set_hide(hide);
        }
        self.refresh(false);
    }

    fn remember_window_size(&mut self) {
        if let Some(dashboard) = &self.dashboard {
            let size = dashboard.size();
            let _ = self
                .settings
                .update(|settings| settings.window = Some(size));
        }
    }

    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        self.codex_refresh.kill();
        self.remember_window_size();
        self.query_slot.stop();
        event_loop.exit();
    }

    fn init_tray(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.tray.is_some() {
            return Ok(());
        }

        let open_item = MenuItem::new("Open dashboard", true, None);
        self.open_dashboard_id = Some(open_item.id().clone());

        let quit_item = MenuItem::new("Quit", true, None);
        self.quit_id = Some(quit_item.id().clone());

        let menu = Menu::new();
        menu.append(&open_item)?;
        menu.append(&quit_item)?;

        let tooltip = if self.newer_index_version {
            NEWER_INDEX_MESSAGE
        } else {
            "Lumeter"
        };
        let tray = TrayIconBuilder::new()
            .with_icon_templated(tray_icon())
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip(tooltip)
            .with_title(&self.initial_title)
            .build()?;

        self.tray = Some(tray);
        self.tray_title.clone_from(&self.initial_title);
        Ok(())
    }

    fn open_or_focus_dashboard(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(dashboard) = &self.dashboard {
            dashboard.focus();
        } else if let Ok(dashboard) = DashboardWindow::new(
            event_loop,
            self.proxy.clone(),
            DashboardSetup {
                filter_state: self.filter_state.clone(),
                hide: self.hides(),
                saved_size: self.settings.settings().window,
                sources_state: self.sources_state.clone(),
                newer_index_version: self.newer_index_version,
                home_dir: Some(self.home_dir.clone()),
            },
        ) {
            self.dashboard = Some(dashboard);
            self.show_scan_progress();
            self.refresh_page(false);
        }
    }

    fn open_popover(&mut self, event_loop: &ActiveEventLoop, rect: tray_icon::Rect) {
        if let Ok(mut popover) = PopoverWindow::new(event_loop, self.proxy.clone(), rect) {
            if let Some(snapshot) = &self.last_live_snapshot {
                popover.update_live(snapshot.clone());
            }
            self.popover = Some(popover);
            if self.last_live_snapshot.is_none() {
                self.request(QueryRequest::Live {
                    claude_dirs: self.folders.read(),
                    filter: Filter::default(),
                });
            } else if self
                .dashboard
                .as_ref()
                .is_none_or(DashboardWindow::shows_live)
            {
                self.refresh(true);
            }
        }
    }

    fn live_is_fresh(&self) -> bool {
        self.last_live_query.elapsed() < LIVE_THROTTLE
    }

    fn request(&mut self, request: QueryRequest) {
        if self.newer_index_version {
            return;
        }
        if matches!(request, QueryRequest::Live { .. }) {
            self.last_live_query = Instant::now();
        }
        self.query_slot.request(request);
    }

    fn refresh_page(&mut self, throttle_live: bool) {
        if self.newer_index_version {
            return;
        }
        let Some(dashboard) = &self.dashboard else {
            return;
        };
        if throttle_live && dashboard.shows_live() && self.live_is_fresh() {
            return;
        }
        let request = dashboard.page_request(&self.folders.read());
        self.request(request);
    }

    fn refresh_detail(&mut self) {
        if self.newer_index_version {
            return;
        }
        let Some(dashboard) = &self.dashboard else {
            return;
        };
        match dashboard.detail_request(&self.folders.read()) {
            Some(request) => self.query_slot.request(request),
            None => self.query_slot.clear_detail(),
        }
    }

    fn show_scan_progress(&mut self) {
        let fraction = self.scan.and_then(|scan| {
            #[allow(clippy::cast_precision_loss)]
            let fraction = scan.done as f32 / scan.total as f32;
            (scan.total > 0 && scan.started.elapsed() >= SCAN_LINE_AFTER).then_some(fraction)
        });
        if let Some(dashboard) = &mut self.dashboard {
            dashboard.set_scan_progress(fraction);
        }
    }

    fn refresh_today(&mut self) {
        if self.newer_index_version {
            return;
        }
        self.last_live_query = Instant::now();
        self.query_slot.request_side(QueryRequest::Live {
            claude_dirs: self.folders.read(),
            filter: Filter::default(),
        });
    }

    fn refresh(&mut self, throttle_live: bool) {
        if self.newer_index_version {
            return;
        }
        if let Some(dashboard) = &self.dashboard {
            let shows_live = dashboard.shows_live();
            if throttle_live && shows_live && self.live_is_fresh() {
                return;
            }
            self.refresh_page(false);
            self.refresh_detail();
            if !shows_live && (!throttle_live || !self.live_is_fresh()) {
                self.refresh_today();
            }
        } else if self.popover.is_some() {
            if !(throttle_live && self.live_is_fresh()) {
                self.request(QueryRequest::Live {
                    claude_dirs: self.folders.read(),
                    filter: Filter::default(),
                });
            }
        } else {
            self.query_slot.request(QueryRequest::TodayCost);
        }
    }

    fn export(&mut self, kind: ExportKind) {
        let Some(dashboard) = &self.dashboard else {
            return;
        };
        let extension = kind.extension();
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export")
            .set_file_name(kind.file_name(&chrono::Local::now()))
            .add_filter(extension.to_uppercase(), &[extension])
            .set_parent(dashboard.window());
        if let Some(dir) = &self.export_dir {
            dialog = dialog.set_directory(dir);
        }
        let Some(path) = dialog.save_file() else {
            return;
        };
        self.export_dir = path.parent().map(Path::to_path_buf);
        self.query_slot
            .request(QueryRequest::Export(ExportRequest { kind, path }));
    }

    fn report_export(&self, outcome: &ExportOutcome) {
        let Some(error) = &outcome.error else {
            return;
        };
        let file = outcome
            .path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let mut alert = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Error)
            .set_title("Export failed")
            .set_description(format!("Lumeter couldn't save {file}.\n\n{error}"))
            .set_buttons(rfd::MessageButtons::Ok);
        if let Some(dashboard) = &self.dashboard {
            alert = alert.set_parent(dashboard.window());
        }
        let _ = alert.show();
    }

    fn show_tray_cost(&mut self, cost: &str) {
        if self.tray_title == cost {
            return;
        }
        if let Some(tray) = &mut self.tray {
            tray.set_title(Some(cost));
            cost.clone_into(&mut self.tray_title);
        }
    }

    fn on_response(&mut self, response: QueryResponse) {
        if response
            .is_hidden()
            .is_some_and(|hidden| hidden != self.hides())
        {
            return;
        }
        match response {
            QueryResponse::Tray(snapshot) => self.show_tray_cost(&snapshot.formatted_cost),
            QueryResponse::Live(live) => {
                self.show_tray_cost(&live.all.formatted_today_cost);
                if let Some(popover) = &mut self.popover {
                    popover.update_live(live.all.clone());
                }
                if let Some(dashboard) = &mut self.dashboard {
                    dashboard.update_live(&live);
                }
                self.last_live_snapshot = Some(live.all);
            }
            QueryResponse::History(history) => {
                if let Some(dashboard) = &mut self.dashboard {
                    dashboard.update_history(history);
                }
            }
            QueryResponse::Heavy(heavy) => {
                if let Some(dashboard) = &mut self.dashboard {
                    dashboard.update_heavy(heavy);
                }
            }
            QueryResponse::Detail(detail) => {
                if let Some(dashboard) = &mut self.dashboard {
                    dashboard.update_detail(detail);
                }
            }
            QueryResponse::Sources(sources) => {
                self.drop_emptied_folders(&sources);
                if let Some(dashboard) = &mut self.dashboard {
                    dashboard.update_sources(sources);
                }
            }
            QueryResponse::Exported(outcome) => self.report_export(&outcome),
        }
    }

    fn close_popover(&mut self) {
        objc2::rc::autoreleasepool(|_| {
            self.popover = None;
        });
        self.last_closed_popover = Instant::now();
    }

    fn close_dashboard(&mut self) {
        self.remember_window_size();
        if let Some(dashboard) = &self.dashboard {
            self.filter_state = dashboard.filter_state();
        }
        objc2::rc::autoreleasepool(|_| {
            self.dashboard = None;
        });
    }
}

impl ApplicationHandler<AppEvent> for TrayApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.tray.is_none() {
            let _ = self.init_tray();
        }
        if self.open_dashboard {
            self.open_dashboard = false;
            self.open_or_focus_dashboard(event_loop);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if let Some(dashboard) = &mut self.dashboard
            && dashboard.window_id() == window_id
        {
            let close_requested = dashboard.on_window_event(&event);
            if close_requested {
                self.close_dashboard();
            }
        }
        if let Some(popover) = &mut self.popover
            && popover.window_id() == window_id
        {
            match popover.on_window_event(&event) {
                PopoverEvent::Close => {
                    self.close_popover();
                }
                PopoverEvent::OpenDashboard => {
                    self.close_popover();
                    self.open_or_focus_dashboard(event_loop);
                }
                PopoverEvent::None => {}
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: AppEvent) {
        match event {
            AppEvent::Response(response) => self.on_response(*response),
            AppEvent::RefreshPage => self.refresh_page(false),
            AppEvent::RefreshDetail => self.refresh_detail(),
            AppEvent::ToggleHide => self.toggle_hide(),
            AppEvent::Export(kind) => self.export(kind),
            AppEvent::Rescan(folder) => self.rescan(folder),
            AppEvent::Rescanned(folder) => self.rescanned(&folder),
            AppEvent::DeleteHistory(cut) => self.delete_history(cut),
            AppEvent::HistoryDeleted => self.history_deleted(),
            AppEvent::RefreshCodexQuota(folder) => self.refresh_codex_quota(folder),
            AppEvent::CodexQuotaRefreshDone => self.codex_quota_refresh_done(),
            AppEvent::SetFolderOn(folder, on) => self.set_folder_on(&folder, on),
            AppEvent::AddFolder => self.add_folder(),
            AppEvent::SetReadProtected(on) => self.set_read_protected(on),
            AppEvent::SetStartAtLogin(on) => self.set_start_at_login(on),
            AppEvent::PlanOtel(folder) => self.plan_otel(folder),
            AppEvent::ConfirmOtel(folder) => self.confirm_otel(folder),
            AppEvent::CloseOtelDialog => self.close_otel_dialog(),
            AppEvent::TurnOffOtel(folder) => self.turn_off_otel(&folder),
            AppEvent::ProtectedDenied => self.protected_denied(),
            AppEvent::AccessKit(event) => {
                if let Some(dashboard) = &mut self.dashboard
                    && dashboard.window_id() == event.window_id
                {
                    dashboard.on_accesskit_event(&event);
                }
                if let Some(popover) = &mut self.popover
                    && popover.window_id() == event.window_id
                {
                    popover.on_accesskit_event(&event);
                }
            }
            AppEvent::IndexChanged => self.refresh(true),
            AppEvent::IndexRecovered(bad_path) => self.index_recovered(bad_path),
            AppEvent::QuotaChanged => self.refresh(false),
            AppEvent::Scan(scan) => {
                self.scan = scan;
                self.show_scan_progress();
            }
            AppEvent::OneMinuteTick => {
                if self.newer_index_version {
                    return;
                }
                self.check_folders();
                self.check_crash();
                self.check_managed_otel();
                let next_refresh = if self.sources_state.codex_refresh.is_refreshing() {
                    self.sources_state.codex_refresh.clone()
                } else {
                    CodexRefreshState::from_available(
                        find_codex_binary(Some(&self.home_dir)).is_some(),
                    )
                };
                if self.sources_state.codex_refresh != next_refresh {
                    self.sources_state.codex_refresh = next_refresh;
                    self.push_sources_state();
                }
                if let Some(ingest) = &self.ingest {
                    ingest.check_quota();
                }
                self.refresh(false);
            }
            AppEvent::OpenDashboard => {
                self.close_popover();
                self.open_or_focus_dashboard(event_loop);
            }
            AppEvent::TrayIcon(tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                rect,
                ..
            }) => {
                if self.popover.is_some() {
                    self.close_popover();
                } else if self.last_closed_popover.elapsed() >= Duration::from_millis(250) {
                    self.open_popover(event_loop, rect);
                }
            }
            AppEvent::TrayIcon(_) => {}
            AppEvent::Menu(event) => {
                if let Some(open_id) = &self.open_dashboard_id
                    && event.id == *open_id
                {
                    self.open_or_focus_dashboard(event_loop);
                }
                if let Some(quit_id) = &self.quit_id
                    && event.id == *quit_id
                {
                    self.quit(event_loop);
                }
            }
            AppEvent::Quit => self.quit(event_loop),
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(open_id) = &self.open_dashboard_id
                && event.id == *open_id
            {
                self.open_or_focus_dashboard(event_loop);
            }
            if let Some(quit_id) = &self.quit_id
                && event.id == *quit_id
            {
                self.quit(event_loop);
            }
        }

        while let Ok(event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            if let tray_icon::TrayIconEvent::Click {
                button: tray_icon::MouseButton::Left,
                button_state: tray_icon::MouseButtonState::Up,
                rect,
                ..
            } = event
            {
                if self.popover.is_some() {
                    self.close_popover();
                } else if self.last_closed_popover.elapsed() >= Duration::from_millis(250) {
                    self.open_popover(event_loop, rect);
                }
            }
        }
    }
}

pub struct LaunchSetup {
    pub db_path: PathBuf,
    pub folders: FolderSet,
    pub initial_title: String,
    pub open_dashboard: bool,
    pub settings: SettingsFile,
    pub home_dir: PathBuf,
    pub app_dir: PathBuf,
    pub otel_paths: OtelSetupPaths,
    pub login: Option<LoginEntry>,
    pub instance: Instance,
    pub index_status: IndexStatus,
}

struct Workers {
    _query: Option<thread::JoinHandle<()>>,
    ingest: Option<crate::ingest::IngestHandle>,
    ingest_sender: Option<IngestSender>,
}

fn start_workers(
    db_path: PathBuf,
    folders: &FolderSet,
    settings: &SettingsFile,
    home_dir: &Path,
    protected: &Arc<ProtectedAccess>,
    query_slot: &Arc<QuerySlot>,
    proxy: &EventLoopProxy<AppEvent>,
) -> Result<Workers, Box<dyn std::error::Error>> {
    drop(Index::open_fast(&db_path)?);
    let query_proxy = proxy.clone();
    let query_handle = spawn_query_thread(db_path.clone(), query_slot.clone(), move |response| {
        let _ = query_proxy.send_event(AppEvent::Response(Box::new(response)));
    });

    let ingest_proxy = proxy.clone();
    let scan_exe = std::env::current_exe().unwrap_or_default();
    let ingest_handle = spawn_ingest(
        IngestSetup {
            db_path,
            folders: folders.scan_folders(),
            settings_path: Some(settings.path().to_path_buf()),
            scan_exe,
            protected: protected.clone(),
            home_dir: Some(home_dir.to_path_buf()),
        },
        move |event| {
            let _ = ingest_proxy.send_event(match event {
                IngestEvent::IndexChanged => AppEvent::IndexChanged,
                IngestEvent::IndexRecovered(bad_path) => AppEvent::IndexRecovered(bad_path),
                IngestEvent::QuotaChanged => AppEvent::QuotaChanged,
                IngestEvent::Scan(scan) => AppEvent::Scan(scan),
                IngestEvent::Rescanned(folder) => AppEvent::Rescanned(folder),
                IngestEvent::HistoryDeleted => AppEvent::HistoryDeleted,
                IngestEvent::ProtectedDenied => AppEvent::ProtectedDenied,
            });
        },
    );
    let ingest_sender = ingest_handle.sender();
    Ok(Workers {
        _query: Some(query_handle),
        ingest: Some(ingest_handle),
        ingest_sender: Some(ingest_sender),
    })
}

fn spawn_minute_tick(proxy: EventLoopProxy<AppEvent>) {
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(60));
            if proxy.send_event(AppEvent::OneMinuteTick).is_err() {
                break;
            }
        }
    });
}

pub fn run_tray_app(launch: LaunchSetup) -> Result<(), Box<dyn std::error::Error>> {
    let LaunchSetup {
        db_path,
        folders,
        initial_title,
        open_dashboard,
        settings,
        home_dir,
        app_dir,
        otel_paths,
        login,
        instance,
        index_status,
    } = launch;
    let newer_index_version = matches!(index_status, IndexStatus::NewerVersion);
    let mut builder = EventLoop::<AppEvent>::with_user_event();

    builder.with_activation_policy(ActivationPolicy::Accessory);

    let event_loop = builder.build()?;
    let query_slot = Arc::new(QuerySlot::new());
    query_slot.set_hidden_folders(folders.hidden());
    query_slot.set_listed_folders(folders.listed());
    query_slot.set_home_dir(Some(home_dir.clone()));

    let proxy = event_loop.create_proxy();
    let show_proxy = proxy.clone();
    instance.serve(move |message| {
        let _ = show_proxy.send_event(match message {
            Message::Show => AppEvent::OpenDashboard,
            Message::Quit => AppEvent::Quit,
        });
    })?;
    let protected = Arc::new(ProtectedAccess::new(
        settings.settings().read_protected_folders,
    ));

    let mut workers = if newer_index_version {
        Workers {
            _query: None,
            ingest: None,
            ingest_sender: None,
        }
    } else {
        start_workers(
            db_path,
            &folders,
            &settings,
            &home_dir,
            &protected,
            &query_slot,
            &proxy,
        )?
    };

    spawn_minute_tick(proxy.clone());

    let mut app = TrayApp::new(
        query_slot.clone(),
        proxy.clone(),
        TraySetup {
            folders,
            initial_title,
            open_dashboard,
            settings,
            home_dir,
            protected,
            ingest: workers.ingest_sender.take(),
            login,
            app_dir,
            otel_paths,
            index_status,
        },
    );
    app.init_tray()?;
    if !newer_index_version {
        app.restart_watch();
    }

    let tray_proxy = proxy.clone();
    tray_icon::TrayIconEvent::set_event_handler(Some(move |event| {
        let _ = tray_proxy.send_event(AppEvent::TrayIcon(event));
    }));

    let menu_proxy = proxy;
    MenuEvent::set_event_handler(Some(move |event| {
        let _ = menu_proxy.send_event(AppEvent::Menu(event));
    }));

    if !newer_index_version {
        query_slot.request(QueryRequest::TodayCost);
    }

    event_loop.run_app(&mut app)?;

    if let Some(mut watch) = app.watch.take() {
        watch.stop();
    }
    if let Some(ingest) = workers.ingest.as_mut() {
        ingest.stop();
    }
    query_slot.stop();
    Ok(())
}

const TRAY_ICON_SIZE: u32 = 44;
const TRAY_ICON_ALPHA: &[u8] = include_bytes!("../../assets/icons/tray-44.alpha");
const _: () = assert!(TRAY_ICON_ALPHA.len() == (TRAY_ICON_SIZE * TRAY_ICON_SIZE) as usize);

fn tray_icon_rgba() -> Vec<u8> {
    let mut rgba = Vec::with_capacity((TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize);
    for &alpha in TRAY_ICON_ALPHA {
        rgba.extend_from_slice(&[0, 0, 0, alpha]);
    }
    rgba
}

fn tray_icon() -> Icon {
    Icon::from_rgba(tray_icon_rgba(), TRAY_ICON_SIZE, TRAY_ICON_SIZE)
        .expect("embedded tray icon is valid")
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn embedded_tray_icon_builds() {
        assert!(Icon::from_rgba(tray_icon_rgba(), TRAY_ICON_SIZE, TRAY_ICON_SIZE).is_ok());
    }
}
