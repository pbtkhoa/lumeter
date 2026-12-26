#![allow(
    clippy::struct_field_names,
    clippy::too_many_arguments,
    clippy::similar_names
)]

use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use std::fs::{File, OpenOptions, create_dir_all};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

struct FakeClaudeEnv {
    #[allow(dead_code)]
    temp_dir: TempDir,
    claude_dir: PathBuf,
    projects_dir: PathBuf,
}

impl FakeClaudeEnv {
    fn new() -> Self {
        let temp_dir = tempfile::tempdir().unwrap();
        let claude_dir = temp_dir.path().join(".claude");
        let projects_dir = claude_dir.join("projects").join("sample-project");
        create_dir_all(&projects_dir).unwrap();
        Self {
            temp_dir,
            claude_dir,
            projects_dir,
        }
    }

    fn claude_dir(&self) -> &Path {
        &self.claude_dir
    }

    fn create_session_file(&self, session_id: &str) -> PathBuf {
        self.projects_dir.join(format!("{session_id}.jsonl"))
    }

    fn create_subagent_file(&self, session_id: &str, agent_id: &str) -> PathBuf {
        let sub_dir = self.projects_dir.join(session_id).join("subagents");
        create_dir_all(&sub_dir).unwrap();
        sub_dir.join(format!("agent-{agent_id}.jsonl"))
    }
}

fn user_line(prompt_index: u64, prompt_id: &str, text: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":{prompt_index},\"turnIndex\":0}},\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn subagent_user_line(prompt_id: &str, text: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"isSidechain\":true,\"timestamp\":\"{ts}\",\"promptId\":\"{prompt_id}\",\"message\":{{\"content\":\"{text}\"}}}}\n"
    )
}

fn assistant_line(
    msg_id: &str,
    model: &str,
    in_tok: u64,
    out_tok: u64,
    cr_tok: u64,
    c5m_tok: u64,
    c1h_tok: u64,
    ts: &str,
    is_sub: bool,
) -> String {
    let sidechain = if is_sub { ",\"isSidechain\":true" } else { "" };
    format!(
        "{{\"type\":\"assistant\"{sidechain},\"timestamp\":\"{ts}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{model}\",\"usage\":{{\"input_tokens\":{in_tok},\"output_tokens\":{out_tok},\"cache_read_input_tokens\":{cr_tok},\"cache_creation\":{{\"ephemeral_5m_input_tokens\":{c5m_tok},\"ephemeral_1h_input_tokens\":{c1h_tok}}}}}}}}}\n"
    )
}

fn cost_state_single(
    model: &str,
    in_tok: u64,
    out_tok: u64,
    cr_tok: u64,
    c5m_tok: u64,
    c1h_tok: u64,
    cost_usd: f64,
) -> String {
    format!(
        "{{\"type\":\"cost-state\",\"totalCostUSD\":{cost_usd},\"modelUsage\":{{\"{model}\":{{\"inputTokens\":{in_tok},\"outputTokens\":{out_tok},\"cacheReadInputTokens\":{cr_tok},\"cacheCreationEphemeral5mInputTokens\":{c5m_tok},\"cacheCreationEphemeral1hInputTokens\":{c1h_tok},\"costUSD\":{cost_usd}}}}}}}\n"
    )
}

