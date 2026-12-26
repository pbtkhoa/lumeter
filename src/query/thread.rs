use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use chrono::{DateTime, Local};
use rusqlite::{Connection, OpenFlags};

use crate::price::PriceTable;
use crate::source::process::{OsPidChecker, PidChecker};

use super::detail::{DetailQuery, DetailSnapshot, query_detail_snapshot};
use super::export::{ExportOutcome, ExportRequest, write_export};
use super::filter::Filter;
use super::heavy::{HeavyQuery, HeavySnapshot, query_heavy_snapshot};
use super::hidden::hide_data_folders;
use super::hide::ProjectLabels;
use super::history::{HistorySnapshot, query_history_snapshot};
use super::live::{LiveInputs, LiveSnapshot, TraySnapshot, query_today_cost};
use super::period::PeriodSelection;
use super::sources::{SourcesSnapshot, folders_on, query_sources_snapshot};
use crate::source::folders::ListedFolder;

#[derive(Debug, Clone, PartialEq)]
pub enum QueryResponse {
    Tray(TraySnapshot),
    Live(Box<LiveResponse>),
    History(HistorySnapshot),
    Heavy(HeavySnapshot),
    Detail(Box<DetailResponse>),
    Sources(SourcesSnapshot),
    Exported(ExportOutcome),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LiveResponse {
    pub filter: Filter,
    pub all: LiveSnapshot,
    pub filtered: Option<LiveSnapshot>,
}

impl LiveResponse {
    #[must_use]
    pub fn for_filter(&self, filter: &Filter) -> Option<&LiveSnapshot> {
        if filter.is_empty() {
            Some(&self.all)
        } else if *filter == self.filter {
            self.filtered.as_ref()
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DetailResponse {
    pub query: DetailQuery,
    pub snapshot: Option<DetailSnapshot>,
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum QueryRequest {
    TodayCost,
    Live {
        claude_dirs: Vec<PathBuf>,
        filter: Filter,
    },
    History {
        period: PeriodSelection,
        filter: Filter,
    },
    Heavy(HeavyQuery),
    Detail {
        query: DetailQuery,
        claude_dirs: Vec<PathBuf>,
    },
    Sources,
    Export(ExportRequest),
}

#[derive(Default)]
struct QuerySlotState {
    side: Option<QueryRequest>,
    page: Option<QueryRequest>,
    detail: Option<QueryRequest>,
    export: Option<ExportRequest>,
}

impl QuerySlotState {
    fn is_idle(&self) -> bool {
        self.side.is_none() && self.page.is_none() && self.detail.is_none() && self.export.is_none()
    }
}

pub struct QuerySlot {
    requests: Mutex<QuerySlotState>,
    condvar: Condvar,
    stop: AtomicBool,
    hide: AtomicBool,
    reopen: AtomicBool,
    hidden_folders: Mutex<(u64, Vec<String>)>,
    listed_folders: Mutex<Vec<ListedFolder>>,
    home_dir: Mutex<Option<PathBuf>>,
}

impl QuerySlot {
    #[must_use]
    pub fn new() -> Self {
        Self {
            requests: Mutex::new(QuerySlotState::default()),
            condvar: Condvar::new(),
            stop: AtomicBool::new(false),
            hide: AtomicBool::new(false),
            reopen: AtomicBool::new(false),
            hidden_folders: Mutex::new((0, Vec::new())),
            listed_folders: Mutex::new(Vec::new()),
            home_dir: Mutex::new(None),
        }
    }

    pub fn set_home_dir(&self, home: Option<PathBuf>) {
        if let Ok(mut slot) = self.home_dir.lock() {
            *slot = home;
        }
    }

    #[must_use]
    pub fn home_dir(&self) -> Option<PathBuf> {
        self.home_dir.lock().ok().and_then(|slot| slot.clone())
    }

    pub fn set_listed_folders(&self, folders: Vec<ListedFolder>) {
        if let Ok(mut listed) = self.listed_folders.lock() {
            *listed = folders;
        }
    }

    #[must_use]
    pub fn listed_folders(&self) -> Vec<ListedFolder> {
        self.listed_folders
            .lock()
            .map_or_default(|listed| listed.clone())
    }

    pub fn set_hidden_folders(&self, folders: Vec<String>) {
        if let Ok(mut hidden) = self.hidden_folders.lock()
            && hidden.1 != folders
        {
            hidden.0 += 1;
            hidden.1 = folders;
        }
    }

    fn hidden_folders(&self) -> (u64, Vec<String>) {
        self.hidden_folders
            .lock()
            .map_or_default(|hidden| hidden.clone())
    }

    pub fn set_hide(&self, hide: bool) {
        self.hide.store(hide, Ordering::SeqCst);
    }

    pub fn reopen_index(&self) {
        self.reopen.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn hides(&self) -> bool {
        self.hide.load(Ordering::SeqCst)
    }

    pub fn request(&self, req: QueryRequest) {
        if let Ok(mut lock) = self.requests.lock() {
            match req {
                QueryRequest::Export(export) => lock.export = Some(export),
                QueryRequest::Detail { .. } => lock.detail = Some(req),
                QueryRequest::TodayCost
                | QueryRequest::Live { .. }
                | QueryRequest::History { .. }
                | QueryRequest::Heavy(_)
                | QueryRequest::Sources => lock.page = Some(req),
            }
            self.condvar.notify_one();
        }
    }

    pub fn request_side(&self, req: QueryRequest) {
        if let Ok(mut lock) = self.requests.lock() {
            lock.side = Some(req);
            self.condvar.notify_one();
        }
    }

    pub fn clear_detail(&self) {
        if let Ok(mut lock) = self.requests.lock() {
            lock.detail = None;
        }
    }

    pub fn stop(&self) {
        let _guard = self.requests.lock();
        self.stop.store(true, Ordering::SeqCst);
        self.condvar.notify_all();
    }
}

impl Default for QuerySlot {
    fn default() -> Self {
        Self::new()
    }
}

pub fn spawn_query_thread<F>(
    db_path: PathBuf,
    slot: Arc<QuerySlot>,
    on_response: F,
) -> JoinHandle<()>
where
    F: Fn(QueryResponse) + Send + 'static,
{
    spawn_query_thread_with_checker(db_path, slot, OsPidChecker, on_response)
}

pub fn spawn_query_thread_with_checker<F, P>(
    db_path: PathBuf,
    slot: Arc<QuerySlot>,
    checker: P,
    on_response: F,
) -> JoinHandle<()>
where
    F: Fn(QueryResponse) + Send + 'static,
    P: PidChecker + 'static,
{
    thread::spawn(move || {
        let mut opened: Option<Connection> = None;
        let mut hidden_applied: Option<u64> = None;

        'outer: while !slot.stop.load(Ordering::SeqCst) {
            let (side_req, page_req, detail_req, export_req) = {
                let Ok(mut lock) = slot.requests.lock() else {
                    break 'outer;
                };
                while lock.is_idle() && !slot.stop.load(Ordering::SeqCst) {
                    lock = match slot.condvar.wait(lock) {
                        Ok(l) => l,
                        Err(_) => break 'outer,
                    };
                }
                (
                    lock.side.take(),
                    lock.page.take(),
                    lock.detail.take(),
                    lock.export.take(),
                )
            };

            if slot.stop.load(Ordering::SeqCst)
                && side_req.is_none()
                && page_req.is_none()
                && detail_req.is_none()
                && export_req.is_none()
            {
                break;
            }

            if slot.reopen.swap(false, Ordering::SeqCst) {
                opened = None;
            }
            if opened.is_none() {
                opened = open_read_only(&db_path);
                hidden_applied = None;
            }
            let Some(conn) = &opened else {
                continue;
            };
            let (generation, hidden) = slot.hidden_folders();
            if hidden_applied != Some(generation) {
                if hide_data_folders(conn, &hidden).is_err() {
                    opened = None;
                    continue;
                }
                hidden_applied = Some(generation);
            }

            let table = PriceTable::embedded();
            if let Some(request) = export_req {
                on_response(QueryResponse::Exported(export(
                    conn, table, &slot, &request,
                )));
            }

            for request in [side_req, page_req, detail_req].into_iter().flatten() {
                if let Some(response) = answer_request_with_folders_and_home(
                    conn,
                    table,
                    &checker,
                    request,
                    slot.hides(),
                    &slot.listed_folders(),
                    slot.home_dir().as_deref(),
                    Local::now(),
                ) {
                    on_response(response);
                }
            }
        }
    })
}

fn open_read_only(db_path: &std::path::Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(std::time::Duration::from_millis(5000))
        .ok()?;
    Some(conn)
}

fn export(
    conn: &Connection,
    table: &PriceTable,
    slot: &QuerySlot,
    request: &ExportRequest,
) -> ExportOutcome {
    let labels = if slot.hides() {
        match ProjectLabels::load(conn) {
            Ok(labels) => Some(labels),
            Err(err) => {
                return ExportOutcome {
                    path: request.path.clone(),
                    error: Some(err.to_string()),
                };
            }
        }
    } else {
        None
    };
    write_export(conn, table, request, labels.as_ref(), Local::now())
}

pub fn answer_request<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    checker: &P,
    request: QueryRequest,
    hide: bool,
    now: DateTime<Local>,
) -> Option<QueryResponse> {
    answer_request_with_folders(conn, table, checker, request, hide, &[], now)
}

pub fn answer_request_with_folders<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    checker: &P,
    request: QueryRequest,
    hide: bool,
    listed: &[ListedFolder],
    now: DateTime<Local>,
) -> Option<QueryResponse> {
    answer_request_with_folders_and_home(conn, table, checker, request, hide, listed, None, now)
}

#[allow(clippy::too_many_arguments)]
pub fn answer_request_with_folders_and_home<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    checker: &P,
    request: QueryRequest,
    hide: bool,
    listed: &[ListedFolder],
    home: Option<&Path>,
    now: DateTime<Local>,
) -> Option<QueryResponse> {
    let mut response = match request {
        QueryRequest::Detail { query, claude_dirs } => {
            let snapshot =
                query_detail_snapshot(conn, table, &query, &claude_dirs, checker, &now).ok()?;
            QueryResponse::Detail(Box::new(DetailResponse {
                query,
                snapshot,
                hidden: false,
            }))
        }
        QueryRequest::Export(_) => return None,
        page => answer_page(conn, table, checker, page, listed, home, now)?,
    };
    if hide {
        let labels = ProjectLabels::load(conn).ok()?;
        response.hide(&labels);
    }
    Some(response)
}

fn answer_page<P: PidChecker>(
    conn: &Connection,
    table: &PriceTable,
    checker: &P,
    req: QueryRequest,
    listed: &[ListedFolder],
    home: Option<&Path>,
    now: DateTime<Local>,
) -> Option<QueryResponse> {
    match req {
        QueryRequest::TodayCost => query_today_cost(conn, table, now).ok().map(|cost| {
            QueryResponse::Tray(TraySnapshot {
                formatted_cost: cost.format_tray(),
                today_cost: cost,
            })
        }),
        QueryRequest::Live {
            claude_dirs,
            filter,
        } => {
            let active_or_fallback;
            let effective_listed = if listed.is_empty() {
                active_or_fallback = folders_on(&claude_dirs);
                active_or_fallback.as_slice()
            } else {
                listed
            };
            let inputs = LiveInputs::load(
                conn,
                table,
                &claude_dirs,
                effective_listed,
                home,
                checker,
                now,
            )
            .ok()?;
            let all = inputs.snapshot(conn, table, &Filter::default()).ok()?;
            let filtered = if filter.is_empty() {
                None
            } else {
                Some(inputs.snapshot(conn, table, &filter).ok()?)
            };
            Some(QueryResponse::Live(Box::new(LiveResponse {
                filter,
                all,
                filtered,
            })))
        }
        QueryRequest::History { period, filter } => {
            query_history_snapshot(conn, table, &period, &filter, now)
                .ok()
                .map(QueryResponse::History)
        }
        QueryRequest::Heavy(query) => query_heavy_snapshot(conn, table, &query, now)
            .ok()
            .map(QueryResponse::Heavy),
        QueryRequest::Sources => query_sources_snapshot(conn, listed)
            .ok()
            .map(QueryResponse::Sources),
        QueryRequest::Detail { .. } | QueryRequest::Export(_) => None,
    }
}
