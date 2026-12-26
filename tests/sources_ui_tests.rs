#![cfg(feature = "gui")]

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use egui::{Context, RawInput};
use lumeter::crash::Crash;
use lumeter::index::{HistoryCut, NEWER_INDEX_MESSAGE, ReadErrorLine};
use lumeter::model::FormatHealth;
use lumeter::otel::setup::{OtelLine, OtelPlan, OtelRefusal};
use lumeter::query::{HistoryInfo, SourceFolder, SourcesSnapshot, parse_local_date_start_ms};
use lumeter::quota::QuotaWindow;
use lumeter::ui::live::{NavItem, SidebarModel};
use lumeter::ui::sources::{
    CodexRefreshState, DELETE_BEFORE_DATE, DELETE_EVERYTHING, DELETE_HISTORY, DeleteHistoryDialog,
    INDEX_CORRUPT, INDEX_CORRUPT_DETAIL, IndexStatus, OLD_CODEX_FORMAT, REFRESH_QUOTA,
    SourcesAction, SourcesState, SourcesView, crash_fact, delete_history_dialog,
    format_change_counters, format_change_fact, format_count, format_index_size, last_read_label,
    not_counted_fact, oldest_day_label, protected_fact, quota_status_label, read_error_line,
    read_errors_fact, sources_page,
};
use lumeter::ui::sources::{
    OTEL_CONSENT, OTEL_TURN_ON, OtelDialog, OtelDialogChoice, OtelState, otel_dialog,
    otel_status_label, otel_switch_label,
};
use lumeter::ui::theme;
use lumeter::ui::window::newer_index_banner;

const NOW: i64 = 1_764_500_000_000;

fn snapshot(home: &Path) -> SourcesSnapshot {
    SourcesSnapshot {
        folders: vec![
            SourceFolder {
                agent: "Claude Code".to_string(),
                path: home.join(".claude"),
                off: false,
                gone: false,
                blocked: false,
                sessions: 1_214,
                last_read_ms: Some(NOW - 2 * 60_000),
                read_errors_total: 2,
                read_errors: vec![
                    ReadErrorLine {
                        file_name: "7f1c.jsonl".to_string(),
                        line: 812,
                        kind: "not valid JSON".to_string(),
                    },
                    ReadErrorLine {
                        file_name: "agent-a1.jsonl".to_string(),
                        line: 0,
                        kind: "skipped after 3 crashes".to_string(),
                    },
                ],
                sessions_not_counted: 0,
                quota_fetched_at_ms: Some(NOW - 2 * 60_000),
                quota_windows: vec![QuotaWindow {
                    window_key: "five_hour".to_string(),
                    label: "5-hour".to_string(),
                    percent: 87.0,
                    resets_at_ms: NOW + 72 * 60_000,
                    fetched_at_ms: NOW - 2 * 60_000,
                    sort_order: 0,
                }],
                otel_last_event_ms: None,
            },
            SourceFolder {
                agent: "Claude Code".to_string(),
                path: home.join(".claude-work"),
                off: false,
                gone: false,
                blocked: false,
                sessions: 37,
                last_read_ms: None,
                read_errors_total: 0,
                read_errors: Vec::new(),
                sessions_not_counted: 0,
                quota_fetched_at_ms: None,
                quota_windows: Vec::new(),
                otel_last_event_ms: None,
            },
            SourceFolder {
                agent: "Codex CLI".to_string(),
                path: home.join(".codex"),
                off: false,
                gone: false,
                blocked: false,
                sessions: 58,
                last_read_ms: Some(NOW - 5 * 60_000),
                read_errors_total: 0,
                read_errors: Vec::new(),
                sessions_not_counted: 12,
                quota_fetched_at_ms: None,
                quota_windows: Vec::new(),
                otel_last_event_ms: None,
            },
        ],
        changed_formats: vec![FormatHealth {
            agent: "Claude Code".to_string(),
            version: "2.1.316".to_string(),
            sessions_with_turns: 6,
            sessions_without_usage: 4,
            malformed_lines: 0,
        }],
        unresolved_protected_sessions: 12,
        legacy_sessions: 0,
        history: HistoryInfo {
            index_path: Some(home.join("Library/Application Support/Lumeter/index.db")),
            index_size_bytes: 18_400_000,
            oldest_day_ms: Some(1_740_873_600_000),
        },
    }
}

