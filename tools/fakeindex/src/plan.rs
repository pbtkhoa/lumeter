use lumeter::model::{Agent, Usage};

use crate::rng::Rng;
use crate::words;

pub const DAY_MS: i64 = 86_400_000;
pub const DAYS: i64 = 365;
pub const END_MS: i64 = 1_796_050_800_000;
pub const JOURNAL_DAYS: i64 = 30;
pub const LIVE_SESSIONS: usize = 5;
const PROJECT_COUNT: usize = 62;
const MEAN_TURNS_PER_DAY: f64 = 43.0;
const BUSIEST_DAY_TURNS: f64 = 132.0;
const TURNS_PER_SESSION: f64 = 3.9;
const WAITING_GAP_SHARE: f64 = 0.35;
const SUBAGENT_TURN_SHARE: f64 = 0.42;
const BACKGROUND_SESSION_SHARE: f64 = 0.4;

const OPUS: &str = "claude-opus-5-5";
const SONNET: &str = "claude-sonnet-5-5";
const HAIKU: &str = "claude-haiku-5-5";
const HELPER: &str = "claude-haiku-4-5";
const UNKNOWN: &str = "unknown";
const RARE: &[&str] = &[
    "claude-opus-5",
    "claude-haiku-4-5-20251001",
    "claude-fable-5-2",
];
const CODEX_MODEL: &str = "gpt-5.5-codex";
const ANTIGRAVITY_MODEL: &str = "gemini-3-pro";
const SUBFOLDERS: &[&str] = &["packages/core", "apps/web", "docs", "scripts", "crates/cli"];

#[must_use]
pub fn end_day_start_ms() -> i64 {
    END_MS - END_MS.rem_euclid(DAY_MS)
}

#[must_use]
pub fn journal_cutoff_ms() -> i64 {
    end_day_start_ms() - (JOURNAL_DAYS - 1) * DAY_MS
}

pub struct Project {
    pub folder: String,
    pub root: Option<String>,
    pub is_protected: bool,
}

pub struct Request {
    pub at: i64,
    pub usage: Usage,
}

pub struct Tracker {
    pub model: &'static str,
    pub is_subagent: bool,
    pub requests: Vec<Request>,
}

pub struct Turn {
    pub index: usize,
    pub prompt_id: String,
    pub prompt_at: i64,
    pub prompt_line: String,
    pub trackers: Vec<Tracker>,
}

impl Turn {
    #[must_use]
    pub fn end(&self) -> i64 {
        self.trackers
            .iter()
            .flat_map(|t| t.requests.iter().map(|r| r.at))
            .max()
            .unwrap_or(self.prompt_at)
    }
}

pub struct BackgroundRun {
    pub at: i64,
    pub model: &'static str,
    pub usage: Usage,
}

pub struct Session {
    pub id: String,
    pub agent: Agent,
    pub project: usize,
    pub cwd: String,
    pub turns: Vec<Turn>,
    pub background: Vec<BackgroundRun>,
}

impl Session {
    #[must_use]
    pub fn start(&self) -> i64 {
        self.turns.first().map_or(0, |t| t.prompt_at)
    }

    #[must_use]
    pub fn end(&self) -> i64 {
        self.turns.iter().map(Turn::end).max().unwrap_or(0)
    }
}

pub struct Planner {
    rng: Rng,
    pub projects: Vec<Project>,
    project_weights: Vec<f64>,
    day_turns: Vec<usize>,
}

impl Planner {
    #[must_use]
    pub fn new(seed: u64, scale: u32) -> Self {
        let mut rng = Rng::new(seed);
        let projects = make_projects(&mut rng);
        let project_weights = (1..=projects.len())
            .map(|rank| 1.0 / (rank as f64).powf(1.1))
            .collect();
        let day_turns = make_day_turns(&mut rng, f64::from(scale));
        Self {
            rng,
            projects,
            project_weights,
            day_turns,
        }
    }

    #[must_use]
    pub fn day_start_ms(day: i64) -> i64 {
        end_day_start_ms() - (DAYS - 1 - day) * DAY_MS
    }

