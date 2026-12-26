use lumeter::model::Usage;
use lumeter::price::{CostSummary, PriceTable};

#[test]
fn test_embedded_price_table_loads() {
    let table = PriceTable::embedded();
    assert!(table.models.contains_key("claude-opus-5-5"));
    assert!(table.models.contains_key("claude-opus-5"));
    assert!(table.models.contains_key("claude-sonnet-5-5"));
    assert!(table.models.contains_key("claude-haiku-5-5"));
    assert!(table.models.contains_key("claude-haiku-4-5"));
    assert!(table.models.contains_key("claude-fable-5-2"));
}

#[test]
fn test_price_selection_by_date() {
    let table = PriceTable::embedded();

    let old_sonnet = table
        .find_pricing("claude-sonnet-5-5", "2026-09-01")
        .expect("sonnet found");
    assert_eq!(old_sonnet.effective_date, "2025-01-01");
    assert!((old_sonnet.cache_read - 0.20).abs() < 1e-6);

    let new_sonnet = table
        .find_pricing("claude-sonnet-5-5", "2026-10-08")
        .expect("sonnet found");
    assert_eq!(new_sonnet.effective_date, "2026-10-07");
    assert!((new_sonnet.cache_read - 0.10).abs() < 1e-6);
}

#[test]
fn test_model_alias_normalization() {
    let table = PriceTable::embedded();
    let pricing = table
        .find_pricing("claude-haiku-4-5-20251001", "2026-11-01")
        .expect("haiku found");
    assert!((pricing.input - 1.0).abs() < 1e-6);
    assert!((pricing.output - 5.0).abs() < 1e-6);
}

#[test]
fn test_haiku_long_context_tier() {
    let table = PriceTable::embedded();

    let usage_short = Usage {
        input_tokens: 50_000,
        output_tokens: 1_000,
        cache_read_tokens: 0,
        cache_creation_5m: 0,
        cache_creation_1h: 0,
    };
    let cost_short = table
        .calculate_request_cost("claude-haiku-5-5", "2026-11-20", &usage_short)
        .expect("cost computed");
    let expected_short = (50_000.0 * 0.10 + 1_000.0 * 0.50) / 1_000_000.0;
    assert!((cost_short - expected_short).abs() < 1e-6);

    let usage_long = Usage {
        input_tokens: 100_001,
        output_tokens: 1_000,
        cache_read_tokens: 0,
        cache_creation_5m: 0,
        cache_creation_1h: 0,
    };
    let cost_long = table
        .calculate_request_cost("claude-haiku-5-5", "2026-11-20", &usage_long)
        .expect("cost computed");
    let expected_long = (100_001.0 * 0.50 + 1_000.0 * 2.50) / 1_000_000.0;
    assert!((cost_long - expected_long).abs() < 1e-6);
}

#[test]
fn test_cache_tier_cost() {
    let table = PriceTable::embedded();
    let usage = Usage {
        input_tokens: 1_000_000,
        output_tokens: 1_000_000,
        cache_read_tokens: 1_000_000,
        cache_creation_5m: 1_000_000,
        cache_creation_1h: 1_000_000,
    };
    let cost = table
        .calculate_request_cost("claude-opus-5-5", "2026-11-20", &usage)
        .expect("opus cost computed");
    let expected = 4.0 + 20.0 + 0.20 + 5.0 + 8.0;
    assert!((cost - expected).abs() < 1e-6);
}

#[test]
fn test_cost_summary_formatting() {
    assert_eq!(CostSummary::Known(1.234).format_tray(), "$1.23");
    assert_eq!(CostSummary::Known(0.0).format_tray(), "$0.00");
    assert_eq!(CostSummary::Partial(1.20).format_tray(), "≥ $1.20");
    assert_eq!(CostSummary::Unknown.format_tray(), "?");
}