#[test]
fn turn_split_and_subagent_join() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-1");
    let subagent_path = env.create_subagent_file("sess-1", "sub-1");

    let mut sf = File::create(&session_path).unwrap();
    write!(
        sf,
        "{}{}{}{}",
        user_line(0, "p-0", "first prompt", "2026-11-24T10:00:00.000Z"),
        assistant_line(
            "m-1",
            "claude-opus-5-5",
            100,
            50,
            20,
            10,
            0,
            "2026-11-24T10:01:00.000Z",
            false
        ),
        user_line(1, "p-1", "second prompt", "2026-11-24T10:05:00.000Z"),
        assistant_line(
            "m-2",
            "claude-opus-5-5",
            200,
            80,
            40,
            20,
            0,
            "2026-11-24T10:06:00.000Z",
            false
        )
    )
    .unwrap();

    let mut subf = File::create(&subagent_path).unwrap();
    write!(
        subf,
        "{}{}",
        subagent_user_line("p-1", "subagent task", "2026-11-24T10:06:10.000Z"),
        assistant_line(
            "m-sub-1",
            "claude-sonnet-5-5",
            50,
            30,
            0,
            0,
            0,
            "2026-11-24T10:06:20.000Z",
            true
        )
    )
    .unwrap();

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.sessions_count, 1);
    assert_eq!(summary.turns_count, 2);
    assert_eq!(summary.requests_count, 3);

    let opus = summary
        .models
        .iter()
        .find(|m| m.model == "claude-opus-5-5")
        .unwrap();
    assert_eq!(opus.input_tokens, 300);
    assert_eq!(opus.output_tokens, 130);

    let sonnet = summary
        .models
        .iter()
        .find(|m| m.model == "claude-sonnet-5-5")
        .unwrap();
    assert_eq!(sonnet.input_tokens, 50);
    assert_eq!(sonnet.output_tokens, 30);
}

#[test]
fn dedupe_keeping_largest_output_and_synthetic() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-dedupe");

    let mut f = File::create(&session_path).unwrap();
    write!(
        f,
        "{}{}{}{}",
        user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z"),
        assistant_line(
            "m-dup",
            "claude-opus-5-5",
            100,
            40,
            0,
            0,
            0,
            "2026-11-24T10:01:00.000Z",
            false
        ),
        assistant_line(
            "m-dup",
            "claude-opus-5-5",
            100,
            95,
            0,
            0,
            0,
            "2026-11-24T10:01:05.000Z",
            false
        ),
        assistant_line(
            "m-synth",
            "<synthetic>",
            100,
            50,
            0,
            0,
            0,
            "2026-11-24T10:01:10.000Z",
            false
        )
    )
    .unwrap();

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.requests_count, 1);
    assert_eq!(summary.models.len(), 1);
    assert_eq!(summary.models[0].model, "claude-opus-5-5");
    assert_eq!(summary.models[0].output_tokens, 95);
}

#[test]
fn half_written_last_line() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-partial");

    let line1 = user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z");
    let line2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        40,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let half_line = "{\"type\":\"assistant\",\"message\":{\"id\":\"m-2\",\"model\":\"claude-";

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{line1}{line2}{half_line}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let summary1 = index.get_summary().unwrap();
    assert_eq!(summary1.requests_count, 1);
    assert_eq!(summary1.models[0].output_tokens, 40);

    {
        let mut f = OpenOptions::new().append(true).open(&session_path).unwrap();
        let remaining = "opus-5-5\",\"usage\":{\"input_tokens\":80,\"output_tokens\":60}}}\n";
        write!(f, "{remaining}").unwrap();
    }

    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let summary2 = index.get_summary().unwrap();
    assert_eq!(summary2.requests_count, 2);
    assert_eq!(summary2.models[0].output_tokens, 100);
}

#[test]
fn incremental_append_equals_one_full_read() {
    let env1 = FakeClaudeEnv::new();
    let session_path1 = env1.create_session_file("sess-inc");

    let line1 = user_line(0, "p-0", "prompt1", "2026-11-24T10:00:00.000Z");
    let line2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        30,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let line3 = user_line(1, "p-1", "prompt2", "2026-11-24T10:05:00.000Z");
    let line4 = assistant_line(
        "m-2",
        "claude-opus-5-5",
        150,
        70,
        0,
        0,
        0,
        "2026-11-24T10:06:00.000Z",
        false,
    );

    let mut index1 = Index::open_in_memory().unwrap();
    {
        let mut f = File::create(&session_path1).unwrap();
        write!(f, "{line1}{line2}").unwrap();
    }
    ingest_claude_folder(&mut index1, env1.claude_dir()).unwrap();

    {
        let mut f = OpenOptions::new()
            .append(true)
            .open(&session_path1)
            .unwrap();
        write!(f, "{line3}{line4}").unwrap();
    }
    ingest_claude_folder(&mut index1, env1.claude_dir()).unwrap();
    let sum1 = index1.get_summary().unwrap();

    let env2 = FakeClaudeEnv::new();
    let session_path2 = env2.create_session_file("sess-inc");
    {
        let mut f = File::create(&session_path2).unwrap();
        write!(f, "{line1}{line2}{line3}{line4}").unwrap();
    }
    let mut index2 = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index2, env2.claude_dir()).unwrap();
    let sum2 = index2.get_summary().unwrap();

    assert_eq!(sum1.sessions_count, sum2.sessions_count);
    assert_eq!(sum1.turns_count, sum2.turns_count);
    assert_eq!(sum1.requests_count, sum2.requests_count);
    assert_eq!(sum1.models[0].output_tokens, sum2.models[0].output_tokens);
    assert_eq!(sum1.models[0].input_tokens, sum2.models[0].input_tokens);
}

