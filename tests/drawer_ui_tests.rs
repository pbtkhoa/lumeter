#![cfg(feature = "gui")]

use egui::Context;
use lumeter::model::Usage;
use lumeter::price::CostSummary;
use lumeter::query::{
    DetailBackgroundRow, DetailSnapshot, DetailSummary, DetailTurnRow, SessionDetailSnapshot,
    TurnDetailSnapshot, TurnRoleModelRow, UnpricedModelUsage,
};
use lumeter::ui::drawer::detail_drawer;
use lumeter::ui::theme;

#[test]
#[allow(clippy::too_many_lines)]
fn test_detail_drawer_session_and_turn_light_and_dark() {
    for dark in [false, true] {
        let ctx = Context::default();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx, dark);
        let palette = theme::palette(dark);

        let session_snap = DetailSnapshot::Session(SessionDetailSnapshot {
            session_id: "sess-1".to_string(),
            summary: DetailSummary {
                project_key: "data-pipeline".to_string(),
                project_name: "data-pipeline".to_string(),
                hidden: false,
                agent: "Claude Code".to_string(),
                started_ms: Some(1_764_000_000_000),
                still_running: true,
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
            turns: vec![
                DetailTurnRow {
                    turn_id: "sess-1:t1".to_string(),
                    started_ms: Some(1_764_003_600_000),
                    prompt_line: Some(
                        "tại sao app bị crash khi xoay màn hình trên iPad? 🚀".to_string(),
                    ),
                    cost: CostSummary::Known(48.10),
                    unpriced_models: Vec::new(),
                    usage: Usage {
                        input_tokens: 500_000,
                        output_tokens: 400_000,
                        cache_read_tokens: 90_000_000,
                        cache_creation_5m: 2_000_000,
                        cache_creation_1h: 0,
                    },
                    active_duration_ms: 3_120_000,
                    duration_ms: 3_840_000,
                    still_running: true,
                },
                DetailTurnRow {
                    turn_id: "sess-1:t2".to_string(),
                    started_ms: Some(1_764_000_000_000),
                    prompt_line: Some("修复支付回调重复入账的问题，并补上单元测试".to_string()),
                    cost: CostSummary::Known(78.99),
                    unpriced_models: Vec::new(),
                    usage: Usage {
                        input_tokens: 600_000,
                        output_tokens: 400_000,
                        cache_read_tokens: 109_600_000,
                        cache_creation_5m: 2_200_000,
                        cache_creation_1h: 0,
                    },
                    active_duration_ms: 6_540_000,
                    duration_ms: 7_080_000,
                    still_running: false,
                },
            ],
            background: Some(DetailBackgroundRow {
                usage: Usage {
                    input_tokens: 100_000,
                    output_tokens: 100_000,
                    cache_read_tokens: 6_000_000,
                    cache_creation_5m: 100_000,
                    cache_creation_1h: 0,
                },
                cost: CostSummary::Known(8.48),
                unpriced_models: Vec::new(),
            }),
        });

        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 628.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw.clone(), |ui| {
            let act = detail_drawer(ui, &palette, Some(&session_snap), false, false);
            assert_eq!(act, None);
        });
        out.textures_delta.clear();

        let turn_snap = DetailSnapshot::Turn(TurnDetailSnapshot {
            session_id: "sess-1".to_string(),
            turn_id: "sess-1:t1".to_string(),
            prompt_line: Some("tại sao app bị crash khi xoay màn hình trên iPad? 🚀".to_string()),
            summary: DetailSummary {
                project_key: "data-pipeline".to_string(),
                project_name: "data-pipeline".to_string(),
                hidden: false,
                agent: "Claude Code".to_string(),
                started_ms: Some(1_764_003_600_000),
                still_running: true,
                cost: CostSummary::Partial(48.10),
                unpriced_models: vec![UnpricedModelUsage {
                    model: "unknown-preview".to_string(),
                    tokens: 12_000,
                }],
                usage: Usage {
                    input_tokens: 500_000,
                    output_tokens: 400_000,
                    cache_read_tokens: 90_000_000,
                    cache_creation_5m: 2_000_000,
                    cache_creation_1h: 0,
                },
                active_duration_ms: 3_120_000,
                duration_ms: 3_840_000,
            },
            main_models: vec![TurnRoleModelRow {
                model: "claude-opus-5-5".to_string(),
                usage: Usage {
                    input_tokens: 300_000,
                    output_tokens: 200_000,
                    cache_read_tokens: 50_000_000,
                    cache_creation_5m: 1_000_000,
                    cache_creation_1h: 0,
                },
                cost: CostSummary::Known(28.10),
                unpriced_models: Vec::new(),
            }],
            subagent_models: vec![TurnRoleModelRow {
                model: "claude-sonnet-5-5".to_string(),
                usage: Usage {
                    input_tokens: 200_000,
                    output_tokens: 200_000,
                    cache_read_tokens: 40_000_000,
                    cache_creation_5m: 1_000_000,
                    cache_creation_1h: 0,
                },
                cost: CostSummary::Known(20.00),
                unpriced_models: Vec::new(),
            }],
        });

        let mut out2 = ctx.run_ui(raw, |ui| {
            let act = detail_drawer(ui, &palette, Some(&turn_snap), true, false);
            assert_eq!(act, None);
        });
        out2.textures_delta.clear();
    }
}
