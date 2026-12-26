use egui::emath::GuiRounding;
use egui::{
    CornerRadius, Frame, Label, Margin, Popup, PopupCloseBehavior, Rangef, Rect, RectAlign,
    Response, Role, Sense, Stroke, Ui, UiBuilder, WidgetInfo, vec2,
};

use crate::ui::theme::{self, Palette, TextSize, Weight, text};

const MENU_WIDTH: f32 = 168.0;
const MENU_GAP: f32 = 4.0;
const MENU_PAD: i8 = 4;
const OPTION_HEIGHT: f32 = 24.0;
const OPTION_INSET: f32 = 6.0;
const OPTION_RADIUS: u8 = 4;

pub const TABLE_CSV_LABEL: &str = "CSV of this table";
pub const PERIOD_JSON_LABEL: &str = "JSON of the period";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportChoice {
    TableCsv,
    PeriodJson,
}

#[must_use]
pub fn export_menu(button: &Response, palette: &Palette) -> Option<ExportChoice> {
    let frame = Frame::new()
        .fill(palette.bg)
        .stroke(Stroke::new(theme::HAIRLINE, palette.line_strong))
        .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS))
        .inner_margin(Margin::same(MENU_PAD));
    let content_width = MENU_WIDTH - 2.0 * f32::from(MENU_PAD) - 2.0 * theme::HAIRLINE;
    Popup::from_toggle_button_response(button)
        .close_behavior(PopupCloseBehavior::CloseOnClick)
        .align(RectAlign::BOTTOM_END)
        .gap(MENU_GAP)
        .width(content_width)
        .frame(frame)
        .accessible_name("Export")
        .show(|ui| {
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let csv = option_row(ui, palette, TABLE_CSV_LABEL);
            let json = option_row(ui, palette, PERIOD_JSON_LABEL);
            if csv {
                Some(ExportChoice::TableCsv)
            } else if json {
                Some(ExportChoice::PeriodJson)
            } else {
                None
            }
        })
        .and_then(|inner| inner.inner)
}

fn option_row(ui: &mut Ui, palette: &Palette, label: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), OPTION_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::MenuItem, true, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let hovered = response.hovered();
        if hovered {
            painter.rect_filled(
                rect.round_to_pixels(painter.pixels_per_point()),
                CornerRadius::same(OPTION_RADIUS),
                palette.hover,
            );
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
