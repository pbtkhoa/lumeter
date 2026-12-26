use std::path::Path;

use fakelog::shape::MIB;
use fakelog::{Config, data_folders, generate};
use lumeter::index::Index;
use lumeter::ingest::{SCAN_CHUNK_BYTES, ingest_folders_with_fs};
use lumeter::otel::parse_otlp_logs_json;
use lumeter::project::OsFileSystem;
use lumeter::source::claude::live::scan_running_claude_sessions;
use lumeter::source::process::OsPidChecker;
use replay::{CLAUDE_SESSIONS, Options, Replay};

const END_MS: i64 = 1_797_508_800_000;

fn count(index: &Index, sql: &str, agent: &str) -> u64 {
    index.conn().query_row(sql, [agent], |r| r.get(0)).unwrap()
}

fn claude_text(home: &Path) -> String {
    let mut text = String::new();
    let mut dirs = vec![home.join(".claude").join("projects")];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else {
                text.push_str(&std::fs::read_to_string(path).unwrap());
            }
        }
    }
    text
}

#[test]
fn a_replay_tick_on_a_fake_home_is_read_and_its_sessions_are_live() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("home");
    let mut expected = generate(&Config {
        out: home.clone(),
        target_bytes: MIB,
        seed: 3,
        end_ms: END_MS,
    })
    .unwrap()
    .agents;

    let mut replay = Replay::start(
        &Options {
            home: home.clone(),
            seed: 5,
            tick_seconds: 5,
            otel: true,
        },
        END_MS,
    )
    .unwrap();
    replay.tick(END_MS + 5_000).unwrap();
    let batch = replay.tick(END_MS + 10_000).unwrap().otel_batch.unwrap();
    for (agent, totals) in replay.totals() {
        expected.get_mut(agent).unwrap().add(totals);
    }

    let mut index = Index::open(&temp.path().join("index.db")).unwrap();
    ingest_folders_with_fs(
        &mut index,
        &data_folders(&home),
        &OsFileSystem,
        SCAN_CHUNK_BYTES,
    )
    .unwrap();
    for (agent, totals) in &expected {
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
        let output = count(
            &index,
            "SELECT SUM(output_tokens) FROM turn_aggregates
             WHERE agent = ?1 AND turn_id NOT LIKE '%:background:%';",
            agent,
        );
        let expected_output: u64 = totals.models.values().map(|t| t.output).sum();
        assert_eq!(
            (sessions, turns, output),
            (totals.sessions, totals.turns, expected_output),
            "{agent}"
        );
    }

    let live = scan_running_claude_sessions(&[home.join(".claude")], &OsPidChecker);
    assert_eq!(live.len(), CLAUDE_SESSIONS);

    let requests = parse_otlp_logs_json(batch.as_bytes()).unwrap();
    assert_eq!(requests.len(), 2 * CLAUDE_SESSIONS);
    let text = claude_text(&home);
    for request in &requests {
        let id = request.request_id.as_deref().unwrap();
        assert!(text.contains(&format!("\"requestId\":\"{id}\"")), "{id}");
    }
    assert_eq!(
        requests.iter().filter(|r| r.is_subagent).count(),
        CLAUDE_SESSIONS
    );

    replay.stop().unwrap();
    let after = scan_running_claude_sessions(&[home.join(".claude")], &OsPidChecker);
    assert_eq!(after.len(), 0);
}
