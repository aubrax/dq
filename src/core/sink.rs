//! Output targets for rendering.

use crate::core::doc::TokKind;

/// A minimal output target. [`Sink::text`] receives verbatim bytes (whitespace
/// and other gaps); [`Sink::tok`] receives a classified token and, by default,
/// writes it unchanged.
pub trait Sink {
    fn text(&mut self, s: &str);

    /// Write a classified token. The default keeps output plain; a
    /// colour-aware sink overrides this to add escapes.
    fn tok(&mut self, _kind: TokKind, text: &str) {
        self.text(text);
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_sink_writes_tokens_verbatim() {
        let mut sink = PlainSink::new();
        sink.tok(TokKind::Num, "1");
        sink.text(" ");
        sink.tok(TokKind::Str, "\"x\"");
        assert_eq!(sink.as_str(), "1 \"x\"");
    }
}
