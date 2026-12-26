use std::sync::{Arc, OnceLock};

use egui::emath::GuiRounding as _;
use egui::epaint::FontColorTransferFunction;
use egui::style::{
    KineticScrollStyle, ScrollAnimation, ScrollFadeStyle, ScrollStyle, WidgetVisuals,
};
use egui::{
    Color32, Context, CornerRadius, FallbackRequest, FontData, FontDefinitions, FontFamily, FontId,
    FontInsert, FontProvider, FontSelection, Frame, Galley, Mesh, Painter, Rangef, Rect, Response,
    RichText, Role, Sense, Shadow, Stroke, StrokeKind, Style, TextEdit, TextWrapMode, Theme, Ui,
    Vec2, Visuals, WidgetInfo, WidgetText, pos2, vec2,
};
use egui_system_font_provider::SystemFontProvider;

const UI_FONT_NAME: &str = "Lumeter Inter";
const UI_FONT: &[u8] = include_bytes!("../../assets/fonts/Lumeter-Inter.ttf");

pub const HAIRLINE: f32 = 1.0;
pub const DOT_SIZE: f32 = 8.0;
pub const METER_HEIGHT: f32 = 6.0;
const METER_GAP: f32 = 2.0;
const METER_SEGMENTS: u8 = 20;
const SPARK_BAR: f32 = 2.0;
const SPARK_STEP: f32 = 3.0;
const SPARK_ZERO_TICK: f32 = 1.0;
pub const BUTTON_HEIGHT: f32 = 28.0;
pub const SMALL_BUTTON_HEIGHT: f32 = 24.0;
const GHOST_PADDING: f32 = 9.0;
const OUTLINE_PADDING: f32 = 11.0;
pub const CONTROL_RADIUS: u8 = 6;
pub const SWITCH_WIDTH: f32 = 30.0;
pub const SWITCH_HEIGHT: f32 = 18.0;
const SWITCH_KNOB: f32 = 14.0;

static SYSTEM_FONTS: OnceLock<Arc<dyn FontProvider>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub bg: Color32,
    pub side: Color32,
    pub raised: Color32,
    pub hover: Color32,
    pub line: Color32,
    pub line_strong: Color32,
    pub text: Color32,
    pub text_2: Color32,
    pub text_3: Color32,
    pub ink: Color32,
    pub on_ink: Color32,
    pub claude: Color32,
    pub codex: Color32,
    pub antigravity: Color32,
    pub warn: Color32,
    pub crit: Color32,
}