fn render(dark: bool, view: &SourcesView<'_>, width: f32) {
    let ctx = Context::default();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, dark);
    let palette = theme::palette(dark);
    let input = RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(width, 680.0),
        )),
        ..RawInput::default()
    };
    let mut output = ctx.run_ui(input, |ui| {
        assert_eq!(sources_page(ui, &palette, view), None);
    });
    output.textures_delta.clear();
}

#[test]
fn the_page_draws_folders_notices_and_the_switch_in_light_and_dark() {
    let home = PathBuf::from("/Users/someone");
    let snap = snapshot(&home);
    let reading: HashSet<PathBuf> = [home.join(".claude-work")].into_iter().collect();
    let expanded: HashSet<PathBuf> = [home.join(".claude")].into_iter().collect();
    let state = SourcesState {
        reading,
        codex_refresh: CodexRefreshState::Ready,
        selected: None,
        read_protected: false,
        protected_denied: true,
        settings_unreadable: true,
        start_at_login: Some(true),
        crash: Some(Crash {
            path: home
                .join("Library/Application Support/Lumeter/crash-2026-11-30T10-53-20.000Z.txt"),
            at: chrono::DateTime::from_timestamp_millis(NOW - 3_600_000).unwrap(),
        }),
        ..SourcesState::default()
    };
    for dark in [false, true] {
        for width in [832.0, 752.0] {
            render(
                dark,
                &SourcesView {
                    snapshot: Some(&snap),
                    state: &state,
                    expanded: &expanded,
                    home: Some(&home),
                    now_ms: NOW,
                },
                width,
            );
        }
    }
}

#[test]
fn the_page_draws_before_the_first_snapshot_and_with_no_data_folder() {
    let empty = SourcesSnapshot {
        folders: Vec::new(),
        changed_formats: Vec::new(),
        unresolved_protected_sessions: 0,
        legacy_sessions: 0,
        history: HistoryInfo::default(),
    };
    let state = SourcesState {
        start_at_login: None,
        ..SourcesState::default()
    };
    let expanded = HashSet::new();
    for snapshot in [None, Some(&empty)] {
        render(
            false,
            &SourcesView {
                snapshot,
                state: &state,
                expanded: &expanded,
                home: None,
                now_ms: NOW,
            },
            832.0,
        );
    }
}

#[test]
fn notices_add_up_in_the_sidebar_count() {
    let snap = snapshot(Path::new("/Users/someone"));
    assert_eq!(snap.notices(), 2);
    let state = SourcesState {
        protected_denied: true,
        settings_unreadable: true,
        ..SourcesState::default()
    };
    assert_eq!(state.notices(), 2);
    let crashed = SourcesState {
        crash: Some(Crash {
            path: PathBuf::from("/tmp/crash.txt"),
            at: chrono::DateTime::from_timestamp_millis(NOW).unwrap(),
        }),
        ..state
    };
    assert_eq!(crashed.notices(), 3);
    let model = SidebarModel::from_snapshot(None, NavItem::Sources, &[]).with_app_notices(2);
    assert_eq!(model.sources_attention, 2);
}

