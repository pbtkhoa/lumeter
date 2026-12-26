use chrono::{TimeZone, Utc};
use lumeter::index::Index;
use lumeter::ingest::ingest_claude_folder;
use lumeter::price::PriceTable;
use lumeter::query::{
    DetailQuery, DetailSnapshot, DetailTarget, Filter, HIDDEN_PROMPT, HeavyQuery, HeavySnapshot,
    HeavySort, HeavyTab, PeriodSelection, ProjectLabels, PromptSearch, label_for_ordinal,
    query_detail_snapshot, query_heavy_snapshot,
};
use lumeter::settings::{SETTINGS_FILE, Settings, SettingsFile, WindowSize, unreadable_path};
use lumeter::source::process::MockPidChecker;
use std::fs::{create_dir_all, read_to_string, write};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

const MODEL: &str = "claude-sonnet-5-5";

struct FakeHome {
    temp: TempDir,
    index: Index,
}

impl FakeHome {
    fn new() -> Self {
        let temp = TempDir::new().expect("temp home");
        let index = Index::open(&temp.path().join("index.db")).expect("open index");
        Self { temp, index }
    }

    fn root(&self) -> &Path {
        self.temp.path()
    }

    fn claude_dir(&self) -> PathBuf {
        self.root().join(".claude")
    }

    fn add_session(&mut self, repo: &str, session_id: &str, prompt: &str, ts: &str) {
        let repo_dir = self.root().join("work").join(repo);
        create_dir_all(repo_dir.join(".git")).expect("repo .git");
        let cwd = repo_dir.to_string_lossy().into_owned();
        let session_dir = self.claude_dir().join("projects").join(repo);
        create_dir_all(&session_dir).expect("session dir");
        write(
            session_dir.join(format!("{session_id}.jsonl")),
            [
                user_line(session_id, prompt, &cwd, ts),
                assistant_line(session_id, &cwd, ts),
            ]
            .concat(),
        )
        .expect("session log");
        let claude_dir = self.claude_dir();
        ingest_claude_folder(&mut self.index, &claude_dir).expect("ingest");
    }

    fn forget_project(&self, repo: &str) {
        let root = self.root().join("work").join(repo);
        self.index
            .conn()
            .execute(
                "DELETE FROM turn_aggregates WHERE project_root = ?1;",
                [root.to_string_lossy()],
            )
            .expect("delete project rows");
    }

    fn labels(&self) -> ProjectLabels {
        ProjectLabels::load(self.index.conn()).expect("labels")
    }

    fn heavy(&self, tab: HeavyTab, search: Option<&str>) -> HeavySnapshot {
        let query = HeavyQuery {
            tab,
            period: november(),
            sort: HeavySort::Cost,
            limit: 50,
            filter: Filter::default(),
            search: search.and_then(PromptSearch::new),
        };
        query_heavy_snapshot(self.index.conn(), PriceTable::embedded(), &query, now())
            .expect("heavy")
    }

    fn hidden_heavy(&self, tab: HeavyTab, search: Option<&str>) -> HeavySnapshot {
        let mut snapshot = self.heavy(tab, search);
        snapshot.hide(&self.labels());
        snapshot
    }

    fn hidden_session_detail(&self, session_id: &str) -> DetailSnapshot {
        let query = DetailQuery {
            target: DetailTarget::Session {
                session_id: session_id.to_string(),
            },
            period: Some(november()),
            filter: Filter::default(),
        };
        let mut snapshot = query_detail_snapshot(
            self.index.conn(),
            PriceTable::embedded(),
            &query,
            &[self.claude_dir()],
            &MockPidChecker::new(),
            &now(),
        )
        .expect("detail")
        .expect("session found");
        snapshot.hide(&self.labels());
        snapshot
    }
}

fn november() -> PeriodSelection {
    PeriodSelection::Custom {
        start_date: "2026-11-01".to_string(),
        end_date: "2026-11-27".to_string(),
    }
}

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
        .single()
        .expect("fixed now")
}

fn user_line(session_id: &str, prompt: &str, cwd: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"user\",\"timestamp\":\"{ts}\",\"promptId\":\"{session_id}-p0\",\"turnPosition\":{{\"promptIndex\":0,\"turnIndex\":0}},\"cwd\":\"{cwd}\",\"message\":{{\"content\":\"{prompt}\"}}}}\n"
    )
}

fn assistant_line(session_id: &str, cwd: &str, ts: &str) -> String {
    format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"{ts}\",\"cwd\":\"{cwd}\",\"message\":{{\"id\":\"{session_id}-m1\",\"model\":\"{MODEL}\",\"usage\":{{\"input_tokens\":1000,\"output_tokens\":100,\"cache_read_input_tokens\":0,\"cache_creation\":{{\"ephemeral_5m_input_tokens\":0,\"ephemeral_1h_input_tokens\":0}}}}}}}}\n"
    )
}

