use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::window::{Theme, Window, WindowAttributes, WindowId};

use crate::query::{
    DetailQuery, DetailResponse, DetailSnapshot, DetailTarget, ExportKind, Filter, HeavyQuery,
    HeavySnapshot, HeavySort, HeavyTab, HistoryMeasure, HistorySnapshot, LiveResponse,
    LiveSnapshot, PeriodSelection, PromptSearch, QueryRequest, SourcesSnapshot,
};
use crate::settings::WindowSize;
use crate::ui::export::{ExportChoice, export_menu};
use crate::ui::sources::{
    DeleteHistoryDialog, OtelDialog, OtelDialogChoice, SourcesAction, SourcesState, SourcesView,
    delete_history_dialog, otel_dialog, sources_page,
};
use crate::ui::tray::AppEvent;
use crate::ui::{drawer, filter, heavy, history, live, theme};

const HEAVY_PAGE_SIZE: usize = 50;
const DEFAULT_SIZE: WindowSize = WindowSize {
    width: 1040.0,
    height: 680.0,
};
const MIN_SIZE: WindowSize = WindowSize {
    width: 960.0,
    height: 560.0,
};
const MIN_PAGE_WIDTH: f32 = 220.0;

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    let mut fut = std::pin::pin!(fut);
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    loop {
        match fut.as_mut().poll(&mut cx) {
            std::task::Poll::Ready(val) => return val,
            std::task::Poll::Pending => std::thread::yield_now(),
        }
    }
}

struct PendingExport {
    kind: ExportKind,
    menu_frame_presented: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FilterState {
    pub filter: Filter,
    pub search: String,
}

#[allow(clippy::struct_excessive_bools)]
pub struct DashboardWindow {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
    egui_ctx: egui::Context,
    egui_winit_state: egui_winit::State,
    proxy: EventLoopProxy<AppEvent>,
    hide: bool,
    scan_progress: Option<f32>,
    active_page: String,
    live_all: Option<LiveSnapshot>,
    live_page: Option<LiveSnapshot>,
    history_snapshot: Option<HistorySnapshot>,
    heavy_snapshot: Option<HeavySnapshot>,
    selected_period: PeriodSelection,
    selected_measure: HistoryMeasure,
    heavy_tab: HeavyTab,
    heavy_sort: HeavySort,
    heavy_limit: usize,
    filter_state: FilterState,
    project_query: String,
    custom_start: String,
    custom_end: String,
    custom_popover_open: bool,
    delete_history_dialog: Option<DeleteHistoryDialog>,
    otel_dialog_drawn: Option<OtelDialog>,
    focus_at_frame_end: Option<egui::Id>,
    detail_target: Option<DetailTarget>,
    detail_period: Option<PeriodSelection>,
    detail_back_session_id: Option<String>,
    detail_snapshot: Option<DetailSnapshot>,
    pending_export: Option<PendingExport>,
    sources_snapshot: Option<SourcesSnapshot>,
    sources_state: SourcesState,
    newer_index_version: bool,
    expanded_read_errors: HashSet<PathBuf>,
    home_dir: Option<PathBuf>,
    is_occluded: bool,
    cursor_left: bool,
    last_cursor_move: Instant,
}

pub struct DashboardSetup {
    pub filter_state: FilterState,
    pub hide: bool,
    pub saved_size: Option<WindowSize>,
    pub sources_state: SourcesState,
    pub newer_index_version: bool,
    pub home_dir: Option<PathBuf>,
}

pub(crate) struct GraphicsContext {
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) surface_format: wgpu::TextureFormat,
    pub(crate) surface_config: wgpu::SurfaceConfiguration,
}

pub(crate) fn create_graphics(
    window: &Arc<Window>,
) -> Result<GraphicsContext, Box<dyn std::error::Error>> {
    let instance = wgpu::Instance::default();
    let surface = instance.create_surface(window.clone())?;
    let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))?;

    let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("lumeter_wgpu_device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))?;

    let size = window.inner_size();
    let width = size.width.max(1);
    let height = size.height.max(1);
    let capabilities = surface.get_capabilities(&adapter);
    let surface_format = egui_wgpu::preferred_framebuffer_format(&capabilities.formats)?;

    let surface_config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: surface_format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width,
        height,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: capabilities.alpha_modes[0],
        view_formats: vec![],
    };
    surface.configure(&device, &surface_config);

    Ok(GraphicsContext {
        surface,
        device,
        queue,
        surface_format,
        surface_config,
    })
}

pub(crate) fn create_egui_context(theme: Option<Theme>) -> egui::Context {
    let egui_ctx = egui::Context::default();
    egui_ctx.enable_accesskit();
    let dark = theme != Some(Theme::Light);
    theme::install_fonts(&egui_ctx);
    theme::apply_style(&egui_ctx, dark);
    egui_ctx
}