#[test]
fn row_words_follow_the_ticket() {
    assert_eq!(last_read_label(None, NOW), "Never");
    assert_eq!(last_read_label(Some(NOW - 20_000), NOW), "Just now");
    assert_eq!(last_read_label(Some(NOW - 2 * 60_000), NOW), "2 min ago");
    assert_eq!(last_read_label(Some(NOW - 3 * 3_600_000), NOW), "3 h ago");
    assert_eq!(last_read_label(Some(NOW - 2 * 86_400_000), NOW), "2 d ago");
    assert_eq!(quota_status_label(None, NOW), "Not available");
    assert_eq!(
        quota_status_label(Some(NOW - 20_000), NOW),
        "Updated just now"
    );
    assert_eq!(
        quota_status_label(Some(NOW - 2 * 60_000), NOW),
        "Updated 2 min ago"
    );
    assert_eq!(
        quota_status_label(Some(NOW - 3 * 3_600_000), NOW),
        "Updated 3 h ago"
    );
    assert_eq!(
        quota_status_label(Some(NOW - 2 * 86_400_000), NOW),
        "Updated 2 d ago"
    );
    assert_eq!(format_count(1_214), "1,214");
    assert_eq!(format_count(37), "37");
    assert_eq!(read_errors_fact(1), "1 line could not be read");
    assert_eq!(read_errors_fact(60), "60 lines could not be read");
    assert_eq!(not_counted_fact(12), "12 Sessions not counted");
    assert_eq!(not_counted_fact(1), "1 Session not counted");
    assert_eq!(
        OLD_CODEX_FORMAT,
        "They use the Codex format from before 0.153."
    );
    assert_eq!(
        read_error_line(&ReadErrorLine {
            file_name: "7f1c.jsonl".to_string(),
            line: 812,
            kind: "not valid JSON".to_string(),
        }),
        "7f1c.jsonl:812 \u{b7} not valid JSON"
    );
    assert_eq!(
        protected_fact(12),
        "12 Sessions in macOS-protected folders are grouped by folder"
    );
    assert_eq!(
        protected_fact(1),
        "1 Session in macOS-protected folders is grouped by folder"
    );
    let health = FormatHealth {
        agent: "Claude Code".to_string(),
        version: "2.1.316".to_string(),
        sessions_with_turns: 6,
        sessions_without_usage: 4,
        malformed_lines: 0,
    };
    assert_eq!(
        format_change_fact(&health),
        "Format may have changed in Claude Code 2.1.316"
    );
    assert_eq!(
        format_change_counters(&health),
        "4 Sessions have Turns but no Usage."
    );
    let malformed = FormatHealth {
        sessions_without_usage: 1,
        malformed_lines: 1,
        ..health
    };
    assert_eq!(format_change_counters(&malformed), "1 line is malformed.");
}

#[expect(clippy::cast_possible_truncation)]
fn find_link_center(node: &egui::accesskit::TreeUpdate, label: &str) -> Option<egui::Pos2> {
    node.nodes.iter().find_map(|(_, n)| {
        if n.role() == egui::accesskit::Role::Link
            && (n.label() == Some(label) || n.value() == Some(label))
            && let Some(bounds) = n.bounds()
        {
            return Some(egui::pos2(
                f64::midpoint(bounds.x0, bounds.x1) as f32,
                f64::midpoint(bounds.y0, bounds.y1) as f32,
            ));
        }
        None
    })
}

fn run_sources_frame(
    ctx: &Context,
    snap: &SourcesSnapshot,
    state: &SourcesState,
    home: &Path,
    input: RawInput,
) -> (Option<SourcesAction>, egui::FullOutput) {
    let palette = theme::palette(false);
    let expanded = HashSet::new();
    let mut action = None;
    let mut output = ctx.run_ui(input, |ui| {
        action = sources_page(
            ui,
            &palette,
            &SourcesView {
                snapshot: Some(snap),
                state,
                expanded: &expanded,
                home: Some(home),
                now_ms: NOW,
            },
        );
    });
    output.textures_delta.clear();
    (action, output)
}