    pub fn sessions_for_day(&mut self, day: i64) -> Vec<Session> {
        let turns = self.day_turns[usize::try_from(day).unwrap_or_default()];
        let session_count = ((turns as f64 / TURNS_PER_SESSION).round() as usize).clamp(1, turns);
        let weights: Vec<f64> = (0..session_count)
            .map(|_| self.rng.log_normal(1.0, 0.9))
            .collect();
        let mut per_session = vec![1usize; session_count];
        for _ in session_count..turns {
            per_session[self.rng.weighted(&weights)] += 1;
        }
        let day_start = Self::day_start_ms(day);
        let is_last_day = day == DAYS - 1;
        let latest_start = if is_last_day {
            END_MS - 3 * 3_600_000
        } else {
            day_start + 15 * 3_600_000
        };
        let mut sessions: Vec<Session> = per_session
            .into_iter()
            .map(|turn_count| {
                let start = self.rng.between(
                    day_start + 3_600_000,
                    latest_start.max(day_start + 3_600_000),
                );
                self.session(start, turn_count)
            })
            .collect();
        if is_last_day {
            for session in &mut sessions {
                truncate_at(session, END_MS - 5_000);
            }
            sessions.retain(|s| !s.turns.is_empty());
        }
        sessions
    }

    fn session(&mut self, start: i64, turn_count: usize) -> Session {
        let agent = match self.rng.weighted(&[0.85, 0.10, 0.05]) {
            0 => Agent::ClaudeCode,
            1 => Agent::CodexCli,
            _ => Agent::Antigravity,
        };
        let project = self.rng.weighted(&self.project_weights);
        let cwd = {
            let p = &self.projects[project];
            if p.root.is_some() && self.rng.chance(0.2) {
                format!("{}/{}", p.folder, self.rng.pick(SUBFOLDERS))
            } else {
                p.folder.clone()
            }
        };
        let main_model = match agent {
            Agent::ClaudeCode => self.claude_main_model(),
            Agent::CodexCli => CODEX_MODEL,
            Agent::Antigravity => ANTIGRAVITY_MODEL,
        };
        let uses_long_cache = self.rng.chance(0.3);
        let mut turns = Vec::with_capacity(turn_count);
        let mut at = start;
        for index in 0..turn_count {
            let turn = self.turn(index, at, agent, main_model, uses_long_cache);
            at = turn.end()
                + self
                    .rng
                    .log_normal(90_000.0, 1.1)
                    .clamp(5_000.0, 10_800_000.0) as i64;
            turns.push(turn);
        }
        let background = if agent == Agent::ClaudeCode && self.rng.chance(BACKGROUND_SESSION_SHARE)
        {
            self.background_runs(&turns, main_model)
        } else {
            Vec::new()
        };
        Session {
            id: self.rng.uuid(),
            agent,
            project,
            cwd,
            turns,
            background,
        }
    }

