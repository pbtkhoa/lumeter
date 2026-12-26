#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]

mod otel;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use fakelog::answer::AgentTotals;
use fakelog::claude::{self, Context, Prompt};
use fakelog::codex::Thread;
use fakelog::lines::LineFile;
use fakelog::shape;
use fakelog::time::day_path;
use fakelog::writer::Writer;
use fakelog::{ANSWER_FILE, antigravity, codex};
use lumeter::model::Agent;
use serde_json::json;

pub use otel::post_batch;

pub const DEFAULT_SEED: u64 = 0x5245_504C_4159_0001;
pub const CLAUDE_SESSIONS: usize = 3;
pub const CLAUDE_BYTES_PER_MINUTE: u64 = 90 * 1024;
const TICKS_PER_TURN: u64 = 24;
const CWD: &str = "/home/dev/replay";
const MIN_RESPONSE_TEXT: usize = 40;

pub struct Options {
    pub home: PathBuf,
    pub seed: u64,
    pub tick_seconds: u64,
    pub otel: bool,
}

struct Transcript {
    path: PathBuf,
    owed_bytes: i64,
}

struct ClaudeLive {
    session_id: String,
    version: &'static str,
    model: &'static str,
    main: Transcript,
    subagent: Transcript,
    agent_id: String,
    prompt_id: String,
    prompt_index: u64,
    pid_file: PathBuf,
}

impl ClaudeLive {
    fn context(&self, subagent: bool) -> Context<'_> {
        Context {
            session_id: &self.session_id,
            cwd: CWD,
            version: self.version,
            agent_id: subagent.then_some(self.agent_id.as_str()),
        }
    }

    fn prompt(&self) -> Prompt<'_> {
        Prompt {
            id: &self.prompt_id,
            index: self.prompt_index,
        }
    }

    fn transcript(&mut self, subagent: bool) -> &mut Transcript {
        if subagent {
            &mut self.subagent
        } else {
            &mut self.main
        }
    }
}

struct CodexLive {
    thread: String,
    path: PathBuf,
    turn: u64,
}

impl CodexLive {
    fn turn_id(&self) -> String {
        format!("t{}", self.turn)
    }
}

struct AntigravityLive {
    path: PathBuf,
    step_index: u64,
}

pub struct Replay {
    home: PathBuf,
    writer: Writer,
    tick_bytes: u64,
    otel: bool,
    ticks: u64,
    claude: Vec<ClaudeLive>,
    codex: CodexLive,
    antigravity: AntigravityLive,
    totals: BTreeMap<String, AgentTotals>,
}

#[derive(Debug, Default)]
pub struct Tick {
    pub otel_batch: Option<String>,
}

fn check_home(home: &Path) -> Result<()> {
    if home.join(ANSWER_FILE).is_file() {
        return Ok(());
    }
    if home.exists() && fs::read_dir(home)?.next().is_some() {
        bail!(
            "{} holds no {ANSWER_FILE}, so it is not a fakelog HOME; replay only writes into one, or into an empty folder",
            home.display()
        );
    }
    fs::create_dir_all(home)?;
    Ok(())
}

impl Replay {
    pub fn start(options: &Options, now_ms: i64) -> Result<Self> {
        check_home(&options.home)?;
        let mut writer = Writer::new(options.seed);
        let claude_dir = options.home.join(".claude");
        let folder = claude_dir
            .join("projects")
            .join(claude::project_folder_name(CWD));
        let mut claude = Vec::with_capacity(CLAUDE_SESSIONS);
        for n in 0..CLAUDE_SESSIONS {
            let session_id = writer.uuid();
            let agent_id = writer.rng.hex(17);
            claude.push(ClaudeLive {
                main: Transcript {
                    path: folder.join(format!("{session_id}.jsonl")),
                    owed_bytes: 0,
                },
                subagent: Transcript {
                    path: folder
                        .join(&session_id)
                        .join("subagents")
                        .join(format!("agent-{agent_id}.jsonl")),
                    owed_bytes: 0,
                },
                version: claude::VERSIONS[n % claude::VERSIONS.len()],
                model: claude::MAIN_MODELS[n % claude::MAIN_MODELS.len()],
                pid_file: claude_dir.join("sessions").join(format!("replay-{n}.json")),
                prompt_id: String::new(),
                prompt_index: 0,
                session_id,
                agent_id,
            });
        }
        let thread = writer.uuid();
        let codex = CodexLive {
            path: options
                .home
                .join(".codex")
                .join("sessions")
                .join(day_path(now_ms))
                .join(codex::file_name(now_ms, &thread)),
            thread,
            turn: 0,
        };
        let workspace = antigravity::Workspace {
            session_id: writer.uuid(),
            cwd: CWD.to_string(),
        };
        let app = options.home.join(".gemini").join("antigravity");
        let antigravity = AntigravityLive {
            path: antigravity::transcript_path(&app, &workspace.session_id),
            step_index: 0,
        };
        antigravity::write_version(&options.home.join(".gemini"))?;
        antigravity::write_summaries(&app, &[workspace])?;

        let mut replay = Self {
            home: options.home.clone(),
            writer,
            tick_bytes: CLAUDE_BYTES_PER_MINUTE * options.tick_seconds.max(1) / 60,
            otel: options.otel,
            ticks: 0,
            claude,
            codex,
            antigravity,
            totals: BTreeMap::new(),
        };
        replay.start_files(now_ms)?;
        Ok(replay)
    }