#[test]
fn codex_refresh_link_visibility_and_click() {
    let home = PathBuf::from("/Users/someone");
    let snap = snapshot(&home);
    let input = RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(832.0, 680.0),
        )),
        ..RawInput::default()
    };

    let ctx_without = Context::default();
    ctx_without.enable_accesskit();
    theme::install_fonts(&ctx_without);
    theme::apply_style(&ctx_without, false);
    let state_without = SourcesState {
        codex_refresh: CodexRefreshState::Unavailable,
        ..SourcesState::default()
    };
    let (_, out_without) =
        run_sources_frame(&ctx_without, &snap, &state_without, &home, input.clone());
    assert!(
        out_without
            .platform_output
            .accesskit_update
            .as_ref()
            .and_then(|u| find_link_center(u, REFRESH_QUOTA))
            .is_none()
    );

    let ctx_with = Context::default();
    ctx_with.enable_accesskit();
    theme::install_fonts(&ctx_with);
    theme::apply_style(&ctx_with, false);
    let state_with = SourcesState {
        codex_refresh: CodexRefreshState::Ready,
        ..SourcesState::default()
    };
    let (_, out_with) = run_sources_frame(&ctx_with, &snap, &state_with, &home, input.clone());
    let pos = out_with
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| find_link_center(u, REFRESH_QUOTA))
        .expect("Refresh link present when codex CLI is available");

    let mut click_input = input;
    click_input.events.push(egui::Event::PointerMoved(pos));
    click_input.events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    click_input.events.push(egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    let (clicked_action, _) = run_sources_frame(&ctx_with, &snap, &state_with, &home, click_input);
    assert_eq!(
        clicked_action,
        Some(SourcesAction::RefreshQuota(home.join(".codex")))
    );
}

#[test]
fn the_crash_line_names_the_local_time() {
    use chrono::{Local, TimeZone};
    let now = Local.with_ymd_and_hms(2026, 12, 1, 16, 30, 0).unwrap();
    let ms = |at: chrono::DateTime<Local>| at.timestamp_millis();
    let today = Local.with_ymd_and_hms(2026, 12, 1, 14, 2, 0).unwrap();
    let yesterday = Local.with_ymd_and_hms(2026, 11, 30, 23, 59, 0).unwrap();
    let earlier = Local.with_ymd_and_hms(2026, 11, 26, 9, 5, 0).unwrap();
    assert_eq!(
        crash_fact(ms(today), ms(now)),
        "Lumeter crashed at 14:02 today"
    );
    assert_eq!(
        crash_fact(ms(yesterday), ms(now)),
        "Lumeter crashed at 23:59 yesterday"
    );
    assert_eq!(
        crash_fact(ms(earlier), ms(now)),
        "Lumeter crashed at 09:05 on 26 Nov"
    );
}

#[test]
fn history_formats_size_and_oldest_day() {
    use chrono::{Local, TimeZone};
    assert_eq!(format_index_size(512), "512 B");
    assert_eq!(format_index_size(12_400), "12.4 KB");
    assert_eq!(format_index_size(18_400_000), "18.4 MB");
    assert_eq!(format_index_size(1_250_000_000), "1.2 GB");
    assert_eq!(oldest_day_label(None), "None");
    let mar_2 = Local
        .with_ymd_and_hms(2026, 3, 2, 10, 0, 0)
        .unwrap()
        .timestamp_millis();
    assert_eq!(oldest_day_label(Some(mar_2)), "2 Mar 2026");
}

#[expect(clippy::cast_possible_truncation)]
fn find_role_center(
    node: &egui::accesskit::TreeUpdate,
    role: egui::accesskit::Role,
    label: &str,
) -> Option<egui::Pos2> {
    node.nodes.iter().find_map(|(_, n)| {
        if n.role() == role
            && (n.label() == Some(label) || n.value() == Some(label))
            && let Some(bounds) = n.bounds()
        {
            return Some(egui::pos2(
                f64::midpoint(bounds.x0, bounds.x1) as f32,
                f64::midpoint(bounds.y0, bounds.y1) as f32,
            ));
        }
        None
    })
}

fn click_at(pos: egui::Pos2, screen: egui::Rect) -> RawInput {
    RawInput {
        screen_rect: Some(screen),
        events: vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ],
        ..RawInput::default()
    }
}

