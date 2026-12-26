use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use lumeter::index::Index;
use lumeter::price::PriceTable;
use lumeter::source::antigravity::discovery::find_transcripts;
use lumeter::source::antigravity::reader::AGENT;
use lumeter::source::folders::FolderAgent;
use serde_json::Value;

const TOKEN_FIELDS: [&str; 3] = ["input_tokens", "output_tokens", "cache_read_tokens"];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Tally {
    calls: u64,
    input: u64,
    output: u64,
    cache_read: u64,
}

impl Tally {
    fn add(&mut self, tokens: [u64; 3]) {
        self.calls += 1;
        self.input += tokens[0];
        self.output += tokens[1];
        self.cache_read += tokens[2];
    }

    fn merge(&mut self, other: Self) {
        self.calls += other.calls;
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
    }
}

fn line_tokens(value: &Value) -> Option<[u64; 3]> {
    value.get("type")?.as_str()?;
    value.get("created_at")?.as_str()?;
    if !TOKEN_FIELDS.iter().any(|field| value.get(field).is_some()) {
        return None;
    }
    let mut tokens = [0u64; 3];
    for (slot, field) in tokens.iter_mut().zip(TOKEN_FIELDS) {
        match value.get(field) {
            None | Some(Value::Null) => {}
            Some(found) => *slot = found.as_u64()?,
        }
    }
    Some(tokens)
}

fn straight_sum(folders: &[PathBuf]) -> BTreeMap<String, Tally> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut by_conversation: BTreeMap<String, Tally> = BTreeMap::new();
    for folder in folders {
        for transcript in find_transcripts(folder) {
            let Ok(text) = std::fs::read_to_string(&transcript.path) else {
                continue;
            };
            for line in text.lines() {
                let Ok(value) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let Some(tokens) = line_tokens(&value) else {
                    continue;
                };
                let step = value
                    .get("step_index")
                    .and_then(Value::as_u64)
                    .map_or_else(|| "-".to_string(), |s| s.to_string());
                let created = value
                    .get("created_at")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let key = format!(
                    "{}:{step}:{created}:{}:{}:{}",
                    transcript.conversation_id, tokens[0], tokens[1], tokens[2]
                );
                if seen.insert(key) {
                    by_conversation
                        .entry(transcript.conversation_id.clone())
                        .or_default()
                        .add(tokens);
                }
            }
        }
    }
    by_conversation
}

fn indexed(index: &Index) -> BTreeMap<String, Tally> {
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT message_id, input_tokens, output_tokens, cache_read_tokens
             FROM request_journal WHERE message_id LIKE 'antigravity:%';",
        )
        .expect("preparing journal query");
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                [r.get::<_, u64>(1)?, r.get(2)?, r.get(3)?],
            ))
        })
        .expect("reading journal");
    let mut by_conversation: BTreeMap<String, Tally> = BTreeMap::new();
    for (message_id, tokens) in rows.flatten() {
        let conversation = message_id.split(':').nth(1).unwrap_or("-").to_string();
        by_conversation.entry(conversation).or_default().add(tokens);
    }
    by_conversation
}

fn scalar(index: &Index, sql: &str) -> u64 {
    index
        .conn()
        .query_row(sql, [AGENT], |r| r.get::<_, Option<u64>>(0))
        .expect("running count query")
        .unwrap_or(0)
}

fn print_models(index: &Index) {
    let table = PriceTable::embedded();
    let mut stmt = index
        .conn()
        .prepare(
            "SELECT model, SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens)
             FROM turn_aggregates WHERE agent = ?1 GROUP BY model ORDER BY model;",
        )
        .expect("preparing model query");
    let rows = stmt
        .query_map([AGENT], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u64>(1)?,
                r.get::<_, u64>(2)?,
                r.get::<_, u64>(3)?,
            ))
        })
        .expect("reading models");
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let mut unknown_cost_tokens = 0u64;
    println!("  Tokens per model:");
    for (model, input, output, cache_read) in rows.flatten() {
        let priced = table.find_pricing(&model, &today).is_some();
        if !priced {
            unknown_cost_tokens += input + output + cache_read;
        }
        println!(
            "    {model:<30} input: {input:>10} | output: {output:>10} | cache_read: {cache_read:>11} | {}",
            if priced { "priced" } else { "Cost unknown" }
        );
    }
    println!("  Tokens with Cost unknown: {unknown_cost_tokens}");
}

fn print_health(index: &Index) {
    let health = index.get_summary().expect("getting index summary").health;
    println!("  Format Health:");
    for h in health.iter().filter(|h| h.agent == AGENT) {
        println!(
            "    Version: {:<12} | Sessions with Turns: {:>4} | without Usage: {} | Malformed lines: {} | {}",
            h.version,
            h.sessions_with_turns,
            h.sessions_without_usage,
            h.malformed_lines,
            if h.may_have_changed() {
                "FLAGGED"
            } else {
                "ok"
            }
        );
    }
}

pub fn check(index: &Index, read: &[PathBuf]) -> usize {
    let folders: Vec<PathBuf> = read
        .iter()
        .filter(|folder| FolderAgent::detect(folder) == FolderAgent::Antigravity)
        .cloned()
        .collect();
    if folders.is_empty() {
        println!("Agent: Antigravity (no data folder read)");
        return 0;
    }
    let expected = straight_sum(&folders);
    let actual = indexed(index);

    println!("Agent: Antigravity");
    println!(
        "  Sessions: {}",
        scalar(
            index,
            "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE agent = ?1;"
        )
    );
    println!(
        "  Turns:    {}",
        scalar(
            index,
            "SELECT COUNT(DISTINCT turn_id) FROM turn_aggregates
             WHERE agent = ?1 AND turn_id NOT LIKE '%:background:%';"
        )
    );
    print_models(index);
    print_health(index);

    let mut mismatches = 0usize;
    let conversations: HashSet<&String> = expected.keys().chain(actual.keys()).collect();
    let mut sorted: Vec<&&String> = conversations.iter().collect();
    sorted.sort();
    for conversation in sorted {
        let want = expected.get(*conversation).copied().unwrap_or_default();
        let got = actual.get(*conversation).copied().unwrap_or_default();
        if want != got {
            mismatches += 1;
            println!("  MISMATCH {conversation}: transcripts {want:?} | index {got:?}");
        }
    }
    let mut want_total = Tally::default();
    for tally in expected.values() {
        want_total.merge(*tally);
    }
    let mut got_total = Tally::default();
    for tally in actual.values() {
        got_total.merge(*tally);
    }
    let aggregated = [
        scalar(
            index,
            "SELECT SUM(input_tokens) FROM turn_aggregates WHERE agent = ?1;",
        ),
        scalar(
            index,
            "SELECT SUM(output_tokens) FROM turn_aggregates WHERE agent = ?1;",
        ),
        scalar(
            index,
            "SELECT SUM(cache_read_tokens) FROM turn_aggregates WHERE agent = ?1;",
        ),
    ];
    let journal = [got_total.input, got_total.output, got_total.cache_read];
    if aggregated != journal {
        mismatches += 1;
        println!("  MISMATCH aggregates {aggregated:?} | journal {journal:?}");
    }
    println!(
        "  Model calls: transcripts {} | index {}",
        want_total.calls, got_total.calls
    );
    println!(
        "  Tokens (input / output / cache read): transcripts {} / {} / {} | index {} / {} / {}",
        want_total.input,
        want_total.output,
        want_total.cache_read,
        got_total.input,
        got_total.output,
        got_total.cache_read
    );
    println!("  Conversations compared: {}", expected.len());
    println!("  Mismatches: {mismatches}");
    mismatches
}
