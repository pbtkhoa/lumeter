#![cfg(feature = "gui")]

use egui::Context;
use lumeter::model::Usage;
use lumeter::price::CostSummary;
use lumeter::query::{
    AgentHistoryRow, ChartBucket, DeltaResult, Filter, FilterChoices, HistoryMeasure,
    HistorySnapshot, PeriodSelection,
};
use lumeter::ui::history::{HistoryModel, history_page, history_top_bar};
use lumeter::ui::theme;

#[test]
fn test_history_ui_empty_state_light_and_dark() {
    for dark in [false, true] {
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx, dark);
        let palette = theme::palette(dark);

        let model = HistoryModel::from_snapshot(None, PeriodSelection::Today, HistoryMeasure::Cost);
        let mut full_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let top_out = history_top_bar(
                ui,
                &palette,
                &PeriodSelection::Today,
                &Filter::default(),
                false,
            );
            assert_eq!(top_out.action, None);

            let page_action = history_page(ui, &palette, &model);
            assert_eq!(page_action, None);
        });
        full_output.textures_delta.clear();
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn test_history_ui_with_data_and_measure_switching() {
    let ctx = Context::default();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);
    let palette = theme::palette(false);

    let buckets = vec![
        ChartBucket {
            label: "Wed 18".to_string(),
            is_now: false,
            claude_cost: 142.10,
            codex_cost: 8.20,
            antigravity_cost: 3.10,
            claude_tokens: 1_000_000,
            codex_tokens: 50_000,
            antigravity_tokens: 10_000,
            claude_active_ms: 3_600_000,
            codex_active_ms: 600_000,
            antigravity_active_ms: 300_000,
        },
        ChartBucket {
            label: "Today".to_string(),
            is_now: true,
            claude_cost: 153.37,
            codex_cost: 1.37,
            antigravity_cost: 1.08,
            claude_tokens: 1_200_000,
            codex_tokens: 20_000,
            antigravity_tokens: 5_000,
            claude_active_ms: 7_200_000,
            codex_active_ms: 120_000,
            antigravity_active_ms: 60_000,
        },
    ];

    let agent_rows = vec![
        AgentHistoryRow {
            agent: "Claude Code".to_string(),
            cost: CostSummary::Known(295.47),
            unpriced_models: Vec::new(),
            usage: Usage {
                input_tokens: 2_200_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            active_duration_ms: 10_800_000,
            sessions_count: 14,
        },
        AgentHistoryRow {
            agent: "Codex CLI".to_string(),
            cost: CostSummary::Known(9.57),
            unpriced_models: Vec::new(),
            usage: Usage {
                input_tokens: 70_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            active_duration_ms: 720_000,
            sessions_count: 3,
        },
        AgentHistoryRow {
            agent: "Antigravity".to_string(),
            cost: CostSummary::Partial(4.18),
            unpriced_models: Vec::new(),
            usage: Usage {
                input_tokens: 15_000,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_creation_5m: 0,
                cache_creation_1h: 0,
            },
            active_duration_ms: 360_000,
            sessions_count: 2,
        },
    ];

    let snapshot = HistorySnapshot {
        period: PeriodSelection::Last7Days,
        total_cost: CostSummary::Known(309.22),
        cost_delta: DeltaResult::Percent(12.0),
        total_usage: Usage {
            input_tokens: 2_285_000,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_5m: 0,
            cache_creation_1h: 0,
        },
        usage_delta: DeltaResult::Percent(9.0),
        total_active_duration_ms: 11_880_000,
        duration_delta: DeltaResult::Percent(-4.0),
        comparison_label: "against the previous 7 days".to_string(),
        chart_buckets: buckets,
        agent_rows,
        choices: FilterChoices::default(),
        hidden: false,
    };

    for measure in [
        HistoryMeasure::Cost,
        HistoryMeasure::Usage,
        HistoryMeasure::ActiveDuration,
    ] {
        let model =
            HistoryModel::from_snapshot(Some(&snapshot), PeriodSelection::Last7Days, measure);
        let mut full_output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let top_out = history_top_bar(
                ui,
                &palette,
                &PeriodSelection::Last7Days,
                &Filter::default(),
                false,
            );
            assert_eq!(top_out.action, None);

            let page_action = history_page(ui, &palette, &model);
            assert_eq!(page_action, None);
        });
        full_output.textures_delta.clear();
    }
}