fn three_projects() -> FakeHome {
    let mut home = FakeHome::new();
    home.add_session(
        "shop",
        "s-shop",
        "fix the cart total",
        "2026-11-20T10:00:00.000Z",
    );
    home.add_session(
        "tools",
        "s-tools",
        "bump the linter",
        "2026-11-10T10:00:00.000Z",
    );
    home.add_session(
        "notes",
        "s-notes",
        "draft the release note",
        "2026-11-24T10:00:00.000Z",
    );
    home
}

fn titles_by_session(snapshot: &HeavySnapshot) -> Vec<(String, String, String)> {
    let mut rows: Vec<(String, String, String)> = snapshot
        .rows
        .iter()
        .map(|r| (r.id.clone(), r.title.clone(), r.subtitle.clone()))
        .collect();
    rows.sort();
    rows
}

#[test]
fn settings_start_with_hide_off_and_no_file() {
    let dir = TempDir::new().expect("config dir");
    let file = SettingsFile::load(dir.path());
    assert_eq!(file.settings(), &Settings::default());
    assert!(!file.settings().hide);
    assert!(!file.was_unreadable());
    assert!(!dir.path().join(SETTINGS_FILE).exists());
}

#[test]
fn settings_round_trip_through_the_file() {
    let dir = TempDir::new().expect("config dir");
    let mut file = SettingsFile::load(dir.path());
    file.update(|s| {
        s.hide = true;
        s.window = Some(WindowSize {
            width: 1180.0,
            height: 740.0,
        });
    })
    .expect("save");

    let reloaded = SettingsFile::load(dir.path());
    assert_eq!(reloaded.settings(), file.settings());
    assert!(reloaded.settings().hide);
    assert!(!reloaded.was_unreadable());
}

#[cfg(unix)]
#[test]
fn settings_file_is_private_and_leaves_no_temp_file() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new().expect("config dir");
    let mut file = SettingsFile::load(&dir.path().join("Lumeter"));
    file.update(|s| s.hide = true).expect("save");

    let mode = std::fs::metadata(file.path())
        .expect("settings metadata")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    let names: Vec<String> = std::fs::read_dir(dir.path().join("Lumeter"))
        .expect("list config dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, [SETTINGS_FILE]);
}

#[test]
fn corrupt_settings_become_bad_and_the_app_runs_on_defaults() {
    let dir = TempDir::new().expect("config dir");
    let path = dir.path().join(SETTINGS_FILE);
    write(&path, "hide = true\n[window\n").expect("corrupt file");

    let file = SettingsFile::load(dir.path());
    assert_eq!(file.settings(), &Settings::default());
    assert!(file.was_unreadable());
    assert!(!path.exists());
    assert_eq!(
        read_to_string(unreadable_path(&path)).expect("bad file"),
        "hide = true\n[window\n"
    );
}

#[test]
fn wrong_value_type_counts_as_unreadable_and_replaces_an_older_bad_file() {
    let dir = TempDir::new().expect("config dir");
    let path = dir.path().join(SETTINGS_FILE);
    write(unreadable_path(&path), "old").expect("older bad file");
    write(&path, "hide = \"yes\"\n").expect("wrong type");

    let file = SettingsFile::load(dir.path());
    assert!(file.was_unreadable());
    assert!(!file.settings().hide);
    assert_eq!(
        read_to_string(unreadable_path(&path)).expect("bad file"),
        "hide = \"yes\"\n"
    );
}

#[test]
fn unknown_settings_keys_are_ignored() {
    let dir = TempDir::new().expect("config dir");
    write(
        dir.path().join(SETTINGS_FILE),
        "hide = true\nfuture_switch = 3\n",
    )
    .expect("settings with unknown key");

    let file = SettingsFile::load(dir.path());
    assert!(file.settings().hide);
    assert!(!file.was_unreadable());
}

#[test]
fn labels_count_in_letters_past_z() {
    let labels: Vec<String> = [1, 2, 26, 27, 28, 52, 53, 702, 703]
        .into_iter()
        .map(label_for_ordinal)
        .collect();
    assert_eq!(
        labels,
        [
            "Project A",
            "Project B",
            "Project Z",
            "Project AA",
            "Project AB",
            "Project AZ",
            "Project BA",
            "Project ZZ",
            "Project AAA"
        ]
    );
}

