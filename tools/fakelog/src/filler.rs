use fakeindex::{Rng, prompt_line};

const POOL_BYTES: usize = 1 << 20;

pub struct Filler {
    pool: String,
}

impl Filler {
    #[must_use]
    pub fn new(rng: &mut Rng) -> Self {
        let mut pool = String::with_capacity(POOL_BYTES + 256);
        while pool.len() < POOL_BYTES {
            let line: String = prompt_line(rng)
                .chars()
                .filter(|c| !matches!(c, '"' | '\\') && !c.is_control())
                .collect();
            pool.push_str(&line);
            pool.push(' ');
        }
        Self { pool }
    }

    pub fn text(&self, rng: &mut Rng, bytes: usize) -> &str {
        let bytes = bytes.clamp(1, self.pool.len() / 2);
        let start = self
            .pool
            .floor_char_boundary(rng.below(self.pool.len() - bytes));
        let end = self.pool.floor_char_boundary(start + bytes);
        &self.pool[start..end]
    }
}
