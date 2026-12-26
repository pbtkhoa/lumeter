use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use fakeindex::project_names;
use lumeter::model::Agent;
use lumeter::price::PriceTable;

use crate::answer::{Answer, Tokens};
use crate::claude::{self, BACKGROUND_MODEL, Context, Prompt};
use crate::codex::Thread;
use crate::lines::LineFile;
use crate::shape;
use crate::time::{date, day_path, iso_ms};
use crate::writer::Writer;
use crate::{antigravity, codex};

pub const ANSWER_FILE: &str = "answer.json";
pub const DEFAULT_SEED: u64 = 0x4641_4B45_4C4F_4731;
const DAY_MS: i64 = 86_400_000;
const PROJECTS: usize = 12;

#[derive(Default)]
struct PricedUsage {
    tokens: Tokens,
    cost_usd: f64,
}

#[derive(Default)]
struct SessionUsage(BTreeMap<String, PricedUsage>);

impl SessionUsage {
    fn add(&mut self, model: &str, tokens: Tokens, at: i64) {
        let cost = PriceTable::embedded()
            .calculate_request_cost(model, &date(at), &tokens.into())
            .unwrap_or(0.0);
        let entry = self.0.entry(model.to_string()).or_default();
        entry.tokens += tokens;
        entry.cost_usd += cost;
    }

    fn cost_state(&self, at: i64) -> String {
        let models = self
            .0
            .iter()
            .map(|(model, u)| (model.clone(), (u.tokens, u.cost_usd)))
            .collect();
        claude::cost_state(at, &models)
    }
}

pub struct Config {
    pub out: PathBuf,
    pub target_bytes: u64,
    pub seed: u64,
    pub end_ms: i64,
}

pub fn generate(config: &Config) -> Result<Answer> {
    prepare_out(&config.out)?;
    let mut writer = Writer::new(config.seed);
    let cwds = project_names(&mut writer.rng, PROJECTS)
        .into_iter()
        .map(|name| format!("/home/dev/{name}"))
        .collect();
    let mut generator = Generator {
        home: config.out.clone(),
        writer,
        cwds,
        start_ms: config.end_ms - shape::DAYS * DAY_MS,
        end_ms: config.end_ms,
        answer: Answer {
            seed: config.seed,
            target_bytes: config.target_bytes,
            end: iso_ms(config.end_ms),
            ..Answer::default()
        },
    };
    let other = ((config.target_bytes as f64 * shape::OTHER_AGENT_SHARE) as u64).max(64 * 1024);
    generator.claude(config.target_bytes.saturating_sub(2 * other))?;
    generator.codex(other)?;
    generator.antigravity(other)?;
    fs::write(
        config.out.join(ANSWER_FILE),
        serde_json::to_string_pretty(&generator.answer)?,
    )?;
    Ok(generator.answer)
}

fn prepare_out(out: &Path) -> Result<()> {
    if out.join(ANSWER_FILE).is_file() {
        fs::remove_dir_all(out)?;
    } else if out.exists() && fs::read_dir(out)?.next().is_some() {
        bail!(
            "{} is not empty and holds no {ANSWER_FILE}, so it was not written by fakelog; pick an empty folder",
            out.display()
        );
    }
    fs::create_dir_all(out)?;
    Ok(())
}

struct TurnPlan {
    prompt_id: String,
    index: u64,
    start_ms: i64,
    end_ms: i64,
    gap_ms: i64,
    responses: u64,
    bytes: u64,
}

impl TurnPlan {
    fn prompt(&self) -> Prompt<'_> {
        Prompt {
            id: &self.prompt_id,
            index: self.index,
        }
    }
}

struct Generator {
    home: PathBuf,
    writer: Writer,
    cwds: Vec<String>,
    start_ms: i64,
    end_ms: i64,
    answer: Answer,
}

impl Generator {
    fn start_for(&mut self, span_ms: i64) -> i64 {
        let latest = (self.end_ms - span_ms).max(self.start_ms);
        self.writer.rng.between(self.start_ms, latest)
    }

    fn at(&self, ms: i64) -> i64 {
        ms.min(self.end_ms)
    }