    fn claude_main_model(&mut self) -> &'static str {
        match self.rng.weighted(&[0.62, 0.22, 0.06, 0.05, 0.05]) {
            0 => OPUS,
            1 => SONNET,
            2 => HAIKU,
            3 => UNKNOWN,
            _ => self.rng.pick(RARE),
        }
    }

    fn turn(
        &mut self,
        index: usize,
        prompt_at: i64,
        agent: Agent,
        main_model: &'static str,
        uses_long_cache: bool,
    ) -> Turn {
        let active_ms = self
            .rng
            .log_normal(300_000.0, 1.3)
            .clamp(15_000.0, 10_800_000.0) as i64;
        let waiting = self.rng.chance(WAITING_GAP_SHARE).then(|| {
            (
                self.rng.between(0, active_ms),
                self.rng.between(360_000, 5_400_000),
            )
        });
        let mut main = Vec::new();
        let mut cursor = prompt_at + self.rng.between(2_000, 8_000);
        let mut worked = 0i64;
        let mut waited = false;
        while worked <= active_ms {
            main.push(Request {
                at: cursor,
                usage: self.main_usage(uses_long_cache),
            });
            let step = self.rng.log_normal(23_000.0, 0.5).clamp(1_000.0, 120_000.0) as i64;
            worked += step;
            cursor += step;
            if let Some((after, gap)) = waiting
                && !waited
                && worked >= after
            {
                cursor += gap;
                waited = true;
            }
        }
        let mut trackers = vec![Tracker {
            model: main_model,
            is_subagent: false,
            requests: main,
        }];
        if agent == Agent::ClaudeCode && self.rng.chance(SUBAGENT_TURN_SHARE) {
            let main_requests: Vec<i64> = trackers[0].requests.iter().map(|r| r.at).collect();
            let turn_model = self.subagent_model(main_model);
            for _ in 0..self.rng.between(1, 4) {
                let start_at = main_requests[self.rng.below((main_requests.len() * 7 / 10).max(1))];
                let length = self
                    .rng
                    .log_normal(900_000.0, 0.9)
                    .clamp(10_000.0, 7_200_000.0) as i64;
                let end_at = start_at + length;
                let model = if self.rng.chance(0.18) {
                    self.subagent_model(main_model)
                } else {
                    turn_model
                };
                let mut requests = Vec::new();
                let mut at = start_at + 1_000;
                while at <= end_at.max(start_at + 1_000) {
                    requests.push(Request {
                        at,
                        usage: self.subagent_usage(),
                    });
                    at += self.rng.log_normal(12_000.0, 0.5).clamp(800.0, 90_000.0) as i64;
                }
                trackers.push(Tracker {
                    model,
                    is_subagent: true,
                    requests,
                });
            }
            let last_subagent = trackers
                .iter()
                .skip(1)
                .filter_map(|t| t.requests.last().map(|r| r.at))
                .max()
                .unwrap_or(prompt_at);
            if last_subagent > trackers[0].requests.last().map_or(prompt_at, |r| r.at) {
                let usage = self.main_usage(uses_long_cache);
                trackers[0].requests.push(Request {
                    at: last_subagent + self.rng.between(2_000, 20_000),
                    usage,
                });
            }
        }
        Turn {
            index,
            prompt_id: self.rng.uuid(),
            prompt_at,
            prompt_line: words::prompt_line(&mut self.rng),
            trackers,
        }
    }

    fn subagent_model(&mut self, main_model: &'static str) -> &'static str {
        match self.rng.weighted(&[0.4, 0.35, 0.25]) {
            0 => HAIKU,
            1 => SONNET,
            _ => main_model,
        }
    }

    fn main_usage(&mut self, uses_long_cache: bool) -> Usage {
        let cache_read = if self.rng.chance(0.003) {
            self.rng.between(205_000, 600_000) as u64
        } else {
            self.rng.log_normal(42_000.0, 0.55).min(195_000.0) as u64
        };
        let cache_write = self.rng.log_normal(1_500.0, 0.9).min(60_000.0) as u64;
        Usage {
            input_tokens: self.rng.between(1, 80) as u64,
            output_tokens: self.rng.log_normal(280.0, 0.9).min(32_000.0) as u64,
            cache_read_tokens: cache_read,
            cache_creation_5m: if uses_long_cache { 0 } else { cache_write },
            cache_creation_1h: if uses_long_cache { cache_write } else { 0 },
        }
    }

    fn subagent_usage(&mut self) -> Usage {
        Usage {
            input_tokens: self.rng.between(1, 120) as u64,
            output_tokens: self.rng.log_normal(350.0, 0.8).min(32_000.0) as u64,
            cache_read_tokens: self.rng.log_normal(5_000.0, 0.6).min(150_000.0) as u64,
            cache_creation_5m: self.rng.log_normal(1_500.0, 0.8).min(60_000.0) as u64,
            cache_creation_1h: 0,
        }
    }

    fn background_runs(&mut self, turns: &[Turn], main_model: &'static str) -> Vec<BackgroundRun> {
        (0..self.rng.between(1, 2))
            .map(|_| {
                let after = turns[self.rng.below(turns.len())].end();
                let compacting = self.rng.chance(0.3);
                BackgroundRun {
                    at: after + self.rng.between(5_000, 60_000),
                    model: if compacting { main_model } else { HELPER },
                    usage: Usage {
                        input_tokens: self.rng.between(200, 4_000) as u64,
                        output_tokens: self.rng.log_normal(800.0, 0.7).min(16_000.0) as u64,
                        cache_read_tokens: if compacting {
                            self.rng.log_normal(90_000.0, 0.5).min(190_000.0) as u64
                        } else {
                            0
                        },
                        cache_creation_5m: 0,
                        cache_creation_1h: 0,
                    },
                }
            })
            .filter(|run| run.at < END_MS)
            .collect()
    }
}

