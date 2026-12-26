#![cfg(feature = "gui")]

use egui::Context;
use lumeter::model::Usage;
use lumeter::price::CostSummary;
use lumeter::query::{FilterChoices, LiveSessionItem, LiveSessionState, LiveSnapshot};
use lumeter::quota::{AccountQuota, QuotaWindow};
use lumeter::ui::live::{LiveModel, NavItem, QuotaReading, SidebarModel, sidebar};
use lumeter::ui::popover::{POPOVER_WIDTH, popover_ui};
use lumeter::ui::theme;

#[test]
fn test_popover_ui_empty_sessions() {
    let ctx = Context::default();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);
    let palette = theme::palette(false);

    let empty_snapshot = LiveSnapshot {
        today_cost: CostSummary::Known(12.34),
        formatted_today_cost: "$12.34".to_string(),
        sessions: vec![],
        choices: FilterChoices::default(),
        legacy_sessions_count: 0,
        sources_notices: 0,
        hidden: false,
        quotas: vec![AccountQuota {
            agent: "Claude Code".to_string(),
            data_folder: std::path::PathBuf::from("/Users/dev/.claude"),
            label: "Claude Code".to_string(),
            windows: vec![],
        }],
        now_ms: 1_764_500_000_000,
    };
    let model = LiveModel::from_snapshot(Some(&empty_snapshot));

    let mut full_output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let (event, height) = popover_ui(ui, &palette, &model, "$12.34");
        assert_eq!(event, None);
        assert!(height > 200.0);
        assert!(height < 350.0);
    });
    full_output.textures_delta.clear();
}

#[test]
fn test_popover_ui_with_running_sessions_and_action() {
    let ctx = Context::default();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, true);
    let palette = theme::palette(true);

    let sparkline_30 = [0.1; 30];
    let live_item = LiveSessionItem {
        session_id: "s1".to_string(),
        agent: "Claude Code".to_string(),
        project_name: "lumeter-agent".to_string(),
        is_protected: false,
        state: LiveSessionState::Working,
        prompt_line: Some("Fix bug".to_string()),
        turn_cost: CostSummary::Known(0.12),
        turn_usage: Usage::default(),
        turn_duration_ms: 12_000,
        session_cost: CostSummary::Known(4.56),
        session_usage: Usage::default(),
        session_duration_ms: 60_000,
        sparkline_cost_per_minute: sparkline_30,
        project_key: "lumeter-agent".to_string(),
    };

    let snapshot = LiveSnapshot {
        today_cost: CostSummary::Known(155.82),
        formatted_today_cost: "$155.82".to_string(),
        sessions: vec![live_item],
        choices: FilterChoices::default(),
        legacy_sessions_count: 0,
        sources_notices: 0,
        hidden: false,
        quotas: vec![AccountQuota {
            agent: "Claude Code".to_string(),
            data_folder: std::path::PathBuf::from("/Users/dev/.claude"),
            label: "Claude Code".to_string(),
            windows: vec![],
        }],
        now_ms: 1_764_500_000_000,
    };
    let model = LiveModel::from_snapshot(Some(&snapshot));

    let mut full_output = ctx.run_ui(egui::RawInput::default(), |ui| {
        let (event, height) = popover_ui(ui, &palette, &model, "$155.82");
        assert_eq!(event, None);
        assert!(height > 250.0);
    });
    full_output.textures_delta.clear();
}

#[test]
fn test_popover_position_clamping_seam() {
    let scale_factor = 2.0;
    let tray_x = 1800.0;
    let tray_y = 0.0;
    let tray_w = 40.0;
    let tray_h = 24.0;

    let logical_x = tray_x / scale_factor;
    let logical_y = tray_y / scale_factor;
    let logical_w = tray_w / scale_factor;
    let logical_h = tray_h / scale_factor;

    let center_x = logical_x + logical_w / 2.0;
    let bottom_y = logical_y + logical_h;

    let width = f64::from(POPOVER_WIDTH);
    let mut pop_x = center_x - width / 2.0;
    let pop_y = bottom_y + 4.0;

    let screen_min_x = 0.0 + 8.0;
    let screen_max_x = 1000.0 - width - 8.0;
    pop_x = pop_x.clamp(screen_min_x, screen_max_x);

    assert_eq!(pop_y, 16.0);
    assert_eq!(pop_x, screen_max_x);
}