    fn cwd(&mut self) -> String {
        self.writer.rng.pick(&self.cwds).clone()
    }

    fn claude(&mut self, budget: u64) -> Result<()> {
        let projects = self.home.join(".claude").join("projects");
        let mut written = 0;
        while written < budget {
            written += self.claude_session(&projects, budget - written)?;
        }
        Ok(())
    }

    fn plan_turns(&mut self, main_bytes: u64) -> Vec<TurnPlan> {
        let rng = &mut self.writer.rng;
        let count = shape::turns(rng);
        let responses = shape::responses_for(main_bytes).max(count as u64);
        let weights = shape::weights(rng, count, 1.0);
        let per_turn = shape::split(responses, &weights, 1);
        let bytes = shape::split(main_bytes, &weights, 1);
        let mut offset = 0;
        let mut turns = Vec::with_capacity(count);
        for (index, (responses, bytes)) in per_turn.into_iter().zip(bytes).enumerate() {
            let gap_ms = shape::response_gap_ms(rng);
            let span = gap_ms * (responses as i64 + 1);
            turns.push(TurnPlan {
                prompt_id: rng.uuid(),
                index: index as u64,
                start_ms: offset,
                end_ms: offset + span,
                gap_ms,
                responses,
                bytes,
            });
            offset += span + shape::turn_gap_ms(rng);
        }
        let start = self.start_for(offset);
        for turn in &mut turns {
            turn.start_ms += start;
            turn.end_ms += start;
        }
        turns
    }

    fn claude_session(&mut self, projects: &Path, left: u64) -> Result<u64> {
        let rng = &mut self.writer.rng;
        let main_bytes = shape::main_transcript_bytes(rng, left);
        let subagent_bytes =
            (main_bytes as f64 * shape::SUBAGENT_SHARE / (1.0 - shape::SUBAGENT_SHARE)) as u64;
        let main_model = if rng.chance(0.85) {
            claude::MAIN_MODELS[0]
        } else {
            claude::MAIN_MODELS[1]
        };
        let version = *rng.pick(claude::VERSIONS);
        let turns = self.plan_turns(main_bytes);
        let session_id = self.writer.uuid();
        let cwd = self.cwd();
        let folder = projects.join(claude::project_folder_name(&cwd));
        let mut usage = SessionUsage::default();

        let sizes = shape::subagent_file_sizes(&mut self.writer.rng, subagent_bytes);
        let mut written_subagent = 0;
        for bytes in sizes {
            let rng = &mut self.writer.rng;
            let turn = &turns[rng.below(turns.len())];
            let agent_id = rng.hex(17);
            let model = *rng.pick(claude::SUBAGENT_MODELS);
            let path = folder
                .join(&session_id)
                .join("subagents")
                .join(format!("agent-{agent_id}.jsonl"));
            let ctx = Context {
                session_id: &session_id,
                cwd: &cwd,
                version,
                agent_id: Some(&agent_id),
            };
            written_subagent +=
                self.claude_subagent(&path, &ctx, turn, model, bytes, &mut usage)?;
        }

        let ctx = Context {
            session_id: &session_id,
            cwd: &cwd,
            version,
            agent_id: None,
        };
        let mut file = LineFile::create(&folder.join(format!("{session_id}.jsonl")))?;
        for turn in &turns {
            let text = self.writer.prompt_text();
            let at = self.at(turn.start_ms);
            file.line(&ctx.prompt(at, &turn.prompt(), &text), at)?;
            let base = file.bytes();
            for r in 1..=turn.responses {
                let at = self.at(turn.start_ms + turn.gap_ms * r as i64);
                self.claude_response(&mut file, &ctx, main_model, at, &mut usage)?;
                let goal = base + turn.bytes * r / turn.responses;
                self.writer
                    .claude_fill(&mut file, &ctx, &turn.prompt(), at, goal)?;
            }
        }
        let end = self.at(turns.last().map_or(self.end_ms, |t| t.end_ms) + 1000);
        if self.writer.rng.chance(shape::COST_STATE_SHARE) {
            self.claude_background(&mut usage, end);
            file.line(&usage.cost_state(end), end)?;
        }
        let written_main = file.finish()?;

        let totals = self.answer.agent(Agent::ClaudeCode.as_str());
        totals.sessions += 1;
        totals.turns += turns.len() as u64;
        self.answer.bytes.claude_main += written_main;
        self.answer.bytes.claude_subagent += written_subagent;
        Ok(written_main + written_subagent)
    }