pub(crate) fn sync_window_theme(window: &Window, egui_ctx: &egui::Context) {
    if let Some(theme) = window.theme() {
        let is_dark = theme != Theme::Light;
        let egui_dark = egui_ctx.theme() == egui::Theme::Dark;
        if is_dark != egui_dark {
            theme::apply_style(egui_ctx, is_dark);
        }
    }
}

impl DashboardWindow {
    pub fn new(
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<AppEvent>,
        setup: DashboardSetup,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let DashboardSetup {
            filter_state,
            hide,
            saved_size,
            sources_state,
            newer_index_version,
            home_dir,
        } = setup;
        let initial_size = restored_size(saved_size);

        let attributes = WindowAttributes::default()
            .with_title("Lumeter")
            .with_inner_size(LogicalSize::new(initial_size.width, initial_size.height))
            .with_min_inner_size(LogicalSize::new(MIN_SIZE.width, MIN_SIZE.height))
            .with_visible(false);

        let window = Arc::new(event_loop.create_window(attributes)?);
        set_activation_policy_regular();

        let graphics = create_graphics(&window)?;
        let egui_ctx = create_egui_context(window.theme());

        #[allow(clippy::cast_possible_truncation)]
        let scale_factor = window.scale_factor() as f32;

        let mut egui_winit_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(scale_factor),
            window.theme(),
            Some(2048),
        );
        let proxy_clone = proxy.clone();
        egui_winit_state.init_accesskit(event_loop, &window, proxy);
        window.set_visible(true);

        let renderer = egui_wgpu::Renderer::new(
            &graphics.device,
            graphics.surface_format,
            egui_wgpu::RendererOptions::default(),
        );

