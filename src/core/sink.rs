//! Output targets for rendering.

/// A minimal output target. A colour-aware sink arrives in a later milestone;
/// for now every format writes plain text into one of these.
pub trait Sink {
    fn text(&mut self, s: &str);

    fn newline(&mut self) {
        self.text("\n");
    }

    /// Write `count` spaces, in one call per chunk.
    fn spaces(&mut self, count: usize) {
        const SPACES: &str = "                                                                ";
        let mut left = count;
        while left > 0 {
            let take = left.min(SPACES.len());
            self.text(&SPACES[..take]);
            left -= take;
        }
    }
}

/// A sink that collects its output in memory.
#[derive(Debug, Default)]
pub struct PlainSink {
    buf: String,
}

impl PlainSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn as_str(&self) -> &str {
        &self.buf
    }

    pub fn into_string(self) -> String {
        self.buf
    }
}

impl Sink for PlainSink {
    fn text(&mut self, s: &str) {
        self.buf.push_str(s);
    }
}

impl Sink for String {
    fn text(&mut self, s: &str) {
        self.push_str(s);
    }
}