#[test]
fn hidden_projects_get_labels_in_the_order_they_land() {
    let home = three_projects();
    let snapshot = home.hidden_heavy(HeavyTab::Projects, None);
    let mut titles: Vec<String> = snapshot.rows.iter().map(|r| r.title.clone()).collect();
    titles.sort();
    assert_eq!(titles, ["Project A", "Project B", "Project C"]);
    let shop = snapshot
        .rows
        .iter()
        .find(|r| r.project_key.ends_with("/work/shop"))
        .expect("shop row");
    assert_eq!(shop.title, "Project A");
    assert_eq!(shop.subtitle, "1 Session · 1 Turn");
    assert!(snapshot.hidden);
}

#[test]
fn hidden_sessions_mask_every_prompt_and_name() {
    let home = three_projects();
    assert_eq!(
        titles_by_session(&home.hidden_heavy(HeavyTab::Sessions, None)),
        [
            (
                "s-notes".to_string(),
                "Project C".to_string(),
                HIDDEN_PROMPT.to_string()
            ),
            (
                "s-shop".to_string(),
                "Project A".to_string(),
                HIDDEN_PROMPT.to_string()
            ),
            (
                "s-tools".to_string(),
                "Project B".to_string(),
                HIDDEN_PROMPT.to_string()
            ),
        ]
    );
}

#[test]
fn hidden_turns_mask_every_prompt() {
    let home = three_projects();
    let snapshot = home.hidden_heavy(HeavyTab::Turns, None);
    assert_eq!(snapshot.rows.len(), 3);
    assert!(snapshot.rows.iter().all(|r| r.subtitle == HIDDEN_PROMPT));
    assert!(
        snapshot
            .rows
            .iter()
            .all(|r| r.title.starts_with("Project "))
    );
}

#[test]
fn shown_snapshots_keep_real_names_and_prompts() {
    let home = three_projects();
    let snapshot = home.heavy(HeavyTab::Sessions, None);
    assert!(!snapshot.hidden);
    assert!(titles_by_session(&snapshot).contains(&(
        "s-shop".to_string(),
        "shop".to_string(),
        "fix the cart total".to_string()
    )));
}

#[test]
fn hidden_search_still_matches_the_real_prompt() {
    let home = three_projects();
    let snapshot = home.hidden_heavy(HeavyTab::Turns, Some("cart"));
    assert_eq!(snapshot.rows.len(), 1);
    assert_eq!(snapshot.rows[0].title, "Project A");
    assert_eq!(snapshot.rows[0].subtitle, HIDDEN_PROMPT);
    assert_eq!(snapshot.search.as_deref(), Some("cart"));
}

#[test]
fn hidden_drawer_uses_the_same_label_and_masks_turn_prompts() {
    let home = three_projects();
    let DetailSnapshot::Session(session) = home.hidden_session_detail("s-tools") else {
        panic!("expected a Session detail");
    };
    assert!(session.summary.hidden);
    assert_eq!(session.summary.project_name, "Project B");
    assert!(
        session
            .turns
            .iter()
            .all(|t| t.prompt_line.as_deref() == Some(HIDDEN_PROMPT))
    );
}

#[test]
fn hidden_filter_lists_labels_in_order_and_matches_real_names() {
    let home = three_projects();
    let choices = home.hidden_heavy(HeavyTab::Projects, None).choices;
    let names: Vec<&str> = choices.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Project A", "Project B", "Project C"]);
    let tools = &choices.projects[1];
    assert!(tools.search_text.contains("tools"));
    assert!(tools.search_text.contains("project b"));
}

#[test]
fn labels_survive_deleted_history_and_older_folders_added_later() {
    let mut home = three_projects();
    home.forget_project("shop");
    home.add_session("docs", "s-docs", "fix a typo", "2026-11-02T10:00:00.000Z");

    let mut rows: Vec<(String, String)> = home
        .hidden_heavy(HeavyTab::Sessions, None)
        .rows
        .into_iter()
        .map(|r| (r.id, r.title))
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            ("s-docs".to_string(), "Project D".to_string()),
            ("s-notes".to_string(), "Project C".to_string()),
            ("s-tools".to_string(), "Project B".to_string()),
        ]
    );
}

#[test]
fn labels_stay_the_same_after_reopening_the_index() {
    let home = three_projects();
    let before = home.labels();
    let reopened = Index::open(&home.root().join("index.db")).expect("reopen index");
    let after = ProjectLabels::load(reopened.conn()).expect("labels");
    assert_eq!(before, after);
}

