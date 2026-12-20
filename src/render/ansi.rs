//! ANSI SGR escapes, written by hand so the crate needs no dependency.
//!
//! [`Color`] names the attributes and foreground colours the theme may use.
//! [`write`] emits the matching escape sequence into a sink; nothing else in
//! the crate builds an escape byte string.

use super::theme::Theme;
use crate::core::doc::TokKind;
use crate::core::sink::Sink;

/// An SGR attribute or foreground colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    Bold,
    Dim,
    Red,
    Green,
    Yellow,
    Cyan,
    Magenta,
    Blue,
    Reset,
}

impl Color {
    /// The SGR sequence for this colour, including the escape and the `m`.
    pub const fn sgr(self) -> &'static str {
        match self {
            Color::Bold => "\x1b[1m",
            Color::Dim => "\x1b[2m",
            Color::Red => "\x1b[31m",
            Color::Green => "\x1b[32m",
            Color::Yellow => "\x1b[33m",
            Color::Blue => "\x1b[34m",
            Color::Magenta => "\x1b[35m",
            Color::Cyan => "\x1b[36m",
            Color::Reset => "\x1b[0m",
        }
    }
}

/// Emit `color`'s SGR sequence into `out`.
pub fn write(out: &mut dyn Sink, color: Color) {
    out.text(color.sgr());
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
            write(self.inner, Color::Bold);
        }
        if style.dim {
            write(self.inner, Color::Dim);
        }
        if let Some(color) = style.fg {
            write(self.inner, color);
        }
        self.inner.text(text);
        write(self.inner, Color::Reset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::sink::PlainSink;
    use crate::render::theme;

    #[test]
    fn emits_the_expected_sgr_sequences() {
        assert_eq!(Color::Bold.sgr(), "\x1b[1m");
        assert_eq!(Color::Dim.sgr(), "\x1b[2m");
        assert_eq!(Color::Red.sgr(), "\x1b[31m");
        assert_eq!(Color::Green.sgr(), "\x1b[32m");
        assert_eq!(Color::Yellow.sgr(), "\x1b[33m");
        assert_eq!(Color::Blue.sgr(), "\x1b[34m");
        assert_eq!(Color::Magenta.sgr(), "\x1b[35m");
        assert_eq!(Color::Cyan.sgr(), "\x1b[36m");
        assert_eq!(Color::Reset.sgr(), "\x1b[0m");
    }

    #[test]
    fn writes_escapes_into_a_sink() {
        let mut sink = PlainSink::new();
        write(&mut sink, Color::Cyan);
        write(&mut sink, Color::Reset);
        assert_eq!(sink.as_str(), "\x1b[36m\x1b[0m");
    }

    fn styled(kind: TokKind, text: &str) -> String {
        let mut plain = PlainSink::new();
        {
            let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
            sink.tok(kind, text);
        }
        plain.into_string()
    }

    #[test]
    fn ansi_sink_styles_only_tokens() {
        let styled_num = styled(TokKind::Num, "1");
        assert!(styled_num.contains("\x1b[35m1\x1b[0m"), "{styled_num:?}");
        assert_eq!(styled(TokKind::Punct, ":"), ":");
    }
}
