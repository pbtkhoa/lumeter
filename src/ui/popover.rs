use std::sync::Arc;
use std::time::Duration;

use egui::{
    Align, CentralPanel, Color32, CornerRadius, Frame, Label, Layout, Rangef, Rect, Response,
    Stroke, StrokeKind, Ui, UiBuilder, Widget, vec2,
};
use winit::dpi::{LogicalPosition, LogicalSize};
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Theme, Window, WindowAttributes, WindowId};

use crate::query::LiveSnapshot;
use crate::ui::live::{self, LiveModel, LiveSession, QuotaLine, SessionState};
use crate::ui::theme::{self, CONTROL_RADIUS, HAIRLINE, Palette, TextSize, Weight};
use crate::ui::tray::AppEvent;
use crate::ui::window::{
    create_egui_context, create_graphics, execute_render_pass, sync_window_theme,
};

pub const POPOVER_WIDTH: f32 = 328.0;
pub const POPOVER_PADDING: f32 = 16.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PopoverEvent {
    None,
    Close,
    OpenDashboard,
}

pub struct PopoverWindow {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: wgpu::SurfaceConfiguration,
    renderer: egui_wgpu::Renderer,
    egui_ctx: egui::Context,
    egui_winit_state: egui_winit::State,
    live_snapshot: Option<LiveSnapshot>,
    is_occluded: bool,
    last_height: f32,
    has_been_focused: bool,
    created_at: std::time::Instant,
}