    fn claude_subagent(
        &mut self,
        path: &Path,
        ctx: &Context<'_>,
        turn: &TurnPlan,
        model: &str,
        bytes: u64,
        usage: &mut SessionUsage,
    ) -> Result<u64> {
        let mut file = LineFile::create(path)?;
        let responses = shape::responses_for(bytes);
        let gap = ((turn.end_ms - turn.start_ms) / (responses as i64 + 2)).max(1);
        let text = self.writer.prompt_text();
        let at = self.at(turn.start_ms + gap / 2);
        file.line(&ctx.prompt(at, &turn.prompt(), &text), at)?;
        for r in 1..=responses {
            let at = self.at(turn.start_ms + gap * r as i64);
            self.claude_response(&mut file, ctx, model, at, usage)?;
            self.writer
                .claude_fill(&mut file, ctx, &turn.prompt(), at, bytes * r / responses)?;
        }
        file.finish()
    }

    fn claude_response(
        &mut self,
        file: &mut LineFile,
        ctx: &Context<'_>,
        model: &str,
        at: i64,
        usage: &mut SessionUsage,
    ) -> Result<()> {
        let written = self
            .writer
            .claude_response(file, ctx, model, at, usize::MAX)?;
        usage.add(model, written.tokens, at);
        self.answer
            .agent(Agent::ClaudeCode.as_str())
            .request(model, written.tokens);
        Ok(())
    }

    fn claude_background(&mut self, usage: &mut SessionUsage, at: i64) {
        if self.writer.rng.chance(shape::BACKGROUND_SHARE) {
            let background = shape::background_tokens(&mut self.writer.rng);
            usage.add(BACKGROUND_MODEL, background, at);
            self.answer
                .agent(Agent::ClaudeCode.as_str())
                .background(BACKGROUND_MODEL, background);
        }
    }

    fn codex(&mut self, budget: u64) -> Result<()> {
        let sessions = self.home.join(".codex").join("sessions");
        let mut written = 0;
        let mut count = 0;
        while written < budget || count < shape::OTHER_AGENT_MIN_SESSIONS {
            written += self.codex_session(&sessions)?;
            count += 1;
        }
        self.answer.bytes.codex = written;
        Ok(())
    }

    fn codex_session(&mut self, sessions: &Path) -> Result<u64> {
        let thread = self.writer.uuid();
        let cwd = self.cwd();
        let start = self.start_for(3 * 3_600_000);
        let turns = self.writer.rng.between(1, 4) as u64;
        let path = sessions
            .join(day_path(start))
            .join(codex::file_name(start, &thread));
        let mut file = LineFile::create(&path)?;
        let mut at = start;
        file.line(&codex::session_meta(at, &thread, &cwd), at)?;
        let mut spawned = None;
        for t in 1..=turns {
            let turn = format!("t{t}");
            at += shape::turn_gap_ms(&mut self.writer.rng).min(1_800_000);
            file.line(&codex::task_started(at, &turn), at)?;
            file.line(&codex::turn_context(at, &turn, codex::MAIN_MODEL, &cwd), at)?;
            let text = self.writer.prompt_text();
            file.line(&codex::user_message(at, &text), at)?;
            for _ in 0..self.writer.rng.between(2, 12) {
                at += shape::response_gap_ms(&mut self.writer.rng);
                let record = Thread {
                    id: &thread,
                    turn: &turn,
                    root_turn: &turn,
                    model: codex::MAIN_MODEL,
                };
                self.codex_response(&mut file, at, &record)?;
            }
            if t == 1 && self.writer.rng.chance(0.3) {
                spawned = Some((turn.clone(), at));
            }
            file.line(&codex::task_complete(at, &turn), at)?;
        }
        let mut written = file.finish()?;
        let totals = self.answer.agent(Agent::CodexCli.as_str());
        totals.sessions += 1;
        totals.turns += turns;
        if let Some((root_turn, at)) = spawned {
            written += self.codex_subagent(sessions, &thread, &root_turn, &cwd, at)?;
        }
        Ok(written)
    }