        Ok(Self {
            window,
            surface: graphics.surface,
            device: graphics.device,
            queue: graphics.queue,
            surface_config: graphics.surface_config,
            renderer,
            egui_ctx,
            egui_winit_state,
            proxy: proxy_clone,
            hide,
            scan_progress: None,
            active_page: "live".to_string(),
            live_all: None,
            live_page: None,
            history_snapshot: None,
            heavy_snapshot: None,
            selected_period: PeriodSelection::Last7Days,
            selected_measure: HistoryMeasure::Cost,
            heavy_tab: HeavyTab::Sessions,
            heavy_sort: HeavySort::Cost,
            heavy_limit: HEAVY_PAGE_SIZE,
            filter_state,
            project_query: String::new(),
            custom_start: String::new(),
            custom_end: String::new(),
            custom_popover_open: false,
            delete_history_dialog: None,
            otel_dialog_drawn: None,
            focus_at_frame_end: None,
            detail_target: None,
            detail_period: None,
            detail_back_session_id: None,
            detail_snapshot: None,
            pending_export: None,
            sources_snapshot: None,
            sources_state,
            newer_index_version,
            expanded_read_errors: HashSet::new(),
            home_dir,
            is_occluded: false,
            cursor_left: false,
            last_cursor_move: Instant::now(),
        })
    }

    #[must_use]
    pub fn window(&self) -> &Window {
        &self.window
    }

    #[must_use]
    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn focus(&self) {
        self.window.focus_window();
    }

    #[must_use]
    pub fn filter_state(&self) -> FilterState {
        self.filter_state.clone()
    }

    #[must_use]
    pub fn size(&self) -> WindowSize {
        let size = self
            .window
            .inner_size()
            .to_logical::<f64>(self.window.scale_factor());
        WindowSize {
            width: size.width,
            height: size.height,
        }
    }

    pub fn set_scan_progress(&mut self, scan_progress: Option<f32>) {
        if self.scan_progress != scan_progress {
            self.scan_progress = scan_progress;
            self.request_redraw();
        }
    }

    pub fn set_hide(&mut self, hide: bool) {
        self.hide = hide;
        self.request_redraw();
    }

    fn toggle_hide(&self) {
        let _ = self.proxy.send_event(AppEvent::ToggleHide);
    }

    pub fn update_live(&mut self, response: &LiveResponse) {
        self.live_all = Some(response.all.clone());
        if let Some(snapshot) = response.for_filter(&self.filter_state.filter) {
            self.live_page = Some(snapshot.clone());
        }
        self.request_redraw();
    }

    pub fn update_history(&mut self, snapshot: HistorySnapshot) {
        self.history_snapshot = Some(snapshot);
        self.request_redraw();
    }

    pub fn update_heavy(&mut self, snapshot: HeavySnapshot) {
        self.heavy_snapshot = Some(snapshot);
        self.request_redraw();
    }

    pub fn update_detail(&mut self, response: Box<DetailResponse>) {
        if self.detail_query().as_ref() != Some(&response.query) {
            return;
        }
        let closes_when_empty =
            response.query.period.is_some() || !response.query.filter.is_empty();
        match response.snapshot {
            Some(snap) => self.detail_snapshot = Some(snap),
            None if closes_when_empty => self.close_detail(),
            None => return,
        }
        self.request_redraw();
    }

    pub fn update_sources(&mut self, snapshot: SourcesSnapshot) {
        self.sources_snapshot = Some(snapshot);
        self.request_redraw();
    }

    pub fn set_sources_state(&mut self, state: SourcesState) {
        if self.sources_state != state {
            self.sources_state = state;
            self.request_redraw();
        }
    }

    #[must_use]
    pub fn shows_live(&self) -> bool {
        !matches!(self.active_page.as_str(), "history" | "heavy" | "sources")
    }

    #[must_use]
    pub fn page_request(&self, claude_dirs: &[PathBuf]) -> QueryRequest {
        let filter = self.filter_state.filter.clone();
        match self.active_page.as_str() {
            "history" => QueryRequest::History {
                period: self.selected_period.clone(),
                filter,
            },
            "heavy" => QueryRequest::Heavy(self.heavy_query()),
            "sources" => QueryRequest::Sources,
            _ => QueryRequest::Live {
                claude_dirs: claude_dirs.to_vec(),
                filter,
            },
        }
    }

    fn heavy_query(&self) -> HeavyQuery {
        HeavyQuery {
            tab: self.heavy_tab,
            period: self.selected_period.clone(),
            sort: self.heavy_sort,
            limit: self.heavy_limit,
            filter: self.filter_state.filter.clone(),
            search: PromptSearch::new(&self.filter_state.search),
        }
    }

    fn show_export_menu(&mut self, button: &egui::Response, palette: &theme::Palette) {
        let Some(choice) = export_menu(button, palette) else {
            return;
        };
        let period = self.selected_period.clone();
        let filter = self.filter_state.filter.clone();
        let kind = match choice {
            ExportChoice::PeriodJson => ExportKind::PeriodJson { period, filter },
            ExportChoice::TableCsv if self.active_page == "heavy" => {
                ExportKind::HeavyCsv(self.heavy_query())
            }
            ExportChoice::TableCsv => ExportKind::HistoryCsv { period, filter },
        };
        self.pending_export = Some(PendingExport {
            kind,
            menu_frame_presented: false,
        });
    }

    fn release_pending_export(&mut self) {
        match self.pending_export.take() {
            Some(pending) if pending.menu_frame_presented => {
                let _ = self.proxy.send_event(AppEvent::Export(pending.kind));
            }
            Some(pending) => {
                self.pending_export = Some(PendingExport {
                    menu_frame_presented: true,
                    ..pending
                });
                self.window.request_redraw();
            }
            None => {}
        }
    }

    #[must_use]
    pub fn detail_request(&self, claude_dirs: &[PathBuf]) -> Option<QueryRequest> {
        self.detail_query().map(|query| QueryRequest::Detail {
            query,
            claude_dirs: claude_dirs.to_vec(),
        })
    }

    fn detail_query(&self) -> Option<DetailQuery> {
        self.detail_target.as_ref().map(|target| DetailQuery {
            target: target.clone(),
            period: self.detail_period.clone(),
            filter: self.filter_state.filter.clone(),
        })
    }

    fn request_redraw(&self) {
        if !self.is_occluded {
            self.window.request_redraw();
        }
    }

    fn refresh_page(&self) {
        let _ = self.proxy.send_event(AppEvent::RefreshPage);
    }

    fn refresh_detail(&self) {
        let _ = self.proxy.send_event(AppEvent::RefreshDetail);
    }

    fn open_detail(
        &mut self,
        target: DetailTarget,
        period: Option<PeriodSelection>,
        back_session_id: Option<String>,
    ) {
        self.detail_target = Some(target);
        self.detail_period = period;
        self.detail_back_session_id = back_session_id;
        self.detail_snapshot = None;
        self.refresh_detail();
    }

    fn close_detail(&mut self) {
        if self.detail_target.is_some() || self.detail_snapshot.is_some() {
            self.detail_target = None;
            self.detail_period = None;
            self.detail_back_session_id = None;
            self.detail_snapshot = None;
            self.refresh_detail();
        }
    }

    fn change_page(&mut self, page: &str) {
        if self.active_page != page {
            self.active_page = page.to_string();
            self.custom_popover_open = false;
            self.delete_history_dialog = None;
            self.close_detail();
            self.refresh_page();
        }
    }

    fn change_period(&mut self, period: PeriodSelection) {
        self.selected_period = period;
        self.heavy_limit = HEAVY_PAGE_SIZE;
        self.refresh_page();
        if self.active_page == "heavy" && self.detail_target.is_some() {
            self.detail_period = Some(self.selected_period.clone());
            self.refresh_detail();
        }
    }

    fn change_filter(&mut self) {
        self.heavy_limit = HEAVY_PAGE_SIZE;
        self.refresh_page();
        if self.detail_target.is_some() {
            self.detail_snapshot = None;
            self.refresh_detail();
        }
    }

    fn change_search(&mut self, was_searching: bool) {
        self.heavy_limit = HEAVY_PAGE_SIZE;
        if was_searching != PromptSearch::new(&self.filter_state.search).is_some() {
            self.close_detail();
        }
        self.refresh_page();
    }

    fn change_heavy_tab(&mut self, tab: HeavyTab) {
        self.heavy_tab = tab;
        self.filter_state.search.clear();
        self.heavy_limit = HEAVY_PAGE_SIZE;
        self.close_detail();
        self.refresh_page();
    }

    pub fn on_accesskit_event(&mut self, event: &egui_winit::accesskit_winit::Event) {
        match &event.window_event {
            egui_winit::accesskit_winit::WindowEvent::InitialTreeRequested => {
                self.egui_ctx.enable_accesskit();
                if !self.is_occluded {
                    self.window.request_redraw();
                }
            }
            egui_winit::accesskit_winit::WindowEvent::ActionRequested(action_request) => {
                self.egui_winit_state
                    .on_accesskit_action_request(action_request.clone());
                if !self.is_occluded {
                    self.window.request_redraw();
                }
            }
            egui_winit::accesskit_winit::WindowEvent::AccessibilityDeactivated => {}
        }
    }

    pub fn on_window_event(&mut self, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CloseRequested => {
                return true;
            }
            WindowEvent::Occluded(occluded) => {
                self.is_occluded = *occluded;
                if *occluded {
                    self.otel_dialog_drawn = None;
                }
                if !self.is_occluded {
                    self.window.request_redraw();
                }
                return false;
            }
            WindowEvent::CursorLeft { .. } => {
                self.cursor_left = true;
            }
            WindowEvent::CursorMoved { .. } => {
                self.cursor_left = false;
                self.last_cursor_move = Instant::now();
                let response = self.egui_winit_state.on_window_event(&self.window, event);
                if response.repaint && !self.is_occluded {
                    self.window.request_redraw();
                }
                return false;
            }
            WindowEvent::Resized(size) => {
                self.surface_config.width = size.width.max(1);
                self.surface_config.height = size.height.max(1);
                self.surface.configure(&self.device, &self.surface_config);
                self.window.request_redraw();
            }
            WindowEvent::ThemeChanged(theme) => {
                let dark = *theme != Theme::Light;
                theme::apply_style(&self.egui_ctx, dark);
                self.window.request_redraw();
            }
            WindowEvent::RedrawRequested => {
                self.render();
                return false;
            }
            _ => {}
        }

        let response = self.egui_winit_state.on_window_event(&self.window, event);
        if response.repaint && !self.is_occluded {
            self.window.request_redraw();
        }

        false
    }

    fn build_ui(&mut self) -> (egui::FullOutput, bool) {
        sync_window_theme(&self.window, &self.egui_ctx);

        let raw_input = self.egui_winit_state.take_egui_input(&self.window);
        let is_dark = self.egui_ctx.theme() == egui::Theme::Dark;
        let palette = theme::palette(is_dark);

        let active_nav = match self.active_page.as_str() {
            "history" => live::NavItem::History,
            "heavy" => live::NavItem::Heavy,
            "sources" => live::NavItem::Sources,
            _ => live::NavItem::Live,
        };

        let sidebar_model = live::SidebarModel::from_snapshot(
            self.live_all.as_ref(),
            active_nav,
            &["Claude Code".to_string()],
        )
        .with_app_notices(self.sources_state.notices());

        let egui_ctx = self.egui_ctx.clone();
        let full_output = egui_ctx.run_ui(raw_input, |ui| {
            let escape_claimed = self.custom_popover_open
                || self.delete_history_dialog.is_some()
                || self.sources_state.otel.dialog.is_some()
                || egui::Popup::is_any_open(ui.ctx())
                || self.focus_at_frame_end.is_some();
            if let Some(nav) = live::sidebar(ui, &palette, &sidebar_model) {
                self.change_page(match nav {
                    live::NavItem::Live => "live",
                    live::NavItem::History => "history",
                    live::NavItem::Heavy => "heavy",
                    live::NavItem::Sources => "sources",
                });
            }

            egui::CentralPanel::default()
                .frame(egui::Frame::new().fill(palette.bg))
                .show(ui, |ui| match self.active_page.as_str() {
                    "history" => self.history_ui(ui, &palette),
                    "heavy" => self.heavy_ui(ui, &palette, escape_claimed),
                    "sources" => self.sources_ui(ui, &palette),
                    _ => self.live_ui(ui, &palette, escape_claimed),
                });
        });
        self.focus_at_frame_end = egui_ctx.memory(egui::Memory::focused);

        (full_output, is_dark)
    }

    fn sources_ui(&mut self, ui: &mut egui::Ui, palette: &theme::Palette) {
        live::title_bar(ui, palette, live::NavItem::Sources.label());
        let now_ms = chrono::Utc::now().timestamp_millis();
        let view = SourcesView {
            snapshot: self.sources_snapshot.as_ref(),
            state: &self.sources_state,
            expanded: &self.expanded_read_errors,
            home: self.home_dir.as_deref(),
            now_ms,
        };
        match sources_page(ui, palette, &view) {
            Some(SourcesAction::ToggleReadErrors(folder)) => {
                if !self.expanded_read_errors.remove(&folder) {
                    self.expanded_read_errors.insert(folder);
                }
            }
            Some(SourcesAction::OpenFolder(folder)) => {
                crate::platform::open_in_system(folder.as_os_str());
            }
            Some(SourcesAction::Report(url)) => {
                crate::platform::open_in_system(std::ffi::OsStr::new(&url));
            }
            Some(SourcesAction::Rescan(folder)) => {
                let _ = self.proxy.send_event(AppEvent::Rescan(folder));
            }
            Some(SourcesAction::RefreshQuota(folder)) => {
                let _ = self.proxy.send_event(AppEvent::RefreshCodexQuota(folder));
            }
            Some(SourcesAction::SetReadProtected(on)) => {
                let _ = self.proxy.send_event(AppEvent::SetReadProtected(on));
            }
            Some(SourcesAction::SetStartAtLogin(on)) => {
                let _ = self.proxy.send_event(AppEvent::SetStartAtLogin(on));
            }
            Some(SourcesAction::ShowFile(file)) => {
                crate::platform::reveal_in_system(&file);
            }
            Some(SourcesAction::SetFolderOn(folder, on)) => {
                let _ = self.proxy.send_event(AppEvent::SetFolderOn(folder, on));
            }
            Some(SourcesAction::AddFolder) => {
                let _ = self.proxy.send_event(AppEvent::AddFolder);
            }
            Some(SourcesAction::OpenDeleteBeforeDate) => {
                self.delete_history_dialog = Some(DeleteHistoryDialog::BeforeDate {
                    date: String::new(),
                });
            }
            Some(SourcesAction::OpenDeleteEverything) => {
                self.delete_history_dialog = Some(DeleteHistoryDialog::Everything);
            }
            Some(SourcesAction::TurnOnOtel(folder)) => {
                let _ = self.proxy.send_event(AppEvent::PlanOtel(folder));
            }
            Some(SourcesAction::TurnOffOtel(folder)) => {
                let _ = self.proxy.send_event(AppEvent::TurnOffOtel(folder));
            }
            None => {}
        }
        let shown = self.sources_state.otel.dialog.clone();
        if let Some(dialog) = &shown {
            let armed = self.otel_dialog_drawn.as_ref() == Some(dialog);
            if let Some(choice) = otel_dialog(ui, palette, dialog, self.home_dir.as_deref(), armed)
            {
                let event = match choice {
                    OtelDialogChoice::TurnOn => AppEvent::ConfirmOtel(dialog.folder.clone()),
                    OtelDialogChoice::Close => AppEvent::CloseOtelDialog,
                };
                self.sources_state.otel.dialog = None;
                let _ = self.proxy.send_event(event);
            }
        }
        self.otel_dialog_drawn = shown;
        if let Some(cut) =
            delete_history_dialog(ui, palette, &mut self.delete_history_dialog, now_ms)
        {
            let _ = self.proxy.send_event(AppEvent::DeleteHistory(cut));
        }
    }

    fn show_filter_popup(&mut self, button: &egui::Response, palette: &theme::Palette) {
        let choices = match self.active_page.as_str() {
            "history" => self.history_snapshot.as_ref().map(|s| &s.choices),
            "heavy" => self.heavy_snapshot.as_ref().map(|s| &s.choices),
            _ => self.live_page.as_ref().map(|s| &s.choices),
        };
        if filter::filter_popup(
            button,
            palette,
            choices,
            &mut self.filter_state.filter,
            &mut self.project_query,
        ) {
            self.change_filter();
        }
    }

    fn history_ui(&mut self, ui: &mut egui::Ui, palette: &theme::Palette) {
        let top_out = history::history_top_bar(
            ui,
            palette,
            &self.selected_period,
            &self.filter_state.filter,
            self.hide,
        );
        if top_out.hide.clicked() {
            self.toggle_hide();
        }
        match top_out.action {
            Some(history::HistoryAction::PeriodChanged(p)) => self.change_period(p),
            Some(history::HistoryAction::OpenCustomPopover) => {
                self.custom_popover_open = !self.custom_popover_open;
            }
            Some(history::HistoryAction::MeasureChanged(_)) | None => {}
        }
        self.show_filter_popup(&top_out.filter, palette);
        self.show_export_menu(&top_out.export, palette);
        if self.newer_index_version {
            newer_index_banner(ui, palette);
        }

        let history_model = history::HistoryModel::from_snapshot(
            self.history_snapshot.as_ref(),
            self.selected_period.clone(),
            self.selected_measure,
        )
        .with_scan_progress(self.scan_progress);
        match history::history_page(ui, palette, &history_model) {
            Some(history::HistoryAction::MeasureChanged(m)) => self.selected_measure = m,
            Some(history::HistoryAction::PeriodChanged(p)) => self.change_period(p),
            Some(history::HistoryAction::OpenCustomPopover) | None => {}
        }

        self.show_custom_range_popover(ui, palette);
    }

    fn heavy_ui(&mut self, ui: &mut egui::Ui, palette: &theme::Palette, escape_claimed: bool) {
        let was_searching = PromptSearch::new(&self.filter_state.search).is_some();
        let top_out = heavy::heavy_top_bar(
            ui,
            palette,
            &self.selected_period,
            &self.filter_state.filter,
            &mut self.filter_state.search,
            self.hide,
        );
        if top_out.hide.clicked() {
            self.toggle_hide();
        }
        match top_out.action {
            Some(heavy::HeavyAction::PeriodChanged(p)) => self.change_period(p),
            Some(heavy::HeavyAction::OpenCustomPopover) => {
                self.custom_popover_open = !self.custom_popover_open;
            }
            _ => {}
        }
        if top_out.search_changed {
            self.change_search(was_searching);
        }
        self.show_filter_popup(&top_out.filter, palette);
        self.show_export_menu(&top_out.export, palette);
        if self.newer_index_version {
            newer_index_banner(ui, palette);
        }

        let heavy_model = heavy::HeavyModel::from_snapshot(
            self.heavy_snapshot.as_ref(),
            self.heavy_tab,
            self.selected_period.clone(),
            self.heavy_sort,
        );
        let drawer_open = self.detail_target.is_some();
        let selected_id = match (heavy_model.tab, self.detail_target.as_ref()) {
            (
                HeavyTab::Sessions,
                Some(DetailTarget::Session { session_id } | DetailTarget::Turn { session_id, .. }),
            ) => Some(session_id.clone()),
            (HeavyTab::Turns, Some(DetailTarget::Turn { turn_id, .. })) => Some(turn_id.clone()),
            _ => None,
        };

        let mut heavy_action = None;
        self.render_body_with_drawer(ui, palette, escape_claimed, |page_ui| {
            heavy_action = heavy::heavy_page(
                page_ui,
                palette,
                &heavy_model,
                drawer_open,
                selected_id.as_deref(),
            );
        });

        match heavy_action {
            Some(heavy::HeavyAction::TabChanged(tab)) => self.change_heavy_tab(tab),
            Some(heavy::HeavyAction::SortChanged(sort)) => {
                self.heavy_sort = sort;
                self.heavy_limit = HEAVY_PAGE_SIZE;
                self.refresh_page();
            }
            Some(heavy::HeavyAction::ShowMore) => {
                self.heavy_limit += HEAVY_PAGE_SIZE;
                self.refresh_page();
            }
            Some(heavy::HeavyAction::OpenRow { id }) => {
                let period = Some(self.selected_period.clone());
                match heavy_model.tab {
                    HeavyTab::Sessions => {
                        self.open_detail(DetailTarget::Session { session_id: id }, period, None);
                    }
                    HeavyTab::Turns => self.open_detail(
                        DetailTarget::Turn {
                            session_id: String::new(),
                            turn_id: id,
                        },
                        period,
                        None,
                    ),
                    HeavyTab::Projects => {}
                }
            }
            _ => {}
        }

        self.show_custom_range_popover(ui, palette);
    }

    fn live_ui(&mut self, ui: &mut egui::Ui, palette: &theme::Palette, escape_claimed: bool) {
        let top_out = live::top_bar(
            ui,
            palette,
            live::NavItem::Live.label(),
            &self.filter_state.filter,
            self.hide,
        );
        if top_out.hide.clicked() {
            self.toggle_hide();
        }
        self.show_filter_popup(&top_out.filter, palette);
        if self.newer_index_version {
            newer_index_banner(ui, palette);
        }

        let live_model = live::LiveModel::from_snapshot(self.live_page.as_ref());
        let drawer_open = self.detail_target.is_some();
        let selected_sid = self.detail_target.as_ref().map(|t| match t {
            DetailTarget::Session { session_id } | DetailTarget::Turn { session_id, .. } => {
                session_id.clone()
            }
        });
        let mut live_action = None;
        self.render_body_with_drawer(ui, palette, escape_claimed, |page_ui| {
            live_action = live::live_page(
                page_ui,
                palette,
                &live_model,
                drawer_open,
                selected_sid.as_deref(),
            );
        });
        match live_action {
            Some(live::LiveAction::OpenSession(idx)) => {
                if let Some(sess) = live_model.sessions.get(idx) {
                    self.open_detail(
                        DetailTarget::Session {
                            session_id: sess.session_id.clone(),
                        },
                        None,
                        None,
                    );
                }
            }
            Some(live::LiveAction::OpenHistory) => self.change_page("history"),
            None => {}
        }
    }

    fn show_custom_range_popover(&mut self, ui: &egui::Ui, palette: &theme::Palette) {
        if !self.custom_popover_open {
            return;
        }
        egui::Window::new("Custom Date Range")
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-28.0, 52.0))
            .resizable(false)
            .collapsible(false)
            .title_bar(false)
            .frame(
                egui::Frame::window(ui.style())
                    .fill(palette.side)
                    .stroke(egui::Stroke::new(1.0, palette.line_strong))
                    .corner_radius(egui::CornerRadius::same(6)),
            )
            .show(ui.ctx(), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
                ui.horizontal(|ui| {
                    ui.label(theme::text(
                        "Start:",
                        theme::TextSize::Small,
                        theme::Weight::Medium,
                        palette.text_2,
                    ));
                    ui.text_edit_singleline(&mut self.custom_start);
                });
                ui.horizontal(|ui| {
                    ui.label(theme::text(
                        "End:",
                        theme::TextSize::Small,
                        theme::Weight::Medium,
                        palette.text_2,
                    ));
                    ui.text_edit_singleline(&mut self.custom_end);
                });
                ui.horizontal(|ui| {
                    if theme::outline_button(ui, "Apply", palette).clicked() {
                        self.custom_popover_open = false;
                        self.change_period(PeriodSelection::Custom {
                            start_date: self.custom_start.clone(),
                            end_date: self.custom_end.clone(),
                        });
                    }
                    if theme::ghost_button(ui, "Cancel", palette).clicked() {
                        self.custom_popover_open = false;
                    }
                });
            });
    }

    fn render_body_with_drawer<F>(
        &mut self,
        ui: &mut egui::Ui,
        palette: &theme::Palette,
        escape_claimed: bool,
        render_page: F,
    ) where
        F: FnOnce(&mut egui::Ui),
    {
        let body_rect = ui.available_rect_before_wrap();
        if self.detail_target.is_none() {
            render_page(ui);
            return;
        }

        let drawer_w = drawer::DRAWER_WIDTH.min((body_rect.width() - MIN_PAGE_WIDTH).max(0.0));
        let split_x = body_rect.right() - drawer_w;
        let page_rect = egui::Rect::from_x_y_ranges(
            egui::Rangef::new(body_rect.left(), split_x),
            body_rect.y_range(),
        );
        let drawer_rect = egui::Rect::from_x_y_ranges(
            egui::Rangef::new(split_x, body_rect.right()),
            body_rect.y_range(),
        );

        let mut page_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(page_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        page_ui.set_clip_rect(page_rect);
        render_page(&mut page_ui);

        let mut drawer_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(drawer_rect)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        let can_go_back = self.detail_back_session_id.is_some();
        let detail_action = drawer::detail_drawer(
            &mut drawer_ui,
            palette,
            self.detail_snapshot.as_ref(),
            can_go_back,
            escape_claimed,
        );
        ui.advance_cursor_after_rect(body_rect);

        if let Some(act) = detail_action {
            match act {
                drawer::DetailAction::Close => self.close_detail(),
                drawer::DetailAction::OpenTurn {
                    session_id,
                    turn_id,
                } => {
                    let period = self.detail_period.clone();
                    self.open_detail(
                        DetailTarget::Turn {
                            session_id: session_id.clone(),
                            turn_id,
                        },
                        period,
                        Some(session_id),
                    );
                }
                drawer::DetailAction::BackToSession { session_id } => {
                    let period = self.detail_period.clone();
                    self.open_detail(DetailTarget::Session { session_id }, period, None);
                }
            }
        }
    }

    pub fn render(&mut self) {
        if self.is_occluded {
            return;
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => tex,
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                self.surface.configure(&self.device, &self.surface_config);
                tex
            }
            _ => return,
        };

        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let (mut full_output, is_dark) = self.build_ui();

        self.egui_winit_state
            .handle_platform_output(&self.window, full_output.platform_output);

        let paint_jobs = self
            .egui_ctx
            .tessellate(full_output.shapes, self.egui_ctx.pixels_per_point());

        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point: self.egui_ctx.pixels_per_point(),
        };

        for (id, deltas) in &full_output.textures_delta.set {
            for delta in deltas {
                self.renderer
                    .update_texture(&self.device, &self.queue, *id, delta);
            }
        }

        let palette = theme::palette(is_dark);
        let clear_color = wgpu::Color {
            r: f64::from(palette.bg.r()) / 255.0,
            g: f64::from(palette.bg.g()) / 255.0,
            b: f64::from(palette.bg.b()) / 255.0,
            a: 1.0,
        };
        execute_render_pass(
            &self.device,
            &self.queue,
            &mut self.renderer,
            &view,
            &paint_jobs,
            &screen_descriptor,
            clear_color,
        );
        self.queue.present(output);
        self.release_pending_export();

        for id in &full_output.textures_delta.free {
            self.renderer.free_texture(id);
        }
        full_output.textures_delta.clear();

        if full_output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay == Duration::ZERO)
            && !self.is_occluded
        {
            self.window.request_redraw();
        }
    }
}

