#![allow(clippy::cast_precision_loss)]

use std::collections::BTreeMap;

use fakelog::answer::{Answer, Tokens};
use fakelog::shape::MIB;
use fakelog::{ANSWER_FILE, Config, data_folders, generate};
use lumeter::index::Index;
use lumeter::ingest::{SCAN_CHUNK_BYTES, ingest_folders_with_fs};
use lumeter::project::OsFileSystem;

const END_MS: i64 = 1_797_508_800_000;

fn tokens_by_model(index: &Index, agent: &str, background: bool) -> BTreeMap<String, Tokens> {
    let filter = if background { "LIKE" } else { "NOT LIKE" };
    let sql = format!(
        "SELECT model, SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                SUM(cache_creation_5m), SUM(cache_creation_1h)
         FROM turn_aggregates WHERE agent = ?1 AND turn_id {filter} '%:background:%'
         GROUP BY model;"
    );
    let mut stmt = index.conn().prepare(&sql).unwrap();
    stmt.query_map([agent], |r| {
        Ok((
            r.get::<_, String>(0)?,
            Tokens {
                input: r.get(1)?,
                output: r.get(2)?,
                cache_read: r.get(3)?,
                cache_creation_5m: r.get(4)?,
                cache_creation_1h: r.get(5)?,
            },
        ))
    })
    .unwrap()
    .map(Result::unwrap)
    .collect()
}

fn count(index: &Index, sql: &str, agent: &str) -> u64 {
    index.conn().query_row(sql, [agent], |r| r.get(0)).unwrap()
}

#[test]
fn a_scanned_fake_home_reads_back_to_its_answer_file() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let answer = generate(&Config {
        out: home.clone(),
        target_bytes: 4 * MIB,
        seed: 7,
        end_ms: END_MS,
    })
    .unwrap();
    let saved: Answer =
        serde_json::from_str(&std::fs::read_to_string(home.join(ANSWER_FILE)).unwrap()).unwrap();
    assert_eq!(saved, answer);

    let mut index = Index::open(&temp.path().join("index.db")).unwrap();
    let report = ingest_folders_with_fs(
        &mut index,
        &data_folders(&home),
        &OsFileSystem,
        SCAN_CHUNK_BYTES,
    )
    .unwrap();
    assert_eq!(report.token_mismatches_count, 0);

    assert_eq!(
        answer.agents.keys().collect::<Vec<_>>(),
        ["Antigravity", "Claude Code", "Codex CLI"]
    );
    for (agent, expected) in &answer.agents {
        let sessions = count(
            &index,
            "SELECT COUNT(DISTINCT session_id) FROM turn_aggregates WHERE agent = ?1;",
            agent,
        );
        let turns = count(
            &index,
            "SELECT COUNT(DISTINCT turn_id) FROM turn_aggregates
             WHERE agent = ?1 AND turn_id NOT LIKE '%:background:%';",
            agent,
        );
        assert_eq!(
            (sessions, turns),
            (expected.sessions, expected.turns),
            "{agent}"
        );
        assert_eq!(
            tokens_by_model(&index, agent, false),
            expected.models,
            "{agent}"
        );
        assert_eq!(
            tokens_by_model(&index, agent, true),
            expected.background,
            "{agent}"
        );
    }
    let requests: u64 = answer.agents.values().map(|a| a.requests).sum();
    assert_eq!(index.get_summary().unwrap().requests_count as u64, requests);

    let claude = answer.bytes.claude_main + answer.bytes.claude_subagent;
    let subagent_share = answer.bytes.claude_subagent as f64 / claude as f64;
    assert!((0.7..0.86).contains(&subagent_share), "{subagent_share}");
}
