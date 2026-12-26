use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{Connection, params};

use super::Index;
use crate::quota::QuotaWindow;

pub(super) const CREATE_QUOTA: &str = "
    CREATE TABLE IF NOT EXISTS quota_windows (
        data_folder TEXT NOT NULL,
        window_key TEXT NOT NULL,
        agent TEXT NOT NULL,
        label TEXT NOT NULL,
        percent REAL NOT NULL,
        resets_at_ms INTEGER NOT NULL,
        fetched_at_ms INTEGER NOT NULL,
        sort_order INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (data_folder, window_key)
    ) WITHOUT ROWID;";

pub fn folder_quota(conn: &Connection, data_folder: &str) -> rusqlite::Result<Vec<QuotaWindow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT window_key, label, percent, resets_at_ms, fetched_at_ms, sort_order
         FROM main.quota_windows
         WHERE data_folder = ?1
         ORDER BY sort_order ASC, window_key ASC;",
    )?;
    let rows = stmt.query_map([data_folder], |row| {
        Ok(QuotaWindow {
            window_key: row.get(0)?,
            label: row.get(1)?,
            percent: row.get(2)?,
            resets_at_ms: row.get(3)?,
            fetched_at_ms: row.get(4)?,
            sort_order: row.get(5)?,
        })
    })?;
    rows.collect()
}

pub fn all_quota(conn: &Connection) -> rusqlite::Result<HashMap<String, Vec<QuotaWindow>>> {
    let mut stmt = conn.prepare_cached(
        "SELECT data_folder, window_key, label, percent, resets_at_ms, fetched_at_ms, sort_order
         FROM main.quota_windows
         ORDER BY data_folder ASC, sort_order ASC, window_key ASC;",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            QuotaWindow {
                window_key: row.get(1)?,
                label: row.get(2)?,
                percent: row.get(3)?,
                resets_at_ms: row.get(4)?,
                fetched_at_ms: row.get(5)?,
                sort_order: row.get(6)?,
            },
        ))
    })?;
    let mut out: HashMap<String, Vec<QuotaWindow>> = HashMap::new();
    for row in rows {
        let (folder, window) = row?;
        out.entry(folder).or_default().push(window);
    }
    Ok(out)
}

impl Index {
    pub fn folder_quota(&self, data_folder: &str) -> Result<Vec<QuotaWindow>> {
        Ok(folder_quota(&self.conn, data_folder)?)
    }

    pub fn replace_folder_quota(
        &mut self,
        data_folder: &str,
        agent: &str,
        windows: &[QuotaWindow],
    ) -> Result<bool> {
        let current = folder_quota(&self.conn, data_folder)?;
        if current == windows {
            return Ok(false);
        }
        let tx = self.write_tx()?;
        tx.prepare_cached("DELETE FROM quota_windows WHERE data_folder = ?1;")?
            .execute([data_folder])?;
        if !windows.is_empty() {
            let mut insert = tx.prepare_cached(
                "INSERT INTO quota_windows (
                    data_folder, window_key, agent, label, percent, resets_at_ms, fetched_at_ms, sort_order
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
            )?;
            for window in windows {
                insert.execute(params![
                    data_folder,
                    window.window_key,
                    agent,
                    window.label,
                    window.percent,
                    window.resets_at_ms,
                    window.fetched_at_ms,
                    window.sort_order,
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    pub fn clear_folder_quota(&mut self, data_folder: &str) -> Result<bool> {
        self.replace_folder_quota(data_folder, "", &[])
    }

    pub fn update_folder_quota_if_newer(
        &mut self,
        data_folder: &str,
        agent: &str,
        windows: &[QuotaWindow],
    ) -> Result<bool> {
        if windows.is_empty() {
            return Ok(false);
        }
        let current = folder_quota(&self.conn, data_folder)?;
        let incoming_max = windows.iter().map(|w| w.fetched_at_ms).max().unwrap_or(0);
        let current_max = current.iter().map(|w| w.fetched_at_ms).max();
        if current_max.is_some_and(|existing| incoming_max < existing) {
            return Ok(false);
        }
        if current_max == Some(incoming_max) && current == windows {
            return Ok(false);
        }
        self.replace_folder_quota(data_folder, agent, windows)
    }

    pub fn merge_exhausted_quota(
        &mut self,
        data_folder: &str,
        agent: &str,
        windows: &[QuotaWindow],
    ) -> Result<bool> {
        if windows.is_empty() {
            return Ok(false);
        }
        let current = folder_quota(&self.conn, data_folder)?;
        let mut merged: HashMap<String, QuotaWindow> = current
            .into_iter()
            .map(|w| (w.window_key.clone(), w))
            .collect();
        for incoming in windows {
            let replace = merged
                .get(&incoming.window_key)
                .is_none_or(|existing| incoming.fetched_at_ms >= existing.fetched_at_ms);
            if replace {
                merged.insert(incoming.window_key.clone(), incoming.clone());
            }
        }
        let latest_fetched = merged.values().map(|w| w.fetched_at_ms).max().unwrap_or(0);
        let mut next: Vec<QuotaWindow> = merged
            .into_values()
            .filter(|w| !w.is_exhausted() || w.resets_at_ms > latest_fetched)
            .collect();
        if next.is_empty() {
            for incoming in windows {
                if !next.iter().any(|w| w.window_key == incoming.window_key) {
                    next.push(incoming.clone());
                }
            }
        }
        next.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.window_key.cmp(&b.window_key))
        });
        self.replace_folder_quota(data_folder, agent, &next)
    }
}
