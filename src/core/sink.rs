//! Output targets for rendering.

use crate::core::doc::TokKind;
use crate::render::ansi::{self, Color};
use crate::render::theme::Theme;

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

impl Sink for String {
    fn text(&mut self, s: &str) {
        self.push_str(s);
    }
}

/// A sink that wraps another sink and styles only [`Sink::tok`] calls with a
/// [`Theme`]. Byte output is identical when the theme entry is plain.
pub struct AnsiSink<'a> {
    inner: &'a mut dyn Sink,
    theme: &'static Theme,
}

impl<'a> AnsiSink<'a> {
    pub fn new(inner: &'a mut dyn Sink, theme: &'static Theme) -> Self {
        Self { inner, theme }
    }
}

impl Sink for AnsiSink<'_> {
    fn text(&mut self, s: &str) {
        self.inner.text(s);
    }

    fn tok(&mut self, kind: TokKind, text: &str) {
        let style = self.theme.style(kind);
        if style.is_plain() {
            self.inner.text(text);
            return;
        }
        if style.bold {
            ansi::write(self.inner, Color::Bold);
        }
        if style.dim {
            ansi::write(self.inner, Color::Dim);
        }
        if let Some(color) = style.fg {
            ansi::write(self.inner, color);
        }
        self.inner.text(text);
        ansi::write(self.inner, Color::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::theme;

    fn styled(kind: TokKind, text: &str) -> String {
        let mut plain = PlainSink::new();
        {
            let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
            sink.tok(kind, text);
        }
        plain.into_string()
    }

    #[test]
    fn plain_sink_writes_tokens_verbatim() {
        let mut sink = PlainSink::new();
        sink.tok(TokKind::Num, "1");
        sink.text(" ");
        sink.tok(TokKind::Str, "\"x\"");
        assert_eq!(sink.as_str(), "1 \"x\"");
    }

    #[test]
    fn ansi_sink_styles_only_tokens() {
        let styled_num = styled(TokKind::Num, "1");
        assert!(styled_num.contains("\x1b[35m1\x1b[0m"), "{styled_num:?}");
        assert_eq!(styled(TokKind::Punct, ":"), ":");
    }
}
