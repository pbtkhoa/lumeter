#![cfg(feature = "gui")]

use egui::Context;
use lumeter::model::Usage;
use lumeter::price::CostSummary;
use lumeter::query::{
    Filter, FilterChoices, HeavyRow, HeavySnapshot, HeavySort, HeavyTab, PeriodSelection,
    UnpricedModelUsage,
};
use lumeter::ui::heavy::{HeavyModel, heavy_page, heavy_top_bar};
use lumeter::ui::theme;

#[test]
fn test_heavy_ui_empty_light_and_dark() {
    for dark in [false, true] {
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx, dark);
        let palette = theme::palette(dark);
        let mut search = String::new();

        let model = HeavyModel::from_snapshot(
            None,
            HeavyTab::Sessions,
            PeriodSelection::Last7Days,
            HeavySort::Cost,
        );

        let mut full_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let top = heavy_top_bar(
                ui,
                &palette,
                &PeriodSelection::Last7Days,
                &Filter::default(),
                &mut search,
                false,
            );
            assert_eq!(top.action, None);
            let page = heavy_page(ui, &palette, &model, false, None);
            assert_eq!(page, None);
        });
        full_output.textures_delta.clear();
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_heavy_ui_all_tabs_and_widths() {
    let ctx = Context::default();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);
    let palette = theme::palette(false);

    let rows = vec![
        HeavyRow {
            id: "r1".to_string(),
            project_key: "r1".to_string(),
            title: "data-pipeline".to_string(),
            subtitle: "修复支付回调重复入账的问题，并补上单元测试 🚀".to_string(),
            timestamp_ms: Some(1_764_000_000_000),
            agent: "Claude Code".to_string(),
            agent_count: 1,
            agents: vec!["Claude Code".to_string()],
            sessions_count: 1,
            turns_count: 1,
            cost: CostSummary::Known(135.57),
            unpriced_models: Vec::new(),
            usage: Usage {
                input_tokens: 1_200_000,
                output_tokens: 900_000,
                cache_read_tokens: 205_600_000,
                cache_creation_5m: 4_300_000,
                cache_creation_1h: 0,
            },
            active_duration_ms: 9_660_000,
            duration_ms: 10_920_000,
        },
        HeavyRow {
            id: "r2".to_string(),
            project_key: "r2".to_string(),
            title: "invoice-api".to_string(),
            subtitle: "viết test cho hàm tính thuế VAT, gồm cả trường hợp làm tròn".to_string(),
            timestamp_ms: Some(1_763_900_000_000),
            agent: "Antigravity".to_string(),
            agent_count: 2,
            agents: vec!["Antigravity".to_string(), "Codex CLI".to_string()],
            sessions_count: 1,
            turns_count: 1,
            cost: CostSummary::Partial(9.45),
            unpriced_models: vec![UnpricedModelUsage {
                model: "codex-auto-review".to_string(),
                tokens: 42_000,
            }],
            usage: Usage {
                input_tokens: 500_000,
                output_tokens: 100_000,
                cache_read_tokens: 5_500_000,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            active_duration_ms: 1_860_000,
            duration_ms: 2_640_000,
        },
        HeavyRow {
            id: "r3".to_string(),
            project_key: "r3".to_string(),
            title: "docs-site".to_string(),
            subtitle: "rewrite the install guide for Linux".to_string(),
            timestamp_ms: Some(1_763_800_000_000),
            agent: "Codex CLI".to_string(),
            agent_count: 1,
            agents: vec!["Codex CLI".to_string()],
            sessions_count: 1,
            turns_count: 1,
            cost: CostSummary::Unknown,
            unpriced_models: vec![UnpricedModelUsage {
                model: "codex-auto-review".to_string(),
                tokens: 11_700_000,
            }],
            usage: Usage {
                input_tokens: 11_000_000,
                output_tokens: 700_000,
                cache_read_tokens: 0,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            active_duration_ms: 1_560_000,
            duration_ms: 3_720_000,
        },
    ];

    for width in [832.0f32, 712.0f32] {
        for tab in [HeavyTab::Projects, HeavyTab::Sessions, HeavyTab::Turns] {
            for sort in [
                HeavySort::Cost,
                HeavySort::UsageCacheRead,
                HeavySort::ActiveDuration,
                HeavySort::Duration,
            ] {
                let snap = HeavySnapshot {
                    hidden: false,
                    tab,
                    period: PeriodSelection::Last7Days,
                    sort,
                    total_count: 58,
                    rows: rows.clone(),
                    max_sort_value: 135.57,
                    search: None,
                    choices: FilterChoices::default(),
                };
                let model =
                    HeavyModel::from_snapshot(Some(&snap), tab, PeriodSelection::Last7Days, sort);
                let mut search = String::new();
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 620.0),
                    )),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    let _ = heavy_top_bar(
                        ui,
                        &palette,
                        &PeriodSelection::Last7Days,
                        &Filter::default(),
                        &mut search,
                        false,
                    );
                    let _ = heavy_page(ui, &palette, &model, false, None);
                });
                out.textures_delta.clear();
            }
        }
    }

    for narrow_w in [432.0f32, 312.0f32] {
        let snap = HeavySnapshot {
            hidden: false,
            tab: HeavyTab::Sessions,
            period: PeriodSelection::Last7Days,
            sort: HeavySort::Cost,
            total_count: 58,
            rows: rows.clone(),
            max_sort_value: 135.57,
            search: None,
            choices: FilterChoices::default(),
        };
        let model = HeavyModel::from_snapshot(
            Some(&snap),
            HeavyTab::Sessions,
            PeriodSelection::Last7Days,
            HeavySort::Cost,
        );
        let mut search = String::new();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(narrow_w, 620.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let _ = heavy_top_bar(
                ui,
                &palette,
                &PeriodSelection::Last7Days,
                &Filter::default(),
                &mut search,
                false,
            );
            let _ = heavy_page(ui, &palette, &model, true, Some("r1"));
        });
        out.textures_delta.clear();
    }
}