#[test]
fn delete_history_menu_and_confirmation_dialogs() {
    let home = PathBuf::from("/Users/someone");
    let snap = snapshot(&home);
    let state = SourcesState::default();
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 680.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };

    let ctx = Context::default();
    ctx.enable_accesskit();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);

    let (_, out1) = run_sources_frame(&ctx, &snap, &state, &home, input.clone());
    let btn_pos = out1
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| find_role_center(u, egui::accesskit::Role::Button, DELETE_HISTORY))
        .expect("Delete history button");

    let (_, _out2) = run_sources_frame(&ctx, &snap, &state, &home, click_at(btn_pos, screen));
    let (_, out3) = run_sources_frame(&ctx, &snap, &state, &home, input.clone());
    let before_pos = out3
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|u| find_role_center(u, egui::accesskit::Role::MenuItem, DELETE_BEFORE_DATE))
        .expect("Before a date menu item");
    assert!(
        out3.platform_output
            .accesskit_update
            .as_ref()
            .and_then(|u| find_role_center(u, egui::accesskit::Role::MenuItem, DELETE_EVERYTHING))
            .is_some()
    );

    let (action, _) = run_sources_frame(&ctx, &snap, &state, &home, click_at(before_pos, screen));
    assert_eq!(action, Some(SourcesAction::OpenDeleteBeforeDate));

    let palette = theme::palette(false);
    let mut dialog = Some(DeleteHistoryDialog::BeforeDate {
        date: "2026-11-15".to_string(),
    });
    let mut confirmed = None;
    let mut date_frame_1 = ctx.run_ui(input.clone(), |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog, NOW);
    });
    date_frame_1.textures_delta.clear();
    let mut date_frame_2 = ctx.run_ui(input.clone(), |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog, NOW);
    });
    date_frame_2.textures_delta.clear();
    assert_eq!(confirmed, None);
    let confirm_pos = date_frame_2
        .platform_output
        .accesskit_update
        .as_ref()
        .or(date_frame_1.platform_output.accesskit_update.as_ref())
        .and_then(|u| find_role_center(u, egui::accesskit::Role::Button, "Delete"))
        .expect("Delete confirm button");
    let mut date_frame_3 = ctx.run_ui(click_at(confirm_pos, screen), |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog, NOW);
    });
    date_frame_3.textures_delta.clear();
    assert_eq!(
        confirmed,
        Some(HistoryCut::Before(
            parse_local_date_start_ms("2026-11-15").unwrap()
        ))
    );
    assert_eq!(dialog, None);

    let mut dialog_all = Some(DeleteHistoryDialog::Everything);
    let mut all_frame_1 = ctx.run_ui(input.clone(), |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog_all, NOW);
    });
    all_frame_1.textures_delta.clear();
    let mut all_frame_2 = ctx.run_ui(input, |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog_all, NOW);
    });
    all_frame_2.textures_delta.clear();
    let confirm_all_pos = all_frame_2
        .platform_output
        .accesskit_update
        .as_ref()
        .or(all_frame_1.platform_output.accesskit_update.as_ref())
        .and_then(|u| find_role_center(u, egui::accesskit::Role::Button, "Delete everything"))
        .expect("Delete everything confirm button");
    let mut all_frame_3 = ctx.run_ui(click_at(confirm_all_pos, screen), |ui| {
        confirmed = delete_history_dialog(ui, &palette, &mut dialog_all, NOW);
    });
    all_frame_3.textures_delta.clear();
    assert_eq!(confirmed, Some(HistoryCut::All(NOW)));
    assert_eq!(dialog_all, None);
}

