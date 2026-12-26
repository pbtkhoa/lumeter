use std::io::{Read, Result, Seek, SeekFrom};

const READ_BYTES: u64 = 1024 * 1024;

pub struct ChunkLines {
    buffer: Vec<u8>,
    line_start: usize,
    searched: usize,
    started_at: u64,
    next_line_at: u64,
    read_to: u64,
    chunk_end: u64,
    chunk_bytes: u64,
    size: u64,
    cut_short: bool,
}

impl ChunkLines {
    pub fn open(
        source: &mut impl Seek,
        mut buffer: Vec<u8>,
        offset: u64,
        size: u64,
        chunk_bytes: u64,
    ) -> Result<Self> {
        source.seek(SeekFrom::Start(offset))?;
        buffer.clear();
        Ok(Self {
            buffer,
            line_start: 0,
            searched: 0,
            started_at: offset,
            next_line_at: offset,
            read_to: offset,
            chunk_end: offset.saturating_add(chunk_bytes).min(size),
            chunk_bytes,
            size,
            cut_short: false,
        })
    }

    pub fn next(&mut self, source: &mut impl Read) -> Result<Option<&[u8]>> {
        loop {
            if let Some(length) = memchr::memchr(b'\n', &self.buffer[self.searched..]) {
                let line = self.line_start..self.searched + length;
                self.next_line_at += line.len() as u64 + 1;
                self.line_start = line.end + 1;
                self.searched = self.line_start;
                return Ok(Some(&self.buffer[line]));
            }
            self.searched = self.buffer.len();
            if !self.read_more(source)? {
                return Ok(None);
            }
        }
    }

    fn read_more(&mut self, source: &mut impl Read) -> Result<bool> {
        if self.read_to >= self.chunk_end {
            let has_lines = self.next_line_at > self.started_at;
            if has_lines || self.read_to >= self.size {
                return Ok(false);
            }
            self.chunk_end = self
                .chunk_end
                .saturating_add(self.chunk_bytes)
                .min(self.size);
        }
        self.buffer.drain(..self.line_start);
        self.searched -= self.line_start;
        self.line_start = 0;
        let wanted = (self.chunk_end - self.read_to).min(READ_BYTES);
        let read = source.take(wanted).read_to_end(&mut self.buffer)?;
        self.read_to += read as u64;
        self.cut_short = read == 0;
        Ok(read > 0)
    }

    #[must_use]
    pub fn next_line_at(&self) -> u64 {
        self.next_line_at
    }

    #[must_use]
    pub fn is_final(&self) -> bool {
        self.cut_short || self.read_to >= self.size
    }

    #[must_use]
    pub fn into_buffer(self) -> Vec<u8> {
        self.buffer
    }
}
