use egui::emath::GuiRounding;
use egui::{
    Align, CornerRadius, Frame, Label, Layout, Margin, Popup, PopupCloseBehavior, Rangef, Rect,
    RectAlign, Response, Role, ScrollArea, Sense, Stroke, Ui, UiBuilder, WidgetInfo, pos2, vec2,
};

use crate::query::{Filter, FilterChoices, FilterGroup};
use crate::ui::theme::{self, Palette, TextSize, Weight, text};

const POPUP_WIDTH: f32 = 264.0;
const POPUP_GAP: f32 = 4.0;
const POPUP_PAD_X: i8 = 8;
const POPUP_PAD_TOP: i8 = 4;
const POPUP_PAD_BOTTOM: i8 = 8;
const HEADING_TOP: f32 = 10.0;
const HEADING_BOTTOM: f32 = 4.0;
const HEADING_INSET: f32 = 4.0;
const OPTION_HEIGHT: f32 = 24.0;
const OPTION_INSET: f32 = 6.0;
const OPTION_RADIUS: u8 = 4;
const DOT_TEXT_GAP: f32 = 6.0;
const FIELD_BOTTOM: f32 = 4.0;
const FOOT_TOP: f32 = 8.0;
const FOOT_HEIGHT: f32 = FOOT_TOP + theme::HAIRLINE + FOOT_TOP + theme::SMALL_BUTTON_HEIGHT;
const SCREEN_MARGIN: f32 = 16.0;
const MIN_LIST_HEIGHT: f32 = 120.0;

static NO_CHOICES: FilterChoices = FilterChoices {
    agents: Vec::new(),
    models: Vec::new(),
    projects: Vec::new(),
};

pub fn filter_button(ui: &mut Ui, palette: &Palette, filter: &Filter) -> Response {
    if filter.is_empty() {
        theme::ghost_toggle(ui, "Filter", false, palette)
    } else {
        let label = format!("Filter · {}", filter.selected_count());
        theme::ghost_toggle(ui, &label, true, palette)
    }
}

pub fn filter_popup(
    button: &Response,
    palette: &Palette,
    choices: Option<&FilterChoices>,
    filter: &mut Filter,
    project_query: &mut String,
) -> bool {
    let choices = choices.unwrap_or(&NO_CHOICES);
    let frame = Frame::new()
        .fill(palette.bg)
        .stroke(Stroke::new(theme::HAIRLINE, palette.line_strong))
        .corner_radius(CornerRadius::same(theme::CONTROL_RADIUS))
        .inner_margin(Margin {
            left: POPUP_PAD_X,
            right: POPUP_PAD_X,
            top: POPUP_PAD_TOP,
            bottom: POPUP_PAD_BOTTOM,
        });
    let content_width = POPUP_WIDTH - 2.0 * f32::from(POPUP_PAD_X) - 2.0 * theme::HAIRLINE;
    Popup::from_toggle_button_response(button)
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .align(RectAlign::BOTTOM_START)
        .align_alternatives(&[RectAlign::BOTTOM_END])
        .gap(POPUP_GAP)
        .width(content_width)
        .frame(frame)
        .accessible_name("Filter")
        .show(|ui| {
            ui.set_min_width(content_width);
            ui.set_max_width(content_width);
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let list_height = (ui.ctx().content_rect().bottom()
                - ui.max_rect().top()
                - FOOT_HEIGHT
                - SCREEN_MARGIN)
                .max(MIN_LIST_HEIGHT);
            let mut changed = ScrollArea::vertical()
                .max_height(list_height)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    let width = ui.available_width();
                    groups(ui, palette, choices, filter, project_query, width)
                })
                .inner;
            changed |= foot(ui, palette, filter, content_width);
            changed
        })
        .is_some_and(|inner| inner.inner)
}