fn heavy_answer(home: &FakeHome, hide: bool) -> HeavySnapshot {
    use lumeter::query::{QueryRequest, QueryResponse, QuerySlot, spawn_query_thread_with_checker};
    use std::sync::{Arc, mpsc};

    let slot = Arc::new(QuerySlot::new());
    slot.set_hide(hide);
    let (sender, receiver) = mpsc::channel();
    let handle = spawn_query_thread_with_checker(
        home.root().join("index.db"),
        slot.clone(),
        MockPidChecker::new(),
        move |response| {
            let _ = sender.send(response);
        },
    );
    slot.request(QueryRequest::Heavy(HeavyQuery {
        tab: HeavyTab::Sessions,
        period: november(),
        sort: HeavySort::Cost,
        limit: 50,
        filter: Filter::default(),
        search: None,
    }));
    let response = receiver
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("heavy answer");
    slot.stop();
    handle.join().expect("query thread");
    assert_eq!(response.is_hidden(), Some(hide));
    let QueryResponse::Heavy(snapshot) = response else {
        panic!("expected a Heavy answer");
    };
    snapshot
}

#[test]
fn query_thread_hides_answers_while_hide_is_on() {
    let home = three_projects();
    let hidden = heavy_answer(&home, true);
    assert!(hidden.rows.iter().all(|r| r.subtitle == HIDDEN_PROMPT));
    let shown = heavy_answer(&home, false);
    assert!(
        shown
            .rows
            .iter()
            .any(|r| r.subtitle == "fix the cart total")
    );
}

fn answer(
    home: &FakeHome,
    request: lumeter::query::QueryRequest,
    hide: bool,
) -> Option<lumeter::query::QueryResponse> {
    lumeter::query::answer_request(
        home.index.conn(),
        PriceTable::embedded(),
        &MockPidChecker::new(),
        request,
        hide,
        now().with_timezone(&chrono::Local),
    )
}

#[test]
fn one_answer_hides_the_drawer_like_the_pages() {
    use lumeter::query::{QueryRequest, QueryResponse};
    let home = three_projects();
    let request = QueryRequest::Detail {
        query: DetailQuery {
            target: DetailTarget::Session {
                session_id: "s-tools".to_string(),
            },
            period: Some(november()),
            filter: Filter::default(),
        },
        claude_dirs: vec![home.claude_dir()],
    };
    let Some(QueryResponse::Detail(hidden)) = answer(&home, request.clone(), true) else {
        panic!("expected a drawer answer");
    };
    let Some(DetailSnapshot::Session(session)) = hidden.snapshot else {
        panic!("expected a Session detail");
    };
    assert_eq!(session.summary.project_name, "Project B");
    let Some(QueryResponse::Detail(shown)) = answer(&home, request, false) else {
        panic!("expected a drawer answer");
    };
    let Some(DetailSnapshot::Session(session)) = shown.snapshot else {
        panic!("expected a Session detail");
    };
    assert_eq!(session.summary.project_name, "tools");
}

#[test]
fn one_answer_takes_its_clock_from_the_caller() {
    use lumeter::query::{QueryRequest, QueryResponse, answer_request};
    let home = three_projects();
    let request = QueryRequest::Heavy(HeavyQuery {
        tab: HeavyTab::Sessions,
        period: PeriodSelection::Last7Days,
        sort: HeavySort::Cost,
        limit: 50,
        filter: Filter::default(),
        search: None,
    });
    let november_21 = Utc
        .with_ymd_and_hms(2026, 11, 21, 12, 0, 0)
        .single()
        .expect("fixed now")
        .with_timezone(&chrono::Local);
    let Some(QueryResponse::Heavy(snapshot)) = answer_request(
        home.index.conn(),
        PriceTable::embedded(),
        &MockPidChecker::new(),
        request,
        false,
        november_21,
    ) else {
        panic!("expected a Heavy answer");
    };
    let ids: Vec<&str> = snapshot.rows.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["s-shop"]);
}

#[test]
fn export_requests_get_no_page_answer() {
    use lumeter::query::{ExportKind, ExportRequest, QueryRequest};
    let home = three_projects();
    let request = QueryRequest::Export(ExportRequest {
        kind: ExportKind::HistoryCsv {
            period: november(),
            filter: Filter::default(),
        },
        path: home.root().join("never-written.csv"),
    });
    assert!(answer(&home, request, false).is_none());
    assert!(!home.root().join("never-written.csv").exists());
}

#[cfg(feature = "gui")]
#[test]
fn saved_window_size_is_restored_no_smaller_than_the_minimum() {
    use lumeter::ui::window::restored_size;
    let size = |width, height| WindowSize { width, height };
    assert_eq!(restored_size(None), size(1040.0, 680.0));
    assert_eq!(
        restored_size(Some(size(1200.0, 728.0))),
        size(1200.0, 728.0)
    );
    assert_eq!(restored_size(Some(size(700.0, 400.0))), size(960.0, 560.0));
    assert_eq!(
        restored_size(Some(size(f64::NAN, 700.0))),
        size(1040.0, 680.0)
    );
}