#[test]
fn corrupt_index_and_newer_schema_notices_appear_and_count() {
    let home = PathBuf::from("/Users/someone");
    let bad_path = home.join("Library/Application Support/Lumeter/index.db.bad");
    let state = SourcesState {
        index_status: IndexStatus::Corrupt(bad_path.clone()),
        ..SourcesState::default()
    };
    assert_eq!(state.notices(), 1);

    let ctx = Context::default();
    ctx.enable_accesskit();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 680.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let snap = snapshot(&home);
    let (_, out) = run_sources_frame(&ctx, &snap, &state, &home, input.clone());
    let tree = out.platform_output.accesskit_update.as_ref().unwrap();
    let has_text = |tree: &egui::accesskit::TreeUpdate, needle: &str| {
        tree.nodes
            .iter()
            .any(|(_, n)| n.value() == Some(needle) || n.label() == Some(needle))
    };
    assert!(has_text(tree, INDEX_CORRUPT));
    assert!(has_text(tree, INDEX_CORRUPT_DETAIL));

    let show_pos = find_link_center(tree, "Show file").expect("Show file link");
    let (action, _) = run_sources_frame(&ctx, &snap, &state, &home, click_at(show_pos, screen));
    assert_eq!(action, Some(SourcesAction::ShowFile(bad_path)));

    let newer_state = SourcesState {
        index_status: IndexStatus::NewerVersion,
        ..SourcesState::default()
    };
    assert_eq!(newer_state.notices(), 1);
    let (_, newer_out) = run_sources_frame(&ctx, &snap, &newer_state, &home, input.clone());
    let newer_tree = newer_out.platform_output.accesskit_update.as_ref().unwrap();
    assert!(has_text(newer_tree, NEWER_INDEX_MESSAGE));

    let mut banner_out = ctx.run_ui(input, |ui| {
        newer_index_banner(ui, &theme::palette(false));
    });
    banner_out.textures_delta.clear();
    let banner_tree = banner_out
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap();
    assert!(has_text(banner_tree, NEWER_INDEX_MESSAGE));
}

fn accesskit_center(
    output: &egui::FullOutput,
    role: egui::accesskit::Role,
    label: &str,
) -> Option<egui::Pos2> {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .and_then(|update| find_role_center(update, role, label))
}

fn accesskit_has_label(output: &egui::FullOutput, label: &str) -> bool {
    output
        .platform_output
        .accesskit_update
        .as_ref()
        .is_some_and(|update| {
            update
                .nodes
                .iter()
                .any(|(_, node)| node.label() == Some(label) || node.value() == Some(label))
        })
}

fn sources_ctx() -> Context {
    let ctx = Context::default();
    ctx.enable_accesskit();
    theme::install_fonts(&ctx);
    theme::apply_style(&ctx, false);
    ctx
}

#[test]
fn otel_status_follows_the_events_received() {
    assert_eq!(otel_status_label(false, false, None, NOW), "Off");
    assert_eq!(otel_status_label(false, false, Some(NOW), NOW), "Off");
    assert_eq!(otel_status_label(false, true, None, NOW), "Not available");
    assert_eq!(otel_status_label(true, false, None, NOW), "No events yet");
    assert_eq!(
        otel_status_label(true, false, Some(NOW - 20_000), NOW),
        "Last event just now"
    );
    assert_eq!(
        otel_status_label(true, false, Some(NOW - 2 * 60_000), NOW),
        "Last event 2 min ago"
    );
    assert_eq!(
        otel_status_label(true, false, Some(NOW - 3 * 3_600_000), NOW),
        "Last event 3 h ago"
    );
}