    fn codex_subagent(
        &mut self,
        sessions: &Path,
        root: &str,
        root_turn: &str,
        cwd: &str,
        mut at: i64,
    ) -> Result<u64> {
        let child = self.writer.uuid();
        let path = sessions
            .join(day_path(at))
            .join(codex::file_name(at, &child));
        let mut file = LineFile::create(&path)?;
        file.line(&codex::subagent_meta(at, &child, root, cwd), at)?;
        file.line(&codex::task_started(at, "c1"), at)?;
        file.line(
            &codex::turn_context(at, "c1", codex::SUBAGENT_MODEL, cwd),
            at,
        )?;
        let text = self.writer.prompt_text();
        file.line(&codex::user_message(at, &text), at)?;
        for _ in 0..self.writer.rng.between(2, 6) {
            at += shape::response_gap_ms(&mut self.writer.rng);
            let record = Thread {
                id: &child,
                turn: "c1",
                root_turn,
                model: codex::SUBAGENT_MODEL,
            };
            self.codex_response(&mut file, at, &record)?;
        }
        file.line(&codex::task_complete(at, "c1"), at)?;
        file.finish()
    }

    fn codex_response(&mut self, file: &mut LineFile, at: i64, thread: &Thread<'_>) -> Result<()> {
        let tokens = codex::write_response(&mut self.writer, file, at, thread)?;
        self.answer
            .agent(Agent::CodexCli.as_str())
            .request(thread.model, tokens);
        Ok(())
    }

    fn antigravity(&mut self, budget: u64) -> Result<()> {
        let gemini = self.home.join(".gemini");
        antigravity::write_version(&gemini)?;
        let app = gemini.join("antigravity");
        let cli = gemini.join("antigravity-cli");
        let mut app_sessions = Vec::new();
        let mut cli_sessions = Vec::new();
        let mut written = 0;
        let mut count = 0;
        while written < budget || count < shape::OTHER_AGENT_MIN_SESSIONS {
            let in_app = count % 2 == 0;
            let folder = if in_app { &app } else { &cli };
            let model = in_app.then_some(antigravity::APP_MODEL);
            let session = antigravity::Workspace {
                session_id: self.writer.uuid(),
                cwd: self.cwd(),
            };
            written += self.antigravity_session(folder, &session.session_id, model)?;
            if in_app {
                app_sessions.push(session);
            } else {
                cli_sessions.push(session);
            }
            count += 1;
        }
        antigravity::write_summaries(&app, &app_sessions)?;
        antigravity::write_summaries(&cli, &cli_sessions)?;
        self.answer.bytes.antigravity = written;
        Ok(())
    }

    fn antigravity_session(
        &mut self,
        folder: &Path,
        session_id: &str,
        model: Option<&str>,
    ) -> Result<u64> {
        let mut file = LineFile::create(&antigravity::transcript_path(folder, session_id))?;
        let mut at = self.start_for(3 * 3_600_000);
        let mut step = 0;
        let turns = self.writer.rng.between(1, 5) as u64;
        for _ in 0..turns {
            at += shape::turn_gap_ms(&mut self.writer.rng).min(1_800_000);
            let text = self.writer.prompt_text();
            file.line(&antigravity::prompt(at, step, &text), at)?;
            step += 1;
            for _ in 0..self.writer.rng.between(1, 10) {
                at += shape::response_gap_ms(&mut self.writer.rng).max(2_000);
                let tokens =
                    antigravity::write_model_call(&mut self.writer, &mut file, at, step, model)?;
                step += 2;
                self.answer
                    .agent(Agent::Antigravity.as_str())
                    .request(model.unwrap_or(antigravity::UNKNOWN_MODEL), tokens);
            }
        }
        let totals = self.answer.agent(Agent::Antigravity.as_str());
        totals.sessions += 1;
        totals.turns += turns;
        file.finish()
    }
}
