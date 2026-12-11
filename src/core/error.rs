//! Parse and render errors, positioned in the source text.

use std::fmt;

use super::doc::Span;

/// A parse failure with the byte span it was detected at and the 1-based
/// line/column that span starts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub msg: String,
    pub span: Span,
    pub line: u32,
    pub col: u32,
}

impl ParseError {
    pub fn new(src: &str, span: Span, msg: impl Into<String>) -> Self {
        let (line, col) = line_col(src, span.start as usize);
        Self {
            msg: msg.into(),
            span,
            line,
            col,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.msg)
    }
}

impl std::error::Error for ParseError {}

/// A failure while turning a document back into text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenderError {
    pub msg: String,
}

impl RenderError {
    pub fn new(msg: impl Into<String>) -> Self {
        Self { msg: msg.into() }
    }
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for RenderError {}

/// 1-based line and column (in characters) of a byte offset.
pub fn line_col(src: &str, offset: usize) -> (u32, u32) {
    let mut offset = offset.min(src.len());
    while offset > 0 && !src.is_char_boundary(offset) {
        offset -= 1;
    }
    let before = &src[..offset];
    let line = 1 + before.matches('\n').count();
    let col = before
        .rsplit('\n')
        .next()
        .map_or(0, |line| line.chars().count())
        + 1;
    (
        u32::try_from(line).unwrap_or(u32::MAX),
        u32::try_from(col).unwrap_or(u32::MAX),
    )
}