impl Drop for DashboardWindow {
    fn drop(&mut self) {
        set_activation_policy_accessory();
    }
}

pub fn newer_index_banner(ui: &mut egui::Ui, palette: &theme::Palette) {
    let row_height = 36.0;
    let page_x = 28.0;
    let (row, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row_height),
        egui::Sense::hover(),
    );
    let content = egui::Rangef::new(row.left() + page_x, row.right() - page_x);
    let top = row.top() + (row_height - theme::TextSize::Small.line_height()) / 2.0;
    let text_rect = egui::Rect::from_x_y_ranges(
        content,
        egui::Rangef::new(top, top + theme::TextSize::Small.line_height()),
    );
    ui.new_child(
        egui::UiBuilder::new()
            .max_rect(text_rect)
            .layout(egui::Layout::left_to_right(egui::Align::Min)),
    )
    .add(
        egui::Label::new(theme::text(
            crate::index::NEWER_INDEX_MESSAGE,
            theme::TextSize::Small,
            theme::Weight::Medium,
            palette.warn,
        ))
        .truncate(),
    );
    theme::hairline_at(
        ui.painter(),
        content,
        row.bottom() - theme::HAIRLINE,
        palette.line,
    );
}

#[must_use]
pub fn restored_size(saved: Option<WindowSize>) -> WindowSize {
    saved
        .filter(|size| size.width.is_finite() && size.height.is_finite())
        .map_or(DEFAULT_SIZE, |size| WindowSize {
            width: size.width.max(MIN_SIZE.width),
            height: size.height.max(MIN_SIZE.height),
        })
}