impl PopoverWindow {
    pub fn new(
        event_loop: &ActiveEventLoop,
        proxy: EventLoopProxy<AppEvent>,
        tray_rect: tray_icon::Rect,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let monitor = event_loop
            .available_monitors()
            .find(|m| {
                let pos = m.position();
                let size = m.size();
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                let rx = tray_rect.position.x as i32;
                #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
                let ry = tray_rect.position.y as i32;
                #[allow(clippy::cast_possible_wrap)]
                let w = size.width as i32;
                #[allow(clippy::cast_possible_wrap)]
                let h = size.height as i32;
                rx >= pos.x && rx < pos.x + w && ry >= pos.y && ry < pos.y + h
            })
            .or_else(|| event_loop.primary_monitor());

        let scale_factor = monitor
            .as_ref()
            .map_or(2.0, winit::monitor::MonitorHandle::scale_factor);
        let logical_x = tray_rect.position.x / scale_factor;
        let logical_y = tray_rect.position.y / scale_factor;
        let logical_w = f64::from(tray_rect.size.width) / scale_factor;
        let logical_h = f64::from(tray_rect.size.height) / scale_factor;

        let center_x = logical_x + logical_w / 2.0;
        let bottom_y = logical_y + logical_h;

        let width = f64::from(POPOVER_WIDTH);
        let mut pop_x = center_x - width / 2.0;
        let pop_y = bottom_y + 4.0;

        if let Some(m) = &monitor {
            let m_pos = m.position();
            let m_size = m.size();
            let m_logical_x = f64::from(m_pos.x) / scale_factor;
            let m_logical_w = f64::from(m_size.width) / scale_factor;
            let min_x = m_logical_x + 8.0;
            let max_x = m_logical_x + m_logical_w - width - 8.0;
            pop_x = pop_x.clamp(min_x, max_x);
        }

        let initial_height = 360.0;
        let attributes = WindowAttributes::default()
            .with_title("Lumeter Popover")
            .with_decorations(false)
            .with_resizable(false)
            .with_inner_size(LogicalSize::new(POPOVER_WIDTH, initial_height))
            .with_position(LogicalPosition::new(pop_x, pop_y))
            .with_visible(false);

        let window = Arc::new(event_loop.create_window(attributes)?);
        let graphics = create_graphics(&window)?;
        let egui_ctx = create_egui_context(window.theme());

        #[allow(clippy::cast_possible_truncation)]
        let window_scale = window.scale_factor() as f32;

        let mut egui_winit_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            Some(window_scale),
            window.theme(),
            Some(2048),
        );
        egui_winit_state.init_accesskit(event_loop, &window, proxy);
        window.set_visible(true);
        window.focus_window();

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
            live_snapshot: None,
            is_occluded: false,
            last_height: initial_height,
            has_been_focused: false,
            created_at: std::time::Instant::now(),
        })
    }

    #[must_use]
    pub fn window_id(&self) -> WindowId {
        self.window.id()
    }

    pub fn update_live(&mut self, snapshot: LiveSnapshot) {
        self.live_snapshot = Some(snapshot);
        if !self.is_occluded {
            self.window.request_redraw();
        }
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

    pub fn on_window_event(&mut self, event: &WindowEvent) -> PopoverEvent {
        match event {
            WindowEvent::CloseRequested
            | WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key: Key::Named(NamedKey::Escape),
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } => {
                return PopoverEvent::Close;
            }
            WindowEvent::Focused(true) => {
                self.has_been_focused = true;
            }
            WindowEvent::Focused(false) => {
                if self.has_been_focused || self.created_at.elapsed() >= Duration::from_millis(300)
                {
                    return PopoverEvent::Close;
                }
            }
            WindowEvent::Occluded(occluded) => {
                self.is_occluded = *occluded;
                if !self.is_occluded {
                    self.window.request_redraw();
                }
                return PopoverEvent::None;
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
                return self.render();
            }
            _ => {}
        }

        let response = self.egui_winit_state.on_window_event(&self.window, event);
        if response.repaint && !self.is_occluded {
            self.window.request_redraw();
        }

        PopoverEvent::None
    }

    fn render(&mut self) -> PopoverEvent {
        if self.is_occluded {
            return PopoverEvent::None;
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex) => tex,
            wgpu::CurrentSurfaceTexture::Suboptimal(tex) => {
                self.surface.configure(&self.device, &self.surface_config);
                tex
            }
            _ => return PopoverEvent::None,
        };

        let view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        sync_window_theme(&self.window, &self.egui_ctx);
        let raw_input = self.egui_winit_state.take_egui_input(&self.window);
        let is_dark = self.egui_ctx.theme() == egui::Theme::Dark;
        let palette = theme::palette(is_dark);
        let live_model = LiveModel::from_snapshot(self.live_snapshot.as_ref());
        let today_cost = self
            .live_snapshot
            .as_ref()
            .map_or("$0.00", |s| s.formatted_today_cost.as_str());

        let mut event = None;
        let mut total_height = 0.0;

        let mut full_output = self.egui_ctx.run_ui(raw_input, |ui| {
            CentralPanel::default()
                .frame(Frame::new().fill(palette.bg))
                .show(ui, |ui| {
                    let (action_event, height) = popover_ui(ui, &palette, &live_model, today_cost);
                    event = action_event;
                    total_height = height;
                });
        });

        if (total_height - self.last_height).abs() > 2.0 && total_height > 100.0 {
            self.last_height = total_height;
            let _ = self
                .window
                .request_inner_size(LogicalSize::new(POPOVER_WIDTH, total_height));
        }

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

        event.unwrap_or(PopoverEvent::None)
    }
}

