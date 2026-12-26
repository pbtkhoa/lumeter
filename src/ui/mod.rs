#[cfg(feature = "gui")]
pub mod drawer;
#[cfg(feature = "gui")]
pub mod export;
#[cfg(feature = "gui")]
pub mod filter;
#[cfg(feature = "gui")]
pub mod heavy;
#[cfg(feature = "gui")]
pub mod history;
#[cfg(feature = "gui")]
pub mod live;
#[cfg(feature = "gui")]
pub mod popover;
#[cfg(feature = "gui")]
pub mod sources;
#[cfg(feature = "gui")]
pub mod theme;
#[cfg(feature = "gui")]
pub mod tray;
#[cfg(feature = "gui")]
pub mod window;

#[cfg(feature = "gui")]
pub use tray::{AppEvent, LaunchSetup, run_tray_app};

#[cfg(feature = "gui")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum PeriodControlAction {
    Changed(crate::query::PeriodSelection),
    OpenCustom,
}

#[cfg(feature = "gui")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum PeriodSegment {
    Today,
    Last7Days,
    Last30Days,
    Custom,
}

#[cfg(feature = "gui")]
impl From<&crate::query::PeriodSelection> for PeriodSegment {
    fn from(p: &crate::query::PeriodSelection) -> Self {
        match p {
            crate::query::PeriodSelection::Today => Self::Today,
            crate::query::PeriodSelection::Last7Days => Self::Last7Days,
            crate::query::PeriodSelection::Last30Days => Self::Last30Days,
            crate::query::PeriodSelection::Custom { .. } => Self::Custom,
        }
    }
}

#[cfg(feature = "gui")]
pub(crate) fn period_segmented_control(
    ui: &mut egui::Ui,
    palette: &theme::Palette,
    current_period: &crate::query::PeriodSelection,
) -> Option<PeriodControlAction> {
    let mut current_segment = PeriodSegment::from(current_period);
    let segments = [
        (PeriodSegment::Today, "Today"),
        (PeriodSegment::Last7Days, "7 days"),
        (PeriodSegment::Last30Days, "30 days"),
        (PeriodSegment::Custom, "Custom"),
    ];
    let prev_segment = current_segment;
    if theme::segmented_control(ui, &segments, &mut current_segment, palette) {
        if current_segment == PeriodSegment::Custom {
            return Some(PeriodControlAction::OpenCustom);
        }
        if current_segment != prev_segment {
            return Some(PeriodControlAction::Changed(match current_segment {
                PeriodSegment::Today => crate::query::PeriodSelection::Today,
                PeriodSegment::Last7Days => crate::query::PeriodSelection::Last7Days,
                PeriodSegment::Last30Days => crate::query::PeriodSelection::Last30Days,
                PeriodSegment::Custom => unreachable!(),
            }));
        }
    }
    None
}