#[must_use]
pub fn palette(dark: bool) -> Palette {
    if dark {
        Palette {
            bg: Color32::from_rgb(0x1C, 0x1C, 0x1B),
            side: Color32::from_rgb(0x16, 0x16, 0x15),
            raised: Color32::from_rgb(0x2A, 0x2A, 0x28),
            hover: Color32::from_rgb(0x23, 0x23, 0x22),
            line: Color32::from_rgb(0x2D, 0x2D, 0x2B),
            line_strong: Color32::from_rgb(0x3F, 0x3F, 0x3C),
            text: Color32::from_rgb(0xEE, 0xEE, 0xEC),
            text_2: Color32::from_rgb(0xB1, 0xB1, 0xAC),
            text_3: Color32::from_rgb(0x8D, 0x8D, 0x88),
            ink: Color32::from_rgb(0xEE, 0xEE, 0xEC),
            on_ink: Color32::from_rgb(0x1A, 0x1A, 0x18),
            claude: Color32::from_rgb(0xE8, 0x85, 0x5E),
            codex: Color32::from_rgb(0x35, 0xB9, 0x9F),
            antigravity: Color32::from_rgb(0x6E, 0x9E, 0xF5),
            warn: Color32::from_rgb(0xF0, 0xA6, 0x3C),
            crit: Color32::from_rgb(0xF2, 0x71, 0x5F),
        }
    } else {
        Palette {
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            side: Color32::from_rgb(0xF5, 0xF5, 0xF3),
            raised: Color32::from_rgb(0xED, 0xED, 0xEA),
            hover: Color32::from_rgb(0xF4, 0xF4, 0xF2),
            line: Color32::from_rgb(0xE5, 0xE5, 0xE1),
            line_strong: Color32::from_rgb(0xD3, 0xD3, 0xCE),
            text: Color32::from_rgb(0x1A, 0x1A, 0x18),
            text_2: Color32::from_rgb(0x55, 0x55, 0x4F),
            text_3: Color32::from_rgb(0x6E, 0x6E, 0x68),
            ink: Color32::from_rgb(0x1A, 0x1A, 0x18),
            on_ink: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            claude: Color32::from_rgb(0xD2, 0x60, 0x3A),
            codex: Color32::from_rgb(0x0F, 0x8F, 0x79),
            antigravity: Color32::from_rgb(0x2F, 0x6B, 0xDB),
            warn: Color32::from_rgb(0x9A, 0x52, 0x00),
            crit: Color32::from_rgb(0xC2, 0x30, 0x1C),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextSize {
    Caption,
    Small,
    Body,
    Title,
    Figure,
    Hero,
}

impl TextSize {
    #[must_use]
    pub const fn points(self) -> f32 {
        match self {
            Self::Caption => 11.0,
            Self::Small => 12.0,
            Self::Body => 13.0,
            Self::Title => 15.0,
            Self::Figure => 20.0,
            Self::Hero => 28.0,
        }
    }

    #[must_use]
    pub const fn line_height(self) -> f32 {
        match self {
            Self::Caption => 14.0,
            Self::Small | Self::Body => 16.0,
            Self::Title => 20.0,
            Self::Figure => 24.0,
            Self::Hero => 32.0,
        }
    }

    #[must_use]
    pub const fn letter_spacing(self) -> f32 {
        match self {
            Self::Figure => -0.2,
            Self::Hero => -0.5,
            Self::Caption | Self::Small | Self::Body | Self::Title => 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    Regular,
    Medium,
    Semibold,
}

impl Weight {
    #[must_use]
    pub const fn wght(self) -> f32 {
        match self {
            Self::Regular => 400.0,
            Self::Medium => 500.0,
            Self::Semibold => 600.0,
        }
    }
}

#[must_use]
pub fn text(
    content: impl Into<String>,
    size: TextSize,
    weight: Weight,
    color: Color32,
) -> RichText {
    RichText::new(content)
        .family(FontFamily::Proportional)
        .size(size.points())
        .line_height(Some(size.line_height()))
        .extra_letter_spacing(size.letter_spacing())
        .variation("wght", weight.wght())
        .color(color)
}

#[must_use]
pub fn galley(ui: &Ui, rich: RichText) -> Arc<Galley> {
    WidgetText::from(rich).into_galley(
        ui,
        Some(TextWrapMode::Extend),
        f32::INFINITY,
        FontSelection::Default,
    )
}

#[must_use]
pub fn baseline(galley: &Galley) -> f32 {
    galley
        .rows
        .first()
        .and_then(|row| row.row.glyphs.first().map(|glyph| row.pos.y + glyph.pos.y))
        .unwrap_or_else(|| galley.size().y)
}

pub fn start_system_font_scan() {
    system_fonts();
}

pub fn install_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::empty();
    fonts.font_data.insert(
        UI_FONT_NAME.to_owned(),
        Arc::new(FontData::from_static(UI_FONT)),
    );
    fonts
        .families
        .insert(FontFamily::Proportional, vec![UI_FONT_NAME.to_owned()]);
    fonts
        .families
        .insert(FontFamily::Monospace, vec![UI_FONT_NAME.to_owned()]);
    ctx.set_fonts(fonts);
    ctx.set_font_providers(vec![system_fonts()]);
}

fn system_fonts() -> Arc<dyn FontProvider> {
    Arc::clone(SYSTEM_FONTS.get_or_init(|| {
        Arc::new(BaselineAlignedFallback {
            system: SystemFontProvider::new(),
            primary: LineMetrics::read(UI_FONT, 0),
        })
    }))
}

struct BaselineAlignedFallback {
    system: SystemFontProvider,
    primary: Option<LineMetrics>,
}

impl FontProvider for BaselineAlignedFallback {
    fn font_for(&self, request: &FallbackRequest<'_>) -> Option<FontInsert> {
        let mut insert = self.system.font_for(request)?;
        let bytes: &[u8] = AsRef::<[u8]>::as_ref(&*insert.data.font);
        if let (Some(primary), Some(face)) =
            (self.primary, LineMetrics::read(bytes, insert.data.index))
        {
            insert.data.tweak.y_offset_factor += primary.baseline_shift_to(face);
        }
        Some(insert)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LineMetrics {
    ascent: f32,
    descent: f32,
    line_gap: f32,
}

impl LineMetrics {
    fn baseline_shift_to(self, face: Self) -> f32 {
        let ascent_and_descent = (self.ascent - face.ascent) - (self.descent - face.descent);
        f32::midpoint(ascent_and_descent, face.line_gap - self.line_gap)
    }

    fn read(bytes: &[u8], index: u32) -> Option<Self> {
        let face = face_offset(bytes, index)?;
        let head = table_offset(bytes, face, *b"head")?;
        let units = f32::from(read_u16(bytes, head + 18)?);
        if units <= 0.0 {
            return None;
        }
        let os2 = table_offset(bytes, face, *b"OS/2");
        let use_typo = os2
            .and_then(|os2| read_u16(bytes, os2 + 62))
            .is_some_and(|selection| selection & 0x80 != 0);
        let metrics = match os2 {
            Some(os2) if use_typo => os2 + 68,
            _ => table_offset(bytes, face, *b"hhea")? + 4,
        };
        let ascent = read_i16(bytes, metrics)?;
        let descent = read_i16(bytes, metrics + 2)?;
        let line_gap = read_i16(bytes, metrics + 4)?;
        if ascent == 0 && descent == 0 {
            return None;
        }
        Some(Self {
            ascent: f32::from(ascent) / units,
            descent: -f32::from(descent) / units,
            line_gap: f32::from(line_gap) / units,
        })
    }
}

fn face_offset(bytes: &[u8], index: u32) -> Option<usize> {
    if bytes.get(0..4)? == b"ttcf" {
        let count = read_u32(bytes, 8)?;
        if index >= count {
            return None;
        }
        let entry = 12 + 4 * usize::try_from(index).ok()?;
        usize::try_from(read_u32(bytes, entry)?).ok()
    } else if index == 0 {
        Some(0)
    } else {
        None
    }
}

fn table_offset(bytes: &[u8], face: usize, tag: [u8; 4]) -> Option<usize> {
    let tables = usize::from(read_u16(bytes, face + 4)?);
    (0..tables).find_map(|table| {
        let record = face + 12 + 16 * table;
        if bytes.get(record..record + 4)? == tag.as_slice() {
            usize::try_from(read_u32(bytes, record + 8)?).ok()
        } else {
            None
        }
    })
}

fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn read_i16(bytes: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

pub fn apply_style(ctx: &Context, dark: bool) {
    ctx.style_mut_of(Theme::Light, |style| {
        configure_style(style, &palette(false), false);
    });
    ctx.style_mut_of(Theme::Dark, |style| {
        configure_style(style, &palette(true), true);
    });
    ctx.set_theme(if dark { Theme::Dark } else { Theme::Light });
}

fn configure_style(style: &mut Style, palette: &Palette, dark: bool) {
    style.visuals = visuals(palette, dark);
    style.animation_time = 0.0;
    style.spacing.item_spacing = vec2(8.0, 0.0);
    style.spacing.scroll = ScrollStyle {
        fade: ScrollFadeStyle {
            strength: 0.0,
            size: 0.0,
        },
        kinetic: KineticScrollStyle {
            decay_time: 0.0,
            rubber_band: false,
            ..KineticScrollStyle::default()
        },
        ..ScrollStyle::solid()
    };
    style.scroll_animation = ScrollAnimation::none();
    style.interaction.selectable_labels = false;
    style.interaction.multi_widget_text_select = false;
}

fn visuals(palette: &Palette, dark: bool) -> Visuals {
    let mut visuals = if dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    visuals.override_text_color = None;
    visuals.weak_text_color = Some(palette.text_3);
    visuals.hyperlink_color = palette.text;
    visuals.faint_bg_color = palette.hover;
    visuals.extreme_bg_color = palette.bg;
    visuals.text_edit_bg_color = Some(palette.bg);
    visuals.code_bg_color = palette.raised;
    visuals.warn_fg_color = palette.warn;
    visuals.error_fg_color = palette.crit;
    visuals.window_fill = palette.bg;
    visuals.window_stroke = Stroke::new(HAIRLINE, palette.line_strong);
    visuals.window_shadow = Shadow::NONE;
    visuals.popup_shadow = Shadow::NONE;
    visuals.window_corner_radius = CornerRadius::same(8);
    visuals.menu_corner_radius = CornerRadius::same(CONTROL_RADIUS);
    visuals.panel_fill = palette.bg;
    visuals.striped = false;
    visuals.text_options.color_transfer_function = FontColorTransferFunction::Off;
    visuals.selection.bg_fill = palette.line_strong;
    visuals.selection.stroke = Stroke::new(HAIRLINE, palette.text);
    visuals.widgets.noninteractive = widget_visuals(palette.bg, palette.line, palette.text);
    visuals.widgets.inactive = widget_visuals(palette.bg, palette.line_strong, palette.text_2);
    visuals.widgets.hovered = widget_visuals(palette.raised, palette.line_strong, palette.text);
    visuals.widgets.active = widget_visuals(palette.raised, palette.line_strong, palette.text);
    visuals.widgets.open = widget_visuals(palette.raised, palette.line_strong, palette.text);
    visuals
}

fn widget_visuals(fill: Color32, stroke: Color32, text: Color32) -> WidgetVisuals {
    WidgetVisuals {
        bg_fill: fill,
        weak_bg_fill: fill,
        bg_stroke: Stroke::new(HAIRLINE, stroke),
        corner_radius: CornerRadius::same(CONTROL_RADIUS),
        fg_stroke: Stroke::new(HAIRLINE, text),
        expansion: 0.0,
    }
}

#[must_use]
pub fn agent_color(palette: &Palette, agent: &str) -> Color32 {
    match agent {
        "Claude Code" => palette.claude,
        "Codex CLI" => palette.codex,
        "Antigravity" => palette.antigravity,
        _ => palette.text_3,
    }
}

pub fn dot(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(DOT_SIZE), Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .circle_filled(rect.center(), DOT_SIZE / 2.0, color);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum QuotaLevel {
    Normal,
    High,
    Critical,
}

impl QuotaLevel {
    #[must_use]
    pub fn from_percent(percent: f32) -> Self {
        if percent >= 90.0 {
            Self::Critical
        } else if percent >= 75.0 {
            Self::High
        } else {
            Self::Normal
        }
    }

    #[must_use]
    pub const fn color(self, palette: &Palette) -> Color32 {
        match self {
            Self::Normal => palette.text_2,
            Self::High => palette.warn,
            Self::Critical => palette.crit,
        }
    }
}

pub fn quota_meter(
    ui: &mut Ui,
    width: f32,
    fraction: f32,
    level: QuotaLevel,
    palette: &Palette,
    gap: Color32,
) {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width, METER_HEIGHT), Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(
            Role::Meter,
            ui.is_enabled(),
            format!("{:.0}% used", fraction * 100.0),
        )
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let pixels_per_point = ui.ctx().pixels_per_point();
    let track = rect.round_to_pixels(pixels_per_point);
    let painter = ui.painter();
    painter.rect_filled(track, CornerRadius::same(1), palette.line_strong);
    if fraction > 0.0 {
        let fill_right =
            (track.left() + track.width() * fraction).round_to_pixels(pixels_per_point);
        let fill = Rect::from_min_max(track.min, pos2(fill_right, track.bottom()));
        let corners = if fraction < 1.0 {
            CornerRadius {
                nw: 1,
                ne: 0,
                sw: 1,
                se: 0,
            }
        } else {
            CornerRadius::same(1)
        };
        painter.rect_filled(fill, corners, level.color(palette));
    }
    let gaps = f32::from(METER_SEGMENTS - 1);
    let segment = (track.width() - gaps * METER_GAP) / f32::from(METER_SEGMENTS);
    let mut mesh = Mesh::default();
    for index in 1..METER_SEGMENTS {
        let left = (track.left() + f32::from(index) * (segment + METER_GAP) - METER_GAP)
            .round_to_pixels(pixels_per_point);
        mesh.add_colored_rect(
            Rect::from_min_max(
                pos2(left, track.top()),
                pos2(left + METER_GAP, track.bottom()),
            ),
            gap,
        );
    }
    painter.add(mesh);
}

#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
pub fn sparkline(ui: &mut Ui, values: &[f64], color: Color32, zero: Color32, height: f32) {
    let width = (values.len() as f32 * SPARK_STEP - (SPARK_STEP - SPARK_BAR)).max(0.0);
    let (rect, response) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    response.widget_info(|| {
        WidgetInfo::labeled(
            Role::Image,
            ui.is_enabled(),
            format!("Cost per minute, last {} minutes", values.len()),
        )
    });
    if !ui.is_rect_visible(rect) {
        return;
    }
    let pixels_per_point = ui.ctx().pixels_per_point();
    let origin = rect.left_bottom().round_to_pixels(pixels_per_point);
    let largest = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .fold(0.0_f64, f64::max);
    let mut mesh = Mesh::default();
    for (index, value) in values.iter().enumerate() {
        let (bar_height, fill) = if *value > 0.0 && largest > 0.0 {
            let scaled = (*value / largest) as f32 * height;
            (scaled.round().clamp(SPARK_BAR, height), color)
        } else {
            (SPARK_ZERO_TICK, zero)
        };
        let left = origin.x + index as f32 * SPARK_STEP;
        let bar = Rect::from_min_max(
            pos2(left, origin.y - bar_height),
            pos2(left + SPARK_BAR, origin.y),
        )
        .round_to_pixels(pixels_per_point);
        mesh.add_colored_rect(bar, fill);
    }
    ui.painter().add(mesh);
}

pub fn hairline(ui: &mut Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), HAIRLINE), Sense::hover());
    if ui.is_rect_visible(rect) {
        hairline_at(ui.painter(), rect.x_range(), rect.top(), color);
    }
}

pub fn hairline_at(painter: &Painter, x: Rangef, top: f32, color: Color32) {
    let rect = Rect::from_x_y_ranges(x, Rangef::new(top, top + HAIRLINE))
        .round_to_pixels(painter.pixels_per_point());
    let mut mesh = Mesh::default();
    mesh.add_colored_rect(rect, color);
    painter.add(mesh);
}

pub fn ghost_button(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    button(ui, label, palette, ButtonStyle::Ghost, BUTTON_HEIGHT)
}

pub fn small_ghost_button(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    button(ui, label, palette, ButtonStyle::Ghost, SMALL_BUTTON_HEIGHT)
}

pub fn ghost_toggle(ui: &mut Ui, label: &str, on: bool, palette: &Palette) -> Response {
    let style = if on {
        ButtonStyle::GhostOn
    } else {
        ButtonStyle::Ghost
    };
    button(ui, label, palette, style, BUTTON_HEIGHT)
}

pub fn hide_toggle(ui: &mut Ui, hidden: bool, palette: &Palette) -> Response {
    let label = if hidden { "Hidden" } else { "Hide" };
    ghost_toggle(ui, label, hidden, palette)
}

pub fn outline_button(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    button(ui, label, palette, ButtonStyle::Outline, BUTTON_HEIGHT)
}

pub fn switch(ui: &mut Ui, label: &str, on: bool, palette: &Palette) -> Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(SWITCH_WIDTH, SWITCH_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Switch, ui.is_enabled(), on, label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let painter = ui.painter();
    let track = rect.round_to_pixels(painter.pixels_per_point());
    let (track_color, knob_color) = if on {
        (palette.ink, palette.on_ink)
    } else {
        (palette.line_strong, palette.bg)
    };
    painter.rect_filled(track, CornerRadius::same(9), track_color);
    let inset = (SWITCH_HEIGHT - SWITCH_KNOB) / 2.0;
    let knob_x = if on {
        rect.right() - inset - SWITCH_KNOB / 2.0
    } else {
        rect.left() + inset + SWITCH_KNOB / 2.0
    };
    painter.circle_filled(pos2(knob_x, rect.center().y), SWITCH_KNOB / 2.0, knob_color);
    response
}

pub fn link(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    let color = if ui.is_enabled() {
        palette.text
    } else {
        palette.text_3
    };
    let rich = text(label, TextSize::Small, Weight::Regular, color).underline();
    let link_galley = galley(ui, rich);
    let (rect, response) = ui.allocate_exact_size(
        vec2(link_galley.size().x, TextSize::Small.line_height()),
        Sense::click(),
    );
    response.widget_info(|| WidgetInfo::labeled(Role::Link, ui.is_enabled(), label));
    if ui.is_rect_visible(rect) {
        ui.painter().galley(rect.left_top(), link_galley, color);
    }
    response
}

pub fn search_field(
    ui: &mut Ui,
    value: &mut String,
    placeholder: &str,
    width: f32,
    palette: &Palette,
) -> Response {
    let size = vec2(width, BUTTON_HEIGHT);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    let outline = rect.round_to_pixels(painter.pixels_per_point());
    painter.rect(
        outline,
        CornerRadius::same(CONTROL_RADIUS),
        palette.bg,
        Stroke::new(HAIRLINE, palette.line_strong),
        StrokeKind::Inside,
    );
    let inner = rect.shrink2(vec2(10.0, 6.0));
    let mut child_ui = ui.new_child(egui::UiBuilder::new().max_rect(inner));
    child_ui.style_mut().visuals.override_text_color = Some(palette.text);
    child_ui.add(
        TextEdit::singleline(value)
            .frame(Frame::NONE)
            .desired_width(inner.width())
            .font(FontId::new(
                TextSize::Small.points(),
                FontFamily::Proportional,
            ))
            .hint_text(text(
                placeholder,
                TextSize::Small,
                Weight::Regular,
                palette.text_3,
            )),
    )
}

pub fn wide_outline_button(ui: &mut Ui, label: &str, palette: &Palette) -> Response {
    let text_galley = galley(
        ui,
        text(label, TextSize::Body, Weight::Medium, Color32::PLACEHOLDER),
    );
    let size = vec2(ui.available_width(), 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = response.hovered();
    let painter = ui.painter();
    let outline = rect.round_to_pixels(painter.pixels_per_point());
    let fill = if hovered {
        palette.raised
    } else {
        Color32::TRANSPARENT
    };
    painter.rect(
        outline,
        CornerRadius::same(CONTROL_RADIUS),
        fill,
        Stroke::new(HAIRLINE, palette.line_strong),
        StrokeKind::Inside,
    );
    let text_pos = pos2(
        rect.center().x - text_galley.size().x / 2.0,
        rect.center().y - text_galley.size().y / 2.0,
    );
    let text_color = if hovered {
        palette.text
    } else {
        palette.text_2
    };
    let text_galley = galley(ui, text(label, TextSize::Body, Weight::Medium, text_color));
    painter.galley(text_pos, text_galley, text_color);
    response
}

pub fn segmented_control<T: PartialEq + Copy>(
    ui: &mut Ui,
    items: &[(T, &str)],
    selected: &mut T,
    palette: &Palette,
) -> bool {
    let height = BUTTON_HEIGHT;
    let mut total_width = 4.0;
    let mut galleys = Vec::with_capacity(items.len());
    for &(item, label) in items {
        let is_sel = item == *selected;
        let weight = if is_sel {
            Weight::Semibold
        } else {
            Weight::Medium
        };
        let color = if is_sel { palette.text } else { palette.text_2 };
        let g = galley(ui, text(label, TextSize::Small, weight, color));
        total_width += g.size().x + 20.0;
        galleys.push((item, label, g));
    }

    let (rect, _) = ui.allocate_exact_size(vec2(total_width, height), Sense::hover());
    let mut responses = Vec::with_capacity(galleys.len());
    let mut cur_x = rect.left() + 2.0;
    let seg_y = rect.top() + 2.0;
    let seg_h = height - 4.0;

    for &(item, label, ref g) in &galleys {
        let seg_w = g.size().x + 16.0;
        let seg_rect = Rect::from_min_size(pos2(cur_x, seg_y), vec2(seg_w, seg_h));
        let resp = ui.allocate_rect(seg_rect, Sense::click());
        let is_sel = item == *selected;
        resp.widget_info(|| {
            WidgetInfo::selected(Role::RadioButton, ui.is_enabled(), is_sel, label)
        });
        responses.push((seg_rect, resp));
        cur_x += seg_w + 2.0;
    }

    let mut changed = false;
    let painter = ui.painter();
    let outer_rect = rect.round_to_pixels(painter.pixels_per_point());
    painter.rect(
        outer_rect,
        CornerRadius::same(6),
        Color32::TRANSPARENT,
        Stroke::new(HAIRLINE, palette.line_strong),
        StrokeKind::Inside,
    );

    for (i, (item, _label, g)) in galleys.into_iter().enumerate() {
        let (seg_rect, response) = &responses[i];
        let is_sel = item == *selected;
        if response.clicked() {
            *selected = item;
            changed = true;
        }

        if is_sel {
            painter.rect_filled(
                seg_rect.round_to_pixels(painter.pixels_per_point()),
                CornerRadius::same(4),
                palette.raised,
            );
        } else if response.hovered() {
            painter.rect_filled(
                seg_rect.round_to_pixels(painter.pixels_per_point()),
                CornerRadius::same(4),
                palette.hover,
            );
        }

        let text_pos = pos2(
            seg_rect.center().x - g.size().x / 2.0,
            seg_rect.center().y - g.size().y / 2.0,
        );
        painter.galley(text_pos, g, palette.text);
    }

    changed
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ButtonStyle {
    Ghost,
    GhostOn,
    Outline,
}

fn button(
    ui: &mut Ui,
    label: &str,
    palette: &Palette,
    style: ButtonStyle,
    height: f32,
) -> Response {
    let text_galley = galley(
        ui,
        text(label, TextSize::Small, Weight::Medium, Color32::PLACEHOLDER),
    );
    let padding = if style == ButtonStyle::Outline {
        OUTLINE_PADDING
    } else {
        GHOST_PADDING
    };
    let size = vec2(text_galley.size().x + 2.0 * padding, height);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| match style {
        ButtonStyle::GhostOn => WidgetInfo::selected(Role::Button, ui.is_enabled(), true, label),
        ButtonStyle::Ghost | ButtonStyle::Outline => {
            WidgetInfo::labeled(Role::Button, ui.is_enabled(), label)
        }
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = response.hovered();
    let painter = ui.painter();
    let outline = rect.round_to_pixels(painter.pixels_per_point());
    match style {
        ButtonStyle::Outline => {
            let fill = if hovered {
                palette.raised
            } else {
                Color32::TRANSPARENT
            };
            painter.rect(
                outline,
                CornerRadius::same(CONTROL_RADIUS),
                fill,
                Stroke::new(HAIRLINE, palette.line_strong),
                StrokeKind::Inside,
            );
        }
        ButtonStyle::GhostOn => {
            painter.rect_filled(outline, CornerRadius::same(CONTROL_RADIUS), palette.raised);
        }
        ButtonStyle::Ghost => {}
    }
    let color = if !ui.is_enabled() {
        palette.text_3
    } else if style != ButtonStyle::Ghost || hovered {
        palette.text
    } else {
        palette.text_2
    };
    let top = rect.top() + (height - TextSize::Small.line_height()) / 2.0;
    painter.galley(pos2(rect.left() + padding, top), text_galley, color);
    response
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn format_tokens(tokens: u64) -> String {
    if tokens < 1_000 {
        return format!("{tokens} tok");
    }
    if tokens < 999_500 {
        let thousands = (tokens as f64 / 1_000.0).round();
        return format!("{thousands:.0}k tok");
    }
    let (value, unit) = if tokens < 999_500_000 {
        (tokens as f64 / 1_000_000.0, "M")
    } else {
        (tokens as f64 / 1_000_000_000.0, "B")
    };
    format!("{} tok", three_digits(value, unit))
}

fn three_digits(value: f64, unit: &str) -> String {
    let decimals = [9.995, 99.95]
        .iter()
        .filter(|limit| value < **limit)
        .count();
    let formatted = format!("{value:.decimals$}");
    let trimmed = if formatted.contains('.') {
        formatted.trim_end_matches('0').trim_end_matches('.')
    } else {
        formatted.as_str()
    };
    format!("{trimmed}{unit}")
}

#[must_use]
pub fn format_duration(ms: i64) -> String {
    let minutes = ms.max(0) / 60_000;
    let hours = minutes / 60;
    if hours > 0 {
        format!("{hours}h {:02}m", minutes % 60)
    } else {
        format!("{minutes}m")
    }
}

#[cfg(test)]
mod tests {
    use super::{LineMetrics, UI_FONT, format_duration, format_tokens};

    #[test]
    fn tokens_read_like_the_mockup() {
        assert_eq!(format_tokens(812), "812 tok");
        assert_eq!(format_tokens(51_000), "51k tok");
        assert_eq!(format_tokens(310_000), "310k tok");
        assert_eq!(format_tokens(999_499), "999k tok");
        assert_eq!(format_tokens(999_500), "1M tok");
        assert_eq!(format_tokens(4_100_000), "4.1M tok");
        assert_eq!(format_tokens(21_400_000), "21.4M tok");
        assert_eq!(format_tokens(71_200_000), "71.2M tok");
        assert_eq!(format_tokens(212_000_000), "212M tok");
        assert_eq!(format_tokens(1_310_000_000), "1.31B tok");
    }

    #[test]
    fn durations_read_like_the_mockup() {
        assert_eq!(format_duration(-5), "0m");
        assert_eq!(format_duration(4 * 60_000 + 59_999), "4m");
        assert_eq!(format_duration(48 * 60_000), "48m");
        assert_eq!(format_duration(182 * 60_000), "3h 02m");
        assert_eq!(format_duration(1_745 * 60_000), "29h 05m");
    }

    #[test]
    fn ui_font_line_metrics_are_read_from_the_file() {
        let metrics = LineMetrics::read(UI_FONT, 0).expect("Inter has head and hhea tables");
        assert!((metrics.ascent - 1984.0 / 2048.0).abs() < 1e-6);
        assert!((metrics.descent - 494.0 / 2048.0).abs() < 1e-6);
        assert!(metrics.line_gap.abs() < 1e-6);
        assert!(metrics.baseline_shift_to(metrics).abs() < 1e-6);
        assert!(LineMetrics::read(UI_FONT, 1).is_none());
        assert!(LineMetrics::read(&[0, 1, 0, 0], 0).is_none());
    }
}