pub fn popover_ui(
    ui: &mut Ui,
    palette: &Palette,
    live_model: &LiveModel,
    today_cost: &str,
) -> (Option<PopoverEvent>, f32) {
    let available_w = POPOVER_WIDTH - 2.0 * POPOVER_PADDING;
    let x_range = Rangef::new(POPOVER_PADDING, POPOVER_PADDING + available_w);
    let mut top = POPOVER_PADDING;

    popover_top(
        ui,
        palette,
        x_range,
        &mut top,
        today_cost,
        live_model.burn_per_minute,
    );
    popover_quota(ui, palette, x_range, &mut top, &live_model.quotas);
    popover_running(ui, palette, x_range, &mut top, live_model);

    top += 14.0;
    theme::hairline_at(ui.painter(), x_range, top, palette.line);
    top += 1.0 + 12.0;

    let mut event = None;
    let btn_rect = Rect::from_x_y_ranges(x_range, Rangef::new(top, top + 32.0));
    let mut btn_ui = child(ui, btn_rect, Align::Min);
    if theme::wide_outline_button(&mut btn_ui, "Open dashboard", palette).clicked() {
        event = Some(PopoverEvent::OpenDashboard);
    }
    top += 32.0 + 14.0;

    let painter = ui.painter();
    let border_rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(POPOVER_WIDTH, top));
    painter.rect(
        border_rect,
        CornerRadius::same(CONTROL_RADIUS),
        Color32::TRANSPARENT,
        Stroke::new(HAIRLINE, palette.line),
        StrokeKind::Inside,
    );

    (event, top)
}