pub(crate) fn execute_render_pass(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut egui_wgpu::Renderer,
    view: &wgpu::TextureView,
    paint_jobs: &[egui::epaint::ClippedPrimitive],
    screen_descriptor: &egui_wgpu::ScreenDescriptor,
    clear_color: wgpu::Color,
) {
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("lumeter_egui_encoder"),
    });

    renderer.update_buffers(device, queue, &mut encoder, paint_jobs, screen_descriptor);

    {
        let mut rpass = encoder
            .begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("lumeter_rpass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_color),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            .forget_lifetime();
        renderer.render(&mut rpass, paint_jobs, screen_descriptor);
    }

    queue.submit(std::iter::once(encoder.finish()));
}

const DOCK_ICON_PNG: &[u8] = include_bytes!("../../assets/icons/dock-256.png");

fn dock_icon_image() -> Option<objc2::rc::Retained<objc2_app_kit::NSImage>> {
    use objc2::AnyThread;
    use objc2_app_kit::NSImage;
    use objc2_foundation::NSData;

    let data = NSData::with_bytes(DOCK_ICON_PNG);
    NSImage::initWithData(NSImage::alloc(), &data)
}

fn apply_dock_icon(app: &objc2_app_kit::NSApplication) {
    use std::cell::OnceCell;

    use objc2::rc::Retained;
    use objc2_app_kit::NSImage;

    thread_local! {
        static DOCK_IMAGE: OnceCell<Option<Retained<NSImage>>> = const { OnceCell::new() };
    }

    DOCK_IMAGE.with(|cell| {
        if let Some(image) = cell.get_or_init(dock_icon_image) {
            unsafe {
                app.setApplicationIconImage(Some(image));
            }
        }
    });
}

pub fn set_activation_policy_regular() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        apply_dock_icon(&app);
        app.activate();
    }
}

pub fn set_activation_policy_accessory() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
}

#[cfg(test)]
mod icon_tests {
    use super::*;

    #[test]
    fn embedded_dock_icon_decodes_as_nsimage() {
        assert!(dock_icon_image().is_some());
    }
}