#[test]
fn shrunk_file_is_read_again() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-shrink");

    let line1 = user_line(0, "p-0", "prompt1", "2026-11-24T10:00:00.000Z");
    let line2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        50,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let line3 = user_line(1, "p-1", "prompt2", "2026-11-24T10:05:00.000Z");
    let line4 = assistant_line(
        "m-2",
        "claude-opus-5-5",
        200,
        90,
        0,
        0,
        0,
        "2026-11-24T10:06:00.000Z",
        false,
    );

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{line1}{line2}{line3}{line4}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let sum1 = index.get_summary().unwrap();
    assert_eq!(sum1.requests_count, 2);

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{line1}{line2}").unwrap();
    }

    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();
    let sum2 = index.get_summary().unwrap();
    assert_eq!(sum2.requests_count, 2);
    assert_eq!(sum2.models[0].output_tokens, 140);
}

#[test]
fn re_read_never_lowers_a_number() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-no-lower");

    let line1 = user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z");
    let line_high = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        100,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let line_low = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        30,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{line1}{line_high}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let sum1 = index.get_summary().unwrap();
    assert_eq!(sum1.models[0].output_tokens, 100);

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{line1}{line_low}").unwrap();
    }

    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let sum2 = index.get_summary().unwrap();
    assert_eq!(sum2.models[0].output_tokens, 100);
}

#[test]
fn session_with_compaction_gap() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-compact");

    let l1 = user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z");
    let l2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        50,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let l3 = "{\"type\":\"cost-state\",\"totalCostUSD\":1.0,\"modelUsage\":{\"claude-opus-5-5\":{\"inputTokens\":100,\"outputTokens\":50,\"costUSD\":0.5},\"claude-haiku-5-5\":{\"inputTokens\":500,\"outputTokens\":200,\"costUSD\":0.5}}}\n".to_string();

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{l1}{l2}{l3}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    let report = ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    assert_eq!(report.finished_sessions_count, 1);
    assert_eq!(report.token_mismatches_count, 0);

    let sum = index.get_summary().unwrap();
    assert_eq!(sum.turns_count, 1);
    assert_eq!(sum.models.len(), 2);

    let haiku = sum
        .models
        .iter()
        .find(|m| m.model == "claude-haiku-5-5")
        .unwrap();
    assert_eq!(haiku.input_tokens, 500);
    assert_eq!(haiku.output_tokens, 200);

    let opus = sum
        .models
        .iter()
        .find(|m| m.model == "claude-opus-5-5")
        .unwrap();
    assert_eq!(opus.input_tokens, 100);
    assert_eq!(opus.output_tokens, 50);
}

#[test]
fn negative_difference_clipped_to_zero() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-neg");

    let l1 = user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z");
    let l2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        200,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let l3 = cost_state_single("claude-opus-5-5", 100, 150, 0, 0, 0, 1.0);

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{l1}{l2}{l3}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    let report = ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    assert_eq!(report.finished_sessions_count, 1);

    let sum = index.get_summary().unwrap();
    assert_eq!(sum.models[0].output_tokens, 200);
}