#[test]
fn each_claude_code_folder_gets_an_otel_switch_that_turns_on_and_off() {
    let home = PathBuf::from("/Users/someone");
    let mut snap = snapshot(&home);
    snap.folders[1].otel_last_event_ms = Some(NOW - 2 * 60_000);
    let state = SourcesState {
        otel: OtelState {
            on: vec![home.join(".claude-work")],
            ..OtelState::default()
        },
        ..SourcesState::default()
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 900.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let ctx = sources_ctx();
    let (_, frame) = run_sources_frame(&ctx, &snap, &state, &home, input);

    let off_switch = accesskit_center(
        &frame,
        egui::accesskit::Role::Switch,
        &otel_switch_label("~/.claude"),
    )
    .expect("OTEL switch for ~/.claude");
    let on_switch = accesskit_center(
        &frame,
        egui::accesskit::Role::Switch,
        &otel_switch_label("~/.claude-work"),
    )
    .expect("OTEL switch for ~/.claude-work");
    assert!(
        accesskit_center(
            &frame,
            egui::accesskit::Role::Switch,
            &otel_switch_label("~/.codex"),
        )
        .is_none()
    );
    assert!(accesskit_has_label(&frame, "Last event 2 min ago"));

    let (turn_on, _) = run_sources_frame(&ctx, &snap, &state, &home, click_at(off_switch, screen));
    assert_eq!(
        turn_on,
        Some(SourcesAction::TurnOnOtel(home.join(".claude")))
    );
    let (turn_off, _) = run_sources_frame(&ctx, &snap, &state, &home, click_at(on_switch, screen));
    assert_eq!(
        turn_off,
        Some(SourcesAction::TurnOffOtel(home.join(".claude-work")))
    );
}

#[test]
fn a_managed_endpoint_makes_the_otel_switch_unavailable_and_says_why() {
    let home = PathBuf::from("/Users/someone");
    let snap = snapshot(&home);
    let state = SourcesState {
        otel: OtelState {
            managed: true,
            ..OtelState::default()
        },
        ..SourcesState::default()
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 900.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let ctx = sources_ctx();
    let (_, frame) = run_sources_frame(&ctx, &snap, &state, &home, input);
    assert!(accesskit_has_label(
        &frame,
        &OtelRefusal::ManagedEndpoint.fact()
    ));
    assert!(accesskit_has_label(&frame, "Not available"));
    let switch = accesskit_center(
        &frame,
        egui::accesskit::Role::Switch,
        &otel_switch_label("~/.claude"),
    )
    .expect("OTEL switch for ~/.claude");
    let (action, _) = run_sources_frame(&ctx, &snap, &state, &home, click_at(switch, screen));
    assert_eq!(action, None);
}

fn run_otel_dialog(
    ctx: &Context,
    dialog: &OtelDialog,
    home: &Path,
    input: RawInput,
) -> (Option<OtelDialogChoice>, egui::FullOutput) {
    run_otel_dialog_armed(ctx, dialog, home, input, true)
}

fn run_otel_dialog_armed(
    ctx: &Context,
    dialog: &OtelDialog,
    home: &Path,
    input: RawInput,
    armed: bool,
) -> (Option<OtelDialogChoice>, egui::FullOutput) {
    let palette = theme::palette(false);
    let mut choice = None;
    let mut output = ctx.run_ui(input, |ui| {
        choice = otel_dialog(ui, &palette, dialog, Some(home), armed);
    });
    output.textures_delta.clear();
    (choice, output)
}

#[test]
fn the_consent_dialog_shows_the_exact_lines_before_turning_on() {
    let home = PathBuf::from("/Users/someone");
    let lines = vec![
        OtelLine {
            key: "OTEL_LOGS_EXPORTER".to_string(),
            value: "otlp".to_string(),
        },
        OtelLine {
            key: "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT".to_string(),
            value: "http://127.0.0.1:24318/v1/logs".to_string(),
        },
    ];
    let dialog = OtelDialog {
        folder: home.join(".claude"),
        plan: OtelPlan::Add(lines),
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 680.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let ctx = sources_ctx();
    let (_, _) = run_otel_dialog(&ctx, &dialog, &home, input.clone());
    let (choice, frame) = run_otel_dialog(&ctx, &dialog, &home, input);
    assert_eq!(choice, None);
    assert!(accesskit_has_label(&frame, "Turn on OTEL for ~/.claude"));
    assert!(accesskit_has_label(&frame, OTEL_CONSENT));
    assert!(accesskit_has_label(
        &frame,
        "\"OTEL_LOGS_EXPORTER\": \"otlp\""
    ));
    assert!(accesskit_has_label(
        &frame,
        "\"OTEL_EXPORTER_OTLP_LOGS_ENDPOINT\": \"http://127.0.0.1:24318/v1/logs\""
    ));
    let turn_on = accesskit_center(&frame, egui::accesskit::Role::Button, OTEL_TURN_ON)
        .expect("Turn on button");
    let cancel =
        accesskit_center(&frame, egui::accesskit::Role::Button, "Cancel").expect("Cancel button");
    let (chosen, _) = run_otel_dialog(&ctx, &dialog, &home, click_at(turn_on, screen));
    assert_eq!(chosen, Some(OtelDialogChoice::TurnOn));
    let (cancelled, _) = run_otel_dialog(&ctx, &dialog, &home, click_at(cancel, screen));
    assert_eq!(cancelled, Some(OtelDialogChoice::Close));
}

#[test]
fn the_refusal_dialog_explains_why_and_only_closes() {
    let home = PathBuf::from("/Users/someone");
    let refusal = OtelRefusal::SendsElsewhere {
        endpoint: "https://otel.corp.example".to_string(),
    };
    let dialog = OtelDialog {
        folder: home.join(".claude"),
        plan: OtelPlan::Refused(refusal.clone()),
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 680.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let ctx = sources_ctx();
    let (_, _) = run_otel_dialog(&ctx, &dialog, &home, input.clone());
    let (_, frame) = run_otel_dialog(&ctx, &dialog, &home, input);
    assert!(accesskit_has_label(&frame, "OTEL stays off for ~/.claude"));
    assert!(accesskit_has_label(
        &frame,
        "settings.json already sends OTEL to https://otel.corp.example"
    ));
    assert!(accesskit_has_label(&frame, refusal.detail()));
    assert!(accesskit_center(&frame, egui::accesskit::Role::Button, OTEL_TURN_ON).is_none());
    let close =
        accesskit_center(&frame, egui::accesskit::Role::Button, "Close").expect("Close button");
    let (chosen, _) = run_otel_dialog(&ctx, &dialog, &home, click_at(close, screen));
    assert_eq!(chosen, Some(OtelDialogChoice::Close));
}

fn accesskit_node_id(output: &egui::FullOutput, label: &str) -> Option<egui::accesskit::NodeId> {
    output
        .platform_output
        .accesskit_update
        .as_ref()?
        .nodes
        .iter()
        .find(|(_, node)| {
            node.role() == egui::accesskit::Role::Button && node.label() == Some(label)
        })
        .map(|(id, _)| *id)
}

fn accesskit_click(target: egui::accesskit::NodeId, screen: egui::Rect) -> RawInput {
    RawInput {
        screen_rect: Some(screen),
        events: vec![egui::Event::AccessKitActionRequest(
            egui::accesskit::ActionRequest {
                action: egui::accesskit::Action::Click,
                target_tree: egui::accesskit::TreeId::ROOT,
                target_node: target,
                data: None,
            },
        )],
        ..RawInput::default()
    }
}

#[test]
fn a_press_queued_before_the_dialog_was_seen_never_turns_otel_on() {
    let home = PathBuf::from("/Users/someone");
    let dialog = OtelDialog {
        folder: home.join(".claude"),
        plan: OtelPlan::Add(vec![OtelLine {
            key: "OTEL_LOGS_EXPORTER".to_string(),
            value: "otlp".to_string(),
        }]),
    };
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(832.0, 680.0));
    let input = RawInput {
        screen_rect: Some(screen),
        ..RawInput::default()
    };
    let ctx = sources_ctx();
    let (_, _) = run_otel_dialog(&ctx, &dialog, &home, input.clone());
    let (_, frame) = run_otel_dialog(&ctx, &dialog, &home, input);
    let turn_on = accesskit_node_id(&frame, OTEL_TURN_ON).expect("Turn on node");

    let (unarmed, _) = run_otel_dialog_armed(
        &ctx,
        &dialog,
        &home,
        accesskit_click(turn_on, screen),
        false,
    );
    assert_eq!(unarmed, None);
    let (armed, _) = run_otel_dialog(&ctx, &dialog, &home, accesskit_click(turn_on, screen));
    assert_eq!(armed, Some(OtelDialogChoice::TurnOn));
}
