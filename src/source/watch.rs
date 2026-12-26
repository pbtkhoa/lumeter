use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};

const MOST_PATHS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Changed {
    Everything,
    Paths(BTreeSet<PathBuf>),
}

impl Changed {
    #[must_use]
    pub fn paths(paths: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut changed = Self::Paths(BTreeSet::new());
        for path in paths {
            changed.add(path);
        }
        changed
    }

    #[must_use]
    pub fn nothing() -> Self {
        Self::Paths(BTreeSet::new())
    }

    fn add(&mut self, path: PathBuf) {
        if let Self::Paths(paths) = self {
            paths.insert(path);
            if paths.len() > MOST_PATHS {
                *self = Self::Everything;
            }
        }
    }

    pub fn merge(&mut self, other: Self) {
        match other {
            Self::Everything => *self = Self::Everything,
            Self::Paths(paths) => {
                for path in paths {
                    self.add(path);
                }
            }
        }
    }

    fn note(&mut self, event: notify::Result<Event>) {
        let Ok(event) = event else {
            *self = Self::Everything;
            return;
        };
        if event.need_rescan() || event.paths.is_empty() {
            *self = Self::Everything;
            return;
        }
        for path in event.paths {
            self.add(path);
        }
    }

    fn from_event(event: notify::Result<Event>) -> Self {
        let mut changed = Self::nothing();
        changed.note(event);
        changed
    }
}

pub struct WatchHandle {
    stop: Arc<AtomicBool>,
    notify_tx: Option<Sender<notify::Result<Event>>>,
    join_handle: Option<JoinHandle<()>>,
}

impl WatchHandle {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(tx) = &self.notify_tx {
            let _ = tx.send(Err(notify::Error::generic("stop")));
        }
        if let Some(handle) = self.join_handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for WatchHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[allow(clippy::cast_possible_truncation)]
fn compute_dir_fingerprint(dir: &Path) -> u64 {
    let mut sum: u64 = 0;
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            sum = sum.wrapping_add(compute_dir_fingerprint(&path));
        } else if let Ok(meta) = entry.metadata() {
            sum = sum.wrapping_add(meta.len());
            if let Ok(mtime) = meta.modified()
                && let Ok(dur) = mtime.duration_since(SystemTime::UNIX_EPOCH)
            {
                sum = sum.wrapping_add(dur.as_millis() as u64);
            }
        }
    }
    sum
}

fn run_stat_fallback<F>(folders: &[PathBuf], stop: &AtomicBool, on_change: F)
where
    F: Fn(Changed),
{
    let mut fingerprints: HashMap<PathBuf, u64> = HashMap::new();
    for folder in folders {
        fingerprints.insert(folder.clone(), compute_dir_fingerprint(folder));
    }

    while !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_secs(5));
        if stop.load(Ordering::SeqCst) {
            break;
        }

        let mut changed = false;
        for folder in folders {
            let fp = compute_dir_fingerprint(folder);
            let prev = fingerprints.entry(folder.clone()).or_insert(0);
            if *prev != fp {
                *prev = fp;
                changed = true;
            }
        }

        if changed {
            on_change(Changed::Everything);
        }
    }
}

#[must_use]
pub fn spawn_watch_thread<F>(folders: Vec<PathBuf>, on_change: F) -> WatchHandle
where
    F: Fn(Changed) + Send + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = stop.clone();

    let (tx, rx): (
        Sender<notify::Result<Event>>,
        Receiver<notify::Result<Event>>,
    ) = channel();
    let tx_for_handle = tx.clone();

    let join_handle = thread::spawn(move || {
        let Ok(mut watcher) = RecommendedWatcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            Config::default(),
        ) else {
            run_stat_fallback(&folders, &stop_clone, on_change);
            return;
        };

        let mut watched_any = false;
        for folder in &folders {
            if folder.exists() && watcher.watch(folder, RecursiveMode::Recursive).is_ok() {
                watched_any = true;
            }
        }

        if !watched_any && !folders.is_empty() {
            run_stat_fallback(&folders, &stop_clone, on_change);
            return;
        }

        let mut last_trigger: Option<Instant> = None;
        let mut pending: Option<(Instant, Changed)> = None;

        while !stop_clone.load(Ordering::SeqCst) {
            if let Some((first_pending, _)) = &pending {
                let now = Instant::now();
                let earliest_allowed = match last_trigger {
                    Some(last) => last + Duration::from_secs(5),
                    None => now,
                };
                let deadline = *first_pending + Duration::from_secs(5);
                let debounce = now + Duration::from_millis(200);
                let target_trigger = earliest_allowed.max(deadline.min(debounce));

                if now >= target_trigger {
                    if let Some((_, changed)) = pending.take() {
                        on_change(changed);
                    }
                    last_trigger = Some(Instant::now());
                    continue;
                }

                let wait_duration = target_trigger.saturating_duration_since(now);
                match rx.recv_timeout(wait_duration) {
                    Ok(event) => {
                        if let Some((_, changed)) = &mut pending {
                            changed.note(event);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some((_, changed)) = pending.take() {
                            on_change(changed);
                        }
                        last_trigger = Some(Instant::now());
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else {
                match rx.recv() {
                    Ok(event) => {
                        if stop_clone.load(Ordering::SeqCst) {
                            break;
                        }
                        pending = Some((Instant::now(), Changed::from_event(event)));
                    }
                    Err(_) => break,
                }
            }
        }
    });

    WatchHandle {
        stop,
        notify_tx: Some(tx_for_handle),
        join_handle: Some(join_handle),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{EventKind, Flag, ModifyKind};

    fn modified(path: &str) -> Event {
        Event::new(EventKind::Modify(ModifyKind::Any)).add_path(PathBuf::from(path))
    }

    #[test]
    fn events_between_ticks_add_up_to_their_paths() {
        let mut changed = Changed::from_event(Ok(modified("/a")));
        changed.note(Ok(modified("/b")));
        changed.note(Ok(modified("/a")));

        assert_eq!(
            changed,
            Changed::paths([PathBuf::from("/a"), PathBuf::from("/b")])
        );
    }

    #[test]
    fn a_rescan_event_or_one_without_paths_means_everything() {
        let mut rescan = Changed::from_event(Ok(modified("/a")));
        rescan.note(Ok(modified("/b").set_flag(Flag::Rescan)));
        let mut bare = Changed::from_event(Ok(modified("/a")));
        bare.note(Ok(Event::new(EventKind::Any)));

        assert_eq!(rescan, Changed::Everything);
        assert_eq!(bare, Changed::Everything);
    }

    #[test]
    fn a_watcher_error_means_everything() {
        let mut changed = Changed::from_event(Ok(modified("/a")));
        changed.note(Err(notify::Error::generic("lost events")));

        assert_eq!(changed, Changed::Everything);
    }

    #[test]
    fn too_many_paths_mean_everything() {
        let changed = Changed::paths((0..=MOST_PATHS).map(|n| PathBuf::from(format!("/f{n}"))));

        assert_eq!(changed, Changed::Everything);
    }

    #[test]
    fn everything_absorbs_paths_on_either_side() {
        let mut left = Changed::Everything;
        left.merge(Changed::paths([PathBuf::from("/a")]));
        let mut right = Changed::paths([PathBuf::from("/a")]);
        right.merge(Changed::Everything);

        assert_eq!(left, Changed::Everything);
        assert_eq!(right, Changed::Everything);
    }
}