#[test]
fn test_popover_and_sidebar_render_multiple_account_quotas() {
    let now_ms = 1_764_500_000_000_i64;
    let snapshot = LiveSnapshot {
        today_cost: CostSummary::Known(155.82),
        formatted_today_cost: "$155.82".to_string(),
        sessions: vec![],
        choices: FilterChoices::default(),
        legacy_sessions_count: 0,
        sources_notices: 0,
        hidden: false,
        quotas: vec![
            AccountQuota {
                agent: "Claude Code".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.claude"),
                label: "~/.claude".to_string(),
                windows: vec![QuotaWindow {
                    window_key: "five_hour".to_string(),
                    label: "5-hour".to_string(),
                    percent: 87.0,
                    resets_at_ms: now_ms + 72 * 60_000,
                    fetched_at_ms: now_ms - 120_000,
                    sort_order: 0,
                }],
            },
            AccountQuota {
                agent: "Claude Code".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.claude-work"),
                label: "~/.claude-work".to_string(),
                windows: vec![QuotaWindow {
                    window_key: "weekly_all".to_string(),
                    label: "Weekly".to_string(),
                    percent: 92.0,
                    resets_at_ms: now_ms + 3_600_000,
                    fetched_at_ms: now_ms - 60_000,
                    sort_order: 1,
                }],
            },
            AccountQuota {
                agent: "Codex CLI".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.codex"),
                label: "Codex CLI".to_string(),
                windows: vec![],
            },
        ],
        now_ms,
    };

    let model = LiveModel::from_snapshot(Some(&snapshot));
    assert_eq!(model.quotas.len(), 3);
    assert_eq!(
        model.quotas[0].reading,
        QuotaReading::Used {
            percent: 87,
            window: "5-hour".to_string(),
            resets: "resets in 1h 12m".to_string(),
        }
    );
    assert_eq!(model.quotas[2].reading, QuotaReading::Unavailable);

    let sidebar_model = SidebarModel::from_snapshot(Some(&snapshot), NavItem::Live, &[]);
    assert_eq!(sidebar_model.quotas.len(), 3);

    for dark in [false, true] {
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx, dark);
        let palette = theme::palette(dark);
        let mut out_pop = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (event, height) = popover_ui(ui, &palette, &model, "$155.82");
            assert_eq!(event, None);
            assert!(height > 280.0);
        });
        out_pop.textures_delta.clear();

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 680.0),
            )),
            ..egui::RawInput::default()
        };
        let mut out_side = ctx.run_ui(input, |ui| {
            assert_eq!(sidebar(ui, &palette, &sidebar_model), None);
        });
        out_side.textures_delta.clear();
    }
}

#[test]
fn test_popover_and_sidebar_render_codex_used_and_antigravity_exhausted_and_no_quota() {
    use chrono::{Local, TimeZone};
    let now = Local.with_ymd_and_hms(2026, 12, 6, 15, 0, 0).unwrap();
    let now_ms = now.timestamp_millis();
    let reset_today = Local
        .with_ymd_and_hms(2026, 12, 6, 19, 43, 0)
        .unwrap()
        .timestamp_millis();
    let snapshot = LiveSnapshot {
        today_cost: CostSummary::Known(42.10),
        formatted_today_cost: "$42.10".to_string(),
        sessions: vec![],
        choices: FilterChoices::default(),
        legacy_sessions_count: 0,
        sources_notices: 0,
        hidden: false,
        quotas: vec![
            AccountQuota {
                agent: "Codex CLI".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.codex"),
                label: "Codex CLI".to_string(),
                windows: vec![QuotaWindow {
                    window_key: "five_hour".to_string(),
                    label: "5-hour".to_string(),
                    percent: 44.0,
                    resets_at_ms: now_ms + 90 * 60_000,
                    fetched_at_ms: now_ms - 120_000,
                    sort_order: 0,
                }],
            },
            AccountQuota {
                agent: "Antigravity".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.gemini"),
                label: "Antigravity".to_string(),
                windows: vec![QuotaWindow {
                    window_key: "exhausted:gemini-3.1-flash-image".to_string(),
                    label: "gemini-3.1-flash-image".to_string(),
                    percent: 100.0,
                    resets_at_ms: reset_today,
                    fetched_at_ms: now_ms - 60_000,
                    sort_order: 0,
                }],
            },
            AccountQuota {
                agent: "Claude Code".to_string(),
                data_folder: std::path::PathBuf::from("/Users/dev/.claude"),
                label: "Claude Code".to_string(),
                windows: vec![],
            },
        ],
        now_ms,
    };

    let model = LiveModel::from_snapshot(Some(&snapshot));
    assert_eq!(model.quotas.len(), 3);
    assert_eq!(
        model.quotas[0].reading,
        QuotaReading::Used {
            percent: 44,
            window: "5-hour".to_string(),
            resets: "resets in 1h 30m".to_string(),
        }
    );
    assert_eq!(
        model.quotas[1].reading,
        QuotaReading::Exhausted {
            resets_at: "today 19:43".to_string(),
        }
    );
    assert_eq!(model.quotas[2].reading, QuotaReading::Unavailable);

    let sidebar_model = SidebarModel::from_snapshot(Some(&snapshot), NavItem::Live, &[]);
    for dark in [false, true] {
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx, dark);
        let palette = theme::palette(dark);
        let mut out_pop = ctx.run_ui(egui::RawInput::default(), |ui| {
            let (event, _) = popover_ui(ui, &palette, &model, "$42.10");
            assert_eq!(event, None);
        });
        out_pop.textures_delta.clear();

        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1040.0, 680.0),
            )),
            ..egui::RawInput::default()
        };
        let mut out_side = ctx.run_ui(input, |ui| {
            assert_eq!(sidebar(ui, &palette, &sidebar_model), None);
        });
        out_side.textures_delta.clear();
    }
}