    fn agent(&mut self, agent: Agent) -> &mut AgentTotals {
        self.totals.entry(agent.as_str().to_string()).or_default()
    }

    fn start_files(&mut self, now_ms: i64) -> Result<()> {
        for n in 0..self.claude.len() {
            let live = &self.claude[n];
            let pid_file = json!({
                "pid": std::process::id(), "sessionId": live.session_id, "cwd": CWD,
                "status": "busy", "kind": "interactive", "entrypoint": "cli",
                "version": live.version, "startedAt": now_ms, "updatedAt": now_ms,
            });
            if let Some(parent) = live.pid_file.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&live.pid_file, pid_file.to_string())?;
            self.claude_turn(n, now_ms)?;
        }
        let mut file = LineFile::append(&self.codex.path)?;
        file.line(
            &codex::session_meta(now_ms, &self.codex.thread, CWD),
            now_ms,
        )?;
        file.finish()?;
        self.codex_turn(now_ms)?;
        self.antigravity_turn(now_ms)?;
        self.agent(Agent::ClaudeCode).sessions += CLAUDE_SESSIONS as u64;
        self.agent(Agent::CodexCli).sessions += 1;
        self.agent(Agent::Antigravity).sessions += 1;
        Ok(())
    }

    #[must_use]
    pub fn totals(&self) -> &BTreeMap<String, AgentTotals> {
        &self.totals
    }

    #[must_use]
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn tick(&mut self, now_ms: i64) -> Result<Tick> {
        self.ticks += 1;
        let new_turn = self.ticks.is_multiple_of(TICKS_PER_TURN);
        let main_bytes = (self.tick_bytes as f64 * (1.0 - shape::SUBAGENT_SHARE)) as i64;
        let subagent_bytes = self.tick_bytes as i64 - main_bytes;
        let mut records = Vec::new();
        for n in 0..self.claude.len() {
            if new_turn {
                self.claude_turn(n, now_ms)?;
            }
            records.push(self.claude_append(n, false, now_ms, main_bytes)?);
            records.push(self.claude_append(n, true, now_ms, subagent_bytes)?);
        }
        if new_turn {
            self.codex_turn(now_ms)?;
            self.antigravity_turn(now_ms)?;
        }
        self.codex_tick(now_ms)?;
        self.antigravity_tick(now_ms)?;
        Ok(Tick {
            otel_batch: self.otel.then(|| otel::batch(&records)),
        })
    }

    pub fn stop(self) -> Result<()> {
        for live in &self.claude {
            if live.pid_file.exists() {
                fs::remove_file(&live.pid_file)?;
            }
        }
        Ok(())
    }

    fn claude_turn(&mut self, n: usize, now_ms: i64) -> Result<()> {
        let prompt_id = self.writer.uuid();
        let text = self.writer.prompt_text();
        let live = &mut self.claude[n];
        if !live.prompt_id.is_empty() {
            live.prompt_index += 1;
        }
        live.prompt_id = prompt_id;
        let live = &self.claude[n];
        for subagent in [false, true] {
            let path = if subagent {
                &live.subagent.path
            } else {
                &live.main.path
            };
            let mut file = LineFile::append(path)?;
            let prompt_line = live.context(subagent).prompt(now_ms, &live.prompt(), &text);
            file.line(&prompt_line, now_ms)?;
            file.finish()?;
        }
        self.agent(Agent::ClaudeCode).turns += 1;
        Ok(())
    }

    fn claude_append(
        &mut self,
        n: usize,
        subagent: bool,
        now_ms: i64,
        tick_bytes: i64,
    ) -> Result<otel::Record> {
        let transcript = self.claude[n].transcript(subagent);
        transcript.owed_bytes += tick_bytes;
        let owed = transcript.owed_bytes.max(0) as u64;
        let live = &self.claude[n];
        let path = if subagent {
            &live.subagent.path
        } else {
            &live.main.path
        };
        let model = if subagent {
            claude::SUBAGENT_MODELS[0]
        } else {
            live.model
        };
        let ctx = live.context(subagent);
        let mut file = LineFile::append(path)?;
        let max_text = (owed as usize / 2).max(MIN_RESPONSE_TEXT);
        let written = self
            .writer
            .claude_response(&mut file, &ctx, model, now_ms, max_text)?;
        self.writer
            .claude_fill(&mut file, &ctx, &live.prompt(), now_ms, owed)?;
        let record = otel::Record {
            session_id: live.session_id.clone(),
            prompt_id: live.prompt_id.clone(),
            request_id: written.request_id,
            model: model.to_string(),
            agent_id: subagent.then(|| live.agent_id.clone()),
            at_ms: now_ms,
            tokens: written.tokens,
        };
        let bytes = file.finish()?;
        self.claude[n].transcript(subagent).owed_bytes -= bytes as i64;
        self.agent(Agent::ClaudeCode).request(model, written.tokens);
        Ok(record)
    }

    fn codex_turn(&mut self, now_ms: i64) -> Result<()> {
        let mut file = LineFile::append(&self.codex.path)?;
        if self.codex.turn > 0 {
            file.line(&codex::task_complete(now_ms, &self.codex.turn_id()), now_ms)?;
        }
        self.codex.turn += 1;
        let turn = self.codex.turn_id();
        file.line(&codex::task_started(now_ms, &turn), now_ms)?;
        file.line(
            &codex::turn_context(now_ms, &turn, codex::MAIN_MODEL, CWD),
            now_ms,
        )?;
        let text = self.writer.prompt_text();
        file.line(&codex::user_message(now_ms, &text), now_ms)?;
        file.finish()?;
        self.agent(Agent::CodexCli).turns += 1;
        Ok(())
    }

    fn codex_tick(&mut self, now_ms: i64) -> Result<()> {
        let turn = self.codex.turn_id();
        let thread = Thread {
            id: &self.codex.thread,
            turn: &turn,
            root_turn: &turn,
            model: codex::MAIN_MODEL,
        };
        let mut file = LineFile::append(&self.codex.path)?;
        let tokens = codex::write_response(&mut self.writer, &mut file, now_ms, &thread)?;
        file.finish()?;
        self.agent(Agent::CodexCli)
            .request(codex::MAIN_MODEL, tokens);
        Ok(())
    }

    fn antigravity_turn(&mut self, now_ms: i64) -> Result<()> {
        let text = self.writer.prompt_text();
        let mut file = LineFile::append(&self.antigravity.path)?;
        file.line(
            &antigravity::prompt(now_ms, self.antigravity.step_index, &text),
            now_ms,
        )?;
        file.finish()?;
        self.antigravity.step_index += 1;
        self.agent(Agent::Antigravity).turns += 1;
        Ok(())
    }

    fn antigravity_tick(&mut self, now_ms: i64) -> Result<()> {
        let mut file = LineFile::append(&self.antigravity.path)?;
        let tokens = antigravity::write_model_call(
            &mut self.writer,
            &mut file,
            now_ms,
            self.antigravity.step_index,
            Some(antigravity::APP_MODEL),
        )?;
        file.finish()?;
        self.antigravity.step_index += 2;
        self.agent(Agent::Antigravity)
            .request(antigravity::APP_MODEL, tokens);
        Ok(())
    }
}

#[must_use]
pub fn describe(totals: &BTreeMap<String, AgentTotals>) -> String {
    totals
        .iter()
        .map(|(agent, t)| {
            let output: u64 = t.models.values().map(|m| m.output).sum();
            format!(
                "  {agent}: {} Sessions, {} Turns, {} requests, {output} output tokens",
                t.sessions, t.turns, t.requests
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}
