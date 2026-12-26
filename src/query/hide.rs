use std::collections::HashMap;

use rusqlite::Connection;

use super::detail::{DetailSnapshot, DetailSummary};
use super::filter::FilterChoices;
use super::heavy::{HeavySnapshot, HeavyTab};
use super::history::HistorySnapshot;
use super::live::LiveSnapshot;
use super::thread::QueryResponse;

pub const HIDDEN_PROMPT: &str = "Prompt hidden";
const UNKNOWN_PROJECT: &str = "unknown";
const LABEL_FALLBACK: &str = "Project";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectLabels {
    by_key: HashMap<String, String>,
}

impl ProjectLabels {
    pub fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let mut stmt = conn.prepare("SELECT ordinal, project_key FROM project_labels;")?;
        let by_key = stmt
            .query_map([], |r| {
                Ok((r.get::<_, String>(1)?, label_for_ordinal(r.get(0)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { by_key })
    }

    #[must_use]
    pub fn label(&self, project_key: &str) -> String {
        if project_key == UNKNOWN_PROJECT {
            return UNKNOWN_PROJECT.to_string();
        }
        self.by_key
            .get(project_key)
            .cloned()
            .unwrap_or_else(|| LABEL_FALLBACK.to_string())
    }
}

#[must_use]
pub fn label_for_ordinal(ordinal: u64) -> String {
    let mut remaining = ordinal.max(1);
    let mut letters = Vec::new();
    while remaining > 0 {
        remaining -= 1;
        letters.push(char::from(
            b'A' + u8::try_from(remaining % 26).unwrap_or_default(),
        ));
        remaining /= 26;
    }
    let suffix: String = letters.into_iter().rev().collect();
    format!("{LABEL_FALLBACK} {suffix}")
}

fn label_order(label: &str) -> (usize, &str) {
    (label.len(), label)
}

impl FilterChoices {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        for project in &mut self.projects {
            let label = labels.label(&project.key);
            project.search_text = format!("{} {}", project.search_text, label.to_lowercase());
            project.name = label;
        }
        self.projects.sort_by(|a, b| {
            label_order(&a.name)
                .cmp(&label_order(&b.name))
                .then_with(|| a.key.cmp(&b.key))
        });
    }
}

impl LiveSnapshot {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        self.hidden = true;
        for session in &mut self.sessions {
            session.project_name = labels.label(&session.project_key);
            session.prompt_line = Some(HIDDEN_PROMPT.to_string());
        }
        self.choices.hide(labels);
    }
}

impl HeavySnapshot {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        self.hidden = true;
        for row in &mut self.rows {
            row.title = labels.label(&row.project_key);
            if self.tab != HeavyTab::Projects {
                row.subtitle = HIDDEN_PROMPT.to_string();
            }
        }
        self.choices.hide(labels);
    }
}

impl HistorySnapshot {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        self.hidden = true;
        self.choices.hide(labels);
    }
}

impl DetailSummary {
    fn hide(&mut self, labels: &ProjectLabels) {
        self.hidden = true;
        self.project_name = labels.label(&self.project_key);
    }
}

impl DetailSnapshot {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        match self {
            Self::Session(session) => {
                session.summary.hide(labels);
                for turn in &mut session.turns {
                    turn.prompt_line = Some(HIDDEN_PROMPT.to_string());
                }
            }
            Self::Turn(turn) => {
                turn.summary.hide(labels);
                turn.prompt_line = Some(HIDDEN_PROMPT.to_string());
            }
        }
    }

    #[must_use]
    pub fn is_hidden(&self) -> bool {
        match self {
            Self::Session(session) => session.summary.hidden,
            Self::Turn(turn) => turn.summary.hidden,
        }
    }
}

impl QueryResponse {
    pub fn hide(&mut self, labels: &ProjectLabels) {
        match self {
            Self::Tray(_) | Self::Sources(_) | Self::Exported(_) => {}
            Self::Live(live) => {
                live.all.hide(labels);
                if let Some(filtered) = &mut live.filtered {
                    filtered.hide(labels);
                }
            }
            Self::History(history) => history.hide(labels),
            Self::Heavy(heavy) => heavy.hide(labels),
            Self::Detail(detail) => {
                detail.hidden = true;
                if let Some(snapshot) = &mut detail.snapshot {
                    snapshot.hide(labels);
                }
            }
        }
    }

    #[must_use]
    pub fn is_hidden(&self) -> Option<bool> {
        match self {
            Self::Tray(_) | Self::Sources(_) | Self::Exported(_) => None,
            Self::Live(live) => Some(live.all.hidden),
            Self::History(history) => Some(history.hidden),
            Self::Heavy(heavy) => Some(heavy.hidden),
            Self::Detail(detail) => Some(detail.hidden),
        }
    }
}
