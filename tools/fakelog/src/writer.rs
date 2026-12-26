use anyhow::Result;
use fakeindex::{Rng, prompt_line};

use crate::answer::Tokens;
use crate::claude::{Context, Prompt, Response};
use crate::filler::Filler;
use crate::lines::LineFile;
use crate::shape::{self, FillerLine};

pub struct Writer {
    pub rng: Rng,
    filler: Filler,
}

pub struct Written {
    pub request_id: String,
    pub tokens: Tokens,
}

impl Writer {
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng::new(seed);
        let filler = Filler::new(&mut rng);
        Self { rng, filler }
    }

    pub fn text(&mut self, bytes: usize) -> &str {
        self.filler.text(&mut self.rng, bytes)
    }

    pub fn prompt_text(&mut self) -> String {
        prompt_line(&mut self.rng)
    }

    pub fn uuid(&mut self) -> String {
        self.rng.uuid()
    }

    pub fn claude_response(
        &mut self,
        file: &mut LineFile,
        ctx: &Context<'_>,
        model: &str,
        at: i64,
        max_text_bytes: usize,
    ) -> Result<Written> {
        let tokens = shape::claude_tokens(&mut self.rng, ctx.agent_id.is_some());
        let message_id = format!("msg_{}", self.rng.hex(24));
        let request_id = format!("req_{}", self.rng.hex(24));
        let text_bytes = shape::assistant_text_bytes(&mut self.rng).min(max_text_bytes);
        let response = Response {
            message_id: &message_id,
            request_id: &request_id,
            model,
            tokens,
        };
        let line = ctx.assistant(at, &response, self.filler.text(&mut self.rng, text_bytes));
        file.line(&line, at)?;
        file.line(&line, at)?;
        Ok(Written { request_id, tokens })
    }

    pub fn claude_fill(
        &mut self,
        file: &mut LineFile,
        ctx: &Context<'_>,
        prompt: &Prompt<'_>,
        at: i64,
        goal: u64,
    ) -> Result<()> {
        while file.bytes() < goal {
            let (kind, bytes) = FillerLine::pick(&mut self.rng);
            let bytes = bytes.min((goal - file.bytes()) as usize + 256);
            let text = self.filler.text(&mut self.rng, bytes);
            let line = match kind {
                FillerLine::ToolResult => ctx.tool_result(at, prompt, text),
                other => ctx.other(at, other.line_type(), text),
            };
            file.line(&line, at)?;
        }
        Ok(())
    }
}