#[test]
fn resumed_session_increments_background_without_double_counting() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-resume");

    let l1 = user_line(0, "p-0", "prompt1", "2026-11-24T10:00:00.000Z");
    let l2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        50,
        100,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let l3 = cost_state_single("claude-opus-5-5", 80, 150, 0, 0, 0, 1.0);

    let l4 = user_line(1, "p-1", "prompt2", "2026-11-24T10:10:00.000Z");
    let l5 = assistant_line(
        "m-2",
        "claude-opus-5-5",
        40,
        80,
        0,
        0,
        0,
        "2026-11-24T10:11:00.000Z",
        false,
    );
    let l6 = cost_state_single("claude-opus-5-5", 150, 260, 0, 0, 0, 2.0);

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{l1}{l2}{l3}{l4}{l5}{l6}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    let report = ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    assert_eq!(report.finished_sessions_count, 1);
    assert_eq!(report.token_mismatches_count, 0);

    let sum = index.get_summary().unwrap();
    assert_eq!(sum.turns_count, 2);
    assert_eq!(sum.models[0].input_tokens, 150);
    assert_eq!(sum.models[0].output_tokens, 260);
}

#[test]
fn running_session_uses_only_message_lines() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-running");

    let l1 = user_line(0, "p-0", "prompt", "2026-11-24T10:00:00.000Z");
    let l2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        50,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{l1}{l2}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    let report = ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    assert_eq!(report.finished_sessions_count, 0);
    assert_eq!(report.token_mismatches_count, 0);

    let sum = index.get_summary().unwrap();
    assert_eq!(sum.turns_count, 1);
    assert_eq!(sum.models[0].input_tokens, 100);
    assert_eq!(sum.models[0].output_tokens, 50);

    let bg_rows: usize = index
        .conn()
        .query_row(
            "SELECT COUNT(*) FROM turn_aggregates WHERE turn_id LIKE '%:background:%';",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(bg_rows, 0);
}

#[test]
fn seam_test_reader_stores_clean_prompt_line() {
    let env = FakeClaudeEnv::new();
    let session_path = env.create_session_file("sess-clean-prompt");

    let dirty_text = "prompt\\twith\u{202E}bidi\\t\u{1F469}\u{200D}\u{1F4BB}coder\\nsecond line";
    let l1 = user_line(0, "p-0", dirty_text, "2026-11-24T10:00:00.000Z");
    let l2 = assistant_line(
        "m-1",
        "claude-opus-5-5",
        100,
        50,
        0,
        0,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );

    {
        let mut f = File::create(&session_path).unwrap();
        write!(f, "{l1}{l2}").unwrap();
    }

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let stored_prompt: String = index
        .conn()
        .query_row(
            "SELECT prompt_line FROM turn_aggregates WHERE session_id = 'sess-clean-prompt' LIMIT 1;",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert_eq!(
        stored_prompt,
        "prompt withbidi \u{1F469}\u{200D}\u{1F4BB}coder"
    );
}

#[test]
fn fields_the_reader_does_not_use_cannot_cost_a_request() {
    let env = FakeClaudeEnv::new();
    let line = assistant_line(
        "m-cut",
        "claude-opus-5-5",
        100,
        50,
        20,
        10,
        0,
        "2026-11-24T10:01:00.000Z",
        false,
    );
    let half_an_emoji = line.replacen(
        "{\"type\"",
        "{\"output\":[{\"text\":\"cut \\ud83d\"}],\"type\"",
        1,
    );
    assert_ne!(line, half_an_emoji);
    std::fs::write(
        env.create_session_file("sess-cut"),
        format!(
            "{}{half_an_emoji}{}",
            user_line(0, "p-0", "look", "2026-11-24T10:00:00.000Z"),
            "{\"type\":\"user\",\"output\":[1,2}\n"
        ),
    )
    .unwrap();

    let mut index = Index::open_in_memory().unwrap();
    ingest_claude_folder(&mut index, env.claude_dir()).unwrap();

    let summary = index.get_summary().unwrap();
    assert_eq!(summary.requests_count, 1);
    assert_eq!(summary.models[0].output_tokens, 50);
    assert_eq!(summary.error_count, 1);
}