fn popover_top(
    ui: &mut Ui,
    palette: &Palette,
    x_range: Rangef,
    top: &mut f32,
    today_cost: &str,
    burn_per_minute: f64,
) {
    let caption_y = *top;
    let today_caption_rect = line_rect(x_range, caption_y, TextSize::Small);
    place(
        ui,
        today_caption_rect,
        Align::Min,
        Label::new(theme::text(
            "Today",
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .extend(),
    );
    let burn_caption_rect = line_rect(x_range, caption_y, TextSize::Small);
    place(
        ui,
        burn_caption_rect,
        Align::Max,
        Label::new(theme::text(
            "Burning now",
            TextSize::Small,
            Weight::Regular,
            palette.text_3,
        ))
        .extend(),
    );

    let val_y = caption_y + TextSize::Small.line_height() + 2.0;
    let today_val_rect = line_rect(x_range, val_y, TextSize::Hero);
    place(
        ui,
        today_val_rect,
        Align::Min,
        Label::new(theme::text(
            today_cost,
            TextSize::Hero,
            Weight::Semibold,
            palette.text,
        ))
        .truncate(),
    );

    let burn_val_y = val_y + TextSize::Hero.line_height() - TextSize::Body.line_height() - 5.0;
    let burn_val_rect = line_rect(x_range, burn_val_y, TextSize::Body);
    let burn_val = format!("${:.2}/min", burn_per_minute.max(0.0));
    let burn_color = if burn_per_minute >= 0.005 {
        palette.text
    } else {
        palette.text_3
    };
    place(
        ui,
        burn_val_rect,
        Align::Max,
        Label::new(theme::text(
            burn_val,
            TextSize::Body,
            Weight::Semibold,
            burn_color,
        ))
        .extend(),
    );

    *top = val_y + TextSize::Hero.line_height();
}

fn popover_quota(
    ui: &mut Ui,
    palette: &Palette,
    x_range: Rangef,
    top: &mut f32,
    quotas: &[QuotaLine],
) {
    if quotas.is_empty() {
        return;
    }
    *top += 14.0;
    theme::hairline_at(ui.painter(), x_range, *top, palette.line);
    *top += 1.0 + 12.0;

    place(
        ui,
        line_rect(x_range, *top, TextSize::Small),
        Align::Min,
        Label::new(theme::text(
            "Quota",
            TextSize::Small,
            Weight::Semibold,
            palette.text,
        ))
        .extend(),
    );
    *top += TextSize::Small.line_height() + 10.0;

    for (index, line) in quotas.iter().enumerate() {
        if index > 0 {
            *top += 12.0;
        }
        live::quota_block(ui, palette, line, x_range, *top, palette.bg);
        *top += live::quota_height(line);
    }
}

fn popover_running(
    ui: &mut Ui,
    palette: &Palette,
    x_range: Rangef,
    top: &mut f32,
    live_model: &LiveModel,
) {
    *top += 14.0;
    theme::hairline_at(ui.painter(), x_range, *top, palette.line);
    *top += 1.0 + 12.0;

    place(
        ui,
        line_rect(x_range, *top, TextSize::Small),
        Align::Min,
        Label::new(theme::text(
            "Running",
            TextSize::Small,
            Weight::Semibold,
            palette.text,
        ))
        .extend(),
    );
    *top += TextSize::Small.line_height() + 8.0;

    if live_model.sessions.is_empty() {
        place(
            ui,
            line_rect(x_range, *top, TextSize::Caption),
            Align::Min,
            Label::new(theme::text(
                "Nothing running",
                TextSize::Caption,
                Weight::Regular,
                palette.text_3,
            ))
            .extend(),
        );
        *top += TextSize::Caption.line_height() + 4.0;
    } else {
        for session in &live_model.sessions {
            popover_session_row(ui, palette, x_range, *top, session);
            *top += 36.0;
        }
    }
}

fn popover_session_row(
    ui: &mut Ui,
    palette: &Palette,
    x_range: Rangef,
    row_y: f32,
    session: &LiveSession,
) {
    let dot_y = row_y + (36.0 - theme::DOT_SIZE) / 2.0;
    theme::dot(
        &mut child(
            ui,
            Rect::from_min_size(
                egui::pos2(x_range.min, dot_y),
                vec2(theme::DOT_SIZE, theme::DOT_SIZE),
            ),
            Align::Min,
        ),
        theme::agent_color(palette, &session.agent),
    );

    let spark_w = 59.0;
    let spark_x = x_range.max - spark_w;
    let spark_y = row_y + (36.0 - 18.0) / 2.0;
    let spark_rect = Rect::from_min_size(egui::pos2(spark_x, spark_y), vec2(spark_w, 18.0));
    let spark_len = session.cost_per_minute.len();
    let spark_slice = if spark_len > 20 {
        &session.cost_per_minute[spark_len - 20..]
    } else {
        &session.cost_per_minute
    };
    let mut spark_ui = child(ui, spark_rect, Align::Min);
    theme::sparkline(
        &mut spark_ui,
        spark_slice,
        theme::agent_color(palette, &session.agent),
        palette.line,
        18.0,
    );

    let cost_galley = theme::galley(
        ui,
        theme::text(
            &session.session_cost,
            TextSize::Body,
            Weight::Semibold,
            palette.text,
        ),
    );
    let cost_w = cost_galley.size().x;
    let cost_x = spark_x - 8.0 - cost_w;
    let cost_y = row_y + (36.0 - TextSize::Body.line_height()) / 2.0;
    ui.painter()
        .galley(egui::pos2(cost_x, cost_y), cost_galley, palette.text);

    let col_left = x_range.min + theme::DOT_SIZE + 8.0;
    let col_right = cost_x - 8.0;
    if col_right > col_left {
        let name_rect = Rect::from_x_y_ranges(
            Rangef::new(col_left, col_right),
            Rangef::new(row_y + 2.0, row_y + 2.0 + TextSize::Body.line_height()),
        );
        place(
            ui,
            name_rect,
            Align::Min,
            Label::new(theme::text(
                &session.project,
                TextSize::Body,
                Weight::Semibold,
                palette.text,
            ))
            .truncate(),
        );

        let is_wait = session.state == SessionState::WaitingForYou;
        let (state_color, state_weight) = if is_wait {
            (palette.warn, Weight::Semibold)
        } else {
            (palette.text_3, Weight::Regular)
        };
        let state_rect = Rect::from_x_y_ranges(
            Rangef::new(col_left, col_right),
            Rangef::new(row_y + 18.0, row_y + 18.0 + TextSize::Caption.line_height()),
        );
        place(
            ui,
            state_rect,
            Align::Min,
            Label::new(theme::text(
                session.state.label(),
                TextSize::Caption,
                state_weight,
                state_color,
            ))
            .truncate(),
        );
    }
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
