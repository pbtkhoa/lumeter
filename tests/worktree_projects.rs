use chrono::{TimeZone, Utc};
use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use lumeter::price::PriceTable;
use lumeter::query::{
    Filter, HeavyQuery, HeavySnapshot, HeavySort, HeavyTab, PeriodSelection, query_heavy_snapshot,
};
use std::fs::{create_dir_all, write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const MODEL: &str = "claude-sonnet-5-5";
const TS: &str = "2026-11-24T12:00:00.000Z";

struct FakeHome {
    temp: TempDir,
}

impl FakeHome {
    fn new() -> Self {
        let home = Self {
            temp: TempDir::new().expect("temp home"),
        };
        create_dir_all(home.repo().join(".git")).expect("main repo .git");
        home
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn repo(&self) -> PathBuf {
        self.root().join("work").join("shop")
    }

    fn claude_dir(&self) -> PathBuf {
        self.root().join(".claude")
    }

    fn session_dir(&self) -> PathBuf {
        self.claude_dir().join("projects").join("shop")
    }

    fn add_worktree(&self, name: &str) -> String {
        let git_admin = self.repo().join(".git").join("worktrees").join(name);
        create_dir_all(&git_admin).expect("worktree admin dir");
        write(git_admin.join("commondir"), "../..\n").expect("commondir");

        let worktree = self.repo().join(".claude").join("worktrees").join(name);
        create_dir_all(&worktree).expect("worktree dir");
        write(
            worktree.join(".git"),
            format!("gitdir: {}\n", git_admin.display()),
        )
        .expect("worktree .git file");
        worktree.to_string_lossy().into_owned()
    }

    fn add_other_repo(&self) -> String {
        let other = self.root().join("work").join("tools");
        create_dir_all(other.join(".git")).expect("other repo .git");
        other.to_string_lossy().into_owned()
    }

    fn write_session(&self, session_id: &str, lines: &[String]) {
        create_dir_all(self.session_dir()).expect("session dir");
        write(
            self.session_dir().join(format!("{session_id}.jsonl")),
            lines.concat(),
        )
        .expect("session log");
    }

    fn write_subagent(&self, session_id: &str, agent_id: &str, lines: &[String]) {
        let dir = self.session_dir().join(session_id).join("subagents");
        create_dir_all(&dir).expect("subagent dir");
        write(dir.join(format!("agent-{agent_id}.jsonl")), lines.concat()).expect("subagent log");
    }

    fn heavy_projects(&self) -> HeavySnapshot {
        let mut index = Index::open(&self.root().join("index.db")).expect("open index");
        ingest_claude_folder(&mut index, &self.claude_dir()).expect("ingest");
        let query = HeavyQuery {
            tab: HeavyTab::Projects,
            period: PeriodSelection::Custom {
                start_date: "2026-11-23".to_string(),
                end_date: "2026-11-25".to_string(),
            },
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: None,
        };
        let now = Utc
            .with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
            .single()
            .expect("fixed now");
        query_heavy_snapshot(index.conn(), PriceTable::embedded(), &query, now).expect("heavy")
    }
}

fn user_line(prompt_id: &str, cwd: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{TS}\",\"promptId\":\"{prompt_id}\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"fix the cart\"}}}}\n"
    )
}

fn subagent_user_line(prompt_id: &str, cwd: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"isSidechain\":true,\"timestamp\":\"{TS}\",\"promptId\":\"{prompt_id}\",\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"look around\"}}}}\n"
    )
}

fn assistant_line(msg_id: &str, cwd: &str, is_subagent: bool) -> String {
    let sidechain = if is_subagent {
        ",\"isSidechain\":true"
    } else {
        ""
    };
    format!(
        "{{\"type\":\"assistant\"{sidechain},\"timestamp\":\"{TS}\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"{msg_id}\",\"model\":\"{MODEL}\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":100,\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
    )
}

fn project_titles(snapshot: &HeavySnapshot) -> Vec<&str> {
    snapshot.rows.iter().map(|r| r.title.as_str()).collect()
}

fn project_choices(snapshot: &HeavySnapshot) -> Vec<&str> {
    snapshot
        .choices
        .projects
        .iter()
        .map(|p| p.name.as_str())
        .collect()
}

fn home_with_subagent_in_worktree() -> FakeHome {
    let home = FakeHome::new();
    let repo = home.repo().to_string_lossy().into_owned();
    let worktree = home.add_worktree("agent-a1b2c3");
    home.write_session(
        "sess-1",
        &[user_line("p-0", &repo), assistant_line("m-1", &repo, false)],
    );
    home.write_subagent(
        "sess-1",
        "a1b2c3",
        &[
            subagent_user_line("p-0", &worktree),
            assistant_line("m-2", &worktree, true),
        ],
    );
    home
}

#[test]
fn subagent_in_worktree_counts_under_main_project_on_heavy() {
    let home = home_with_subagent_in_worktree();
    assert_eq!(project_titles(&home.heavy_projects()), ["shop"]);
}

#[test]
fn subagent_in_worktree_counts_under_main_project_in_filter_choices() {
    let home = home_with_subagent_in_worktree();
    assert_eq!(project_choices(&home.heavy_projects()), ["shop"]);
}

#[test]
fn subagent_without_turn_in_worktree_counts_under_main_project() {
    let home = FakeHome::new();
    let repo = home.repo().to_string_lossy().into_owned();
    let worktree = home.add_worktree("agent-d4e5f6");
    home.write_session(
        "sess-2",
        &[user_line("p-0", &repo), assistant_line("m-1", &repo, false)],
    );
    home.write_subagent(
        "sess-2",
        "d4e5f6",
        &[assistant_line("m-2", &worktree, true)],
    );

    assert_eq!(project_choices(&home.heavy_projects()), ["shop"]);
}

#[test]
fn session_run_inside_worktree_counts_under_main_project() {
    let home = FakeHome::new();
    let worktree = home.add_worktree("feature-cart");
    home.write_session(
        "sess-3",
        &[
            user_line("p-0", &worktree),
            assistant_line("m-1", &worktree, false),
        ],
    );

    assert_eq!(project_choices(&home.heavy_projects()), ["shop"]);
}

#[test]
fn subagent_in_another_repo_counts_under_its_turn_project() {
    let home = FakeHome::new();
    let repo = home.repo().to_string_lossy().into_owned();
    let other = home.add_other_repo();
    home.write_session(
        "sess-4",
        &[user_line("p-0", &repo), assistant_line("m-1", &repo, false)],
    );
    home.write_subagent(
        "sess-4",
        "0a0b0c",
        &[
            subagent_user_line("p-0", &other),
            assistant_line("m-2", &other, true),
        ],
    );

    assert_eq!(project_choices(&home.heavy_projects()), ["shop"]);
}