fn groups(
    ui: &mut Ui,
    palette: &Palette,
    choices: &FilterChoices,
    filter: &mut Filter,
    project_query: &mut String,
    width: f32,
) -> bool {
    let mut changed = false;

    heading(ui, palette, "Agent", width);
    for agent in &choices.agents {
        let dot = theme::agent_color(palette, agent);
        changed |= option_row(
            ui,
            palette,
            filter,
            FilterGroup::Agent,
            agent,
            agent,
            Some(dot),
        );
    }

    heading(ui, palette, "Model", width);
    for model in &choices.models {
        changed |= option_row(ui, palette, filter, FilterGroup::Model, model, model, None);
    }

    heading(ui, palette, "Project", width);
    theme::search_field(ui, project_query, "Type a Project name", width, palette);
    ui.add_space(FIELD_BOTTOM);
    let needle = project_query.trim().to_lowercase();
    for project in &choices.projects {
        let selected = filter.is_selected(FilterGroup::Project, &project.key);
        if !selected && !project.search_text.contains(&needle) {
            continue;
        }
        changed |= option_row(
            ui,
            palette,
            filter,
            FilterGroup::Project,
            &project.key,
            &project.name,
            None,
        );
    }

    changed
}

fn heading(ui: &mut Ui, palette: &Palette, label: &str, width: f32) {
    let height = HEADING_TOP + TextSize::Caption.line_height() + HEADING_BOTTOM;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let text_rect = Rect::from_x_y_ranges(
        Rangef::new(rect.left() + HEADING_INSET, rect.right()),
        Rangef::new(
            rect.top() + HEADING_TOP,
            rect.top() + HEADING_TOP + TextSize::Caption.line_height(),
        ),
    );
    ui.new_child(UiBuilder::new().max_rect(text_rect)).add(
        Label::new(text(
            label,
            TextSize::Caption,
            Weight::Medium,
            palette.text_3,
        ))
        .truncate(),
    );
}

fn option_row(
    ui: &mut Ui,
    palette: &Palette,
    filter: &mut Filter,
    group: FilterGroup,
    value: &str,
    label: &str,
    dot: Option<egui::Color32>,
) -> bool {
    let selected = filter.is_selected(group, value);
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), OPTION_HEIGHT), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, selected, label));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill_rect = rect.round_to_pixels(painter.pixels_per_point());
        if selected {
            painter.rect_filled(fill_rect, CornerRadius::same(OPTION_RADIUS), palette.raised);
        } else if response.hovered() {
            painter.rect_filled(fill_rect, CornerRadius::same(OPTION_RADIUS), palette.hover);
        }
        let mut left = rect.left() + OPTION_INSET;
        if let Some(color) = dot {
            painter.circle_filled(
                pos2(left + theme::DOT_SIZE / 2.0, rect.center().y),
                theme::DOT_SIZE / 2.0,
                color,
            );
            left += theme::DOT_SIZE + DOT_TEXT_GAP;
        }
        let (weight, color) = if selected {
            (Weight::Semibold, palette.text)
        } else {
            (Weight::Regular, palette.text_2)
        };
        let text_top = rect.center().y - TextSize::Small.line_height() / 2.0;
        let text_rect = Rect::from_x_y_ranges(
            Rangef::new(left, rect.right() - OPTION_INSET),
            Rangef::new(text_top, text_top + TextSize::Small.line_height()),
        );
        ui.new_child(UiBuilder::new().max_rect(text_rect))
            .add(Label::new(text(label, TextSize::Small, weight, color)).truncate());
    }
    if response.clicked() {
        filter.toggle(group, value);
        return true;
    }
    false
}

fn foot(ui: &mut Ui, palette: &Palette, filter: &mut Filter, width: f32) -> bool {
    ui.add_space(FOOT_TOP);
    let (line, _) = ui.allocate_exact_size(vec2(width, theme::HAIRLINE), Sense::hover());
    theme::hairline_at(ui.painter(), line.x_range(), line.top(), palette.line);
    ui.add_space(FOOT_TOP);
    let clicked = ui
        .allocate_ui_with_layout(
            vec2(width, theme::SMALL_BUTTON_HEIGHT),
            Layout::right_to_left(Align::Center),
            |ui| theme::small_ghost_button(ui, "Clear", palette).clicked(),
        )
        .inner;
    if clicked && !filter.is_empty() {
        filter.clear();
        return true;
    }
    false
}