fn truncate_at(session: &mut Session, limit: i64) {
    session.turns.retain(|t| t.prompt_at < limit);
    for turn in &mut session.turns {
        for tracker in &mut turn.trackers {
            tracker.requests.retain(|r| r.at < limit);
        }
        turn.trackers.retain(|t| !t.requests.is_empty());
    }
    session.turns.retain(|t| !t.trackers.is_empty());
    session.background.retain(|run| run.at < limit);
}

fn make_projects(rng: &mut Rng) -> Vec<Project> {
    let names = words::project_names(rng, PROJECT_COUNT);
    names
        .into_iter()
        .enumerate()
        .map(|(index, name)| match index % 31 {
            7 => Project {
                folder: format!("/home/fake/Documents/{name}"),
                root: Some(format!("/home/fake/Documents/{name}")),
                is_protected: true,
            },
            3 | 11 | 19 => Project {
                folder: format!("/home/fake/scratch/{name}"),
                root: None,
                is_protected: false,
            },
            _ => Project {
                folder: format!("/home/fake/src/{name}"),
                root: Some(format!("/home/fake/src/{name}")),
                is_protected: false,
            },
        })
        .collect()
}

fn make_day_turns(rng: &mut Rng, scale: f64) -> Vec<usize> {
    let raw: Vec<f64> = (0..DAYS)
        .map(|day| {
            let weekday = (Planner::day_start_ms(day).div_euclid(DAY_MS) + 3).rem_euclid(7);
            let base = if weekday >= 5 { 0.35 } else { 1.0 };
            base * rng.log_normal(1.0, 0.45)
        })
        .collect();
    let mean = raw.iter().sum::<f64>() / raw.len() as f64;
    let busiest = raw
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(0, |(index, _)| index);
    raw.iter()
        .enumerate()
        .map(|(index, value)| {
            let turns = if index == busiest {
                BUSIEST_DAY_TURNS
            } else {
                (value / mean * MEAN_TURNS_PER_DAY).min(BUSIEST_DAY_TURNS - 1.0)
            };
            ((turns * scale).round() as usize).max(1)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fingerprint(sessions: &[Session]) -> Vec<(String, usize, i64)> {
        sessions
            .iter()
            .map(|s| (s.id.clone(), s.turns.len(), s.end()))
            .collect()
    }

    #[test]
    fn the_same_seed_plans_the_same_days() {
        let mut first = Planner::new(11, 1);
        let mut second = Planner::new(11, 1);
        for day in 0..5 {
            assert_eq!(
                fingerprint(&first.sessions_for_day(day)),
                fingerprint(&second.sessions_for_day(day))
            );
        }
    }

    #[test]
    fn the_last_day_ends_before_the_fixed_now() {
        let mut planner = Planner::new(3, 1);
        let last_day = planner.sessions_for_day(DAYS - 1);
        assert!(!last_day.is_empty());
        assert!(last_day.iter().all(|s| s.end() < END_MS));
        assert!(
            last_day
                .iter()
                .all(|s| s.start() >= Planner::day_start_ms(DAYS - 1))
        );
    }

    #[test]
    fn three_times_the_scale_plans_about_three_times_the_turns() {
        let turns = |scale| -> usize {
            make_day_turns(&mut Rng::new(5), f64::from(scale))
                .iter()
                .sum()
        };
        let ratio = turns(3) as f64 / turns(1) as f64;
        assert!((2.9..=3.1).contains(&ratio), "{ratio}");
    }
}
