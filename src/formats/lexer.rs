//! Shared lexical helpers for the line-oriented formats.
//!
//! YAML and INI both recognise LF, CRLF and a lone CR as line breaks
//! (YAML 1.2 §5.4). Splitting in one place keeps the two parsers from
//! disagreeing about line endings.

/// Maximum container nesting for every parser and renderer, so a pathological
/// document cannot overflow the stack.
pub const MAX_DEPTH: usize = 256;

/// One source line, with its line terminator excluded from `start..end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Line {
    /// Byte offset of the first byte on the line.
    pub start: usize,
    /// Byte offset just past the last content byte (before the terminator).
    pub end: usize,
}

/// Split `src` on LF, CRLF or a lone CR. A final terminator does not produce a
/// trailing empty line.
pub fn split_lines(src: &str) -> Vec<Line> {
    let bytes = src.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0_usize;
    while start < bytes.len() {
        let mut end = start;
        while end < bytes.len() && !matches!(bytes[end], b'\n' | b'\r') {
            end += 1;
        }
        lines.push(Line { start, end });
        if end == bytes.len() {
            break;
        }
        if bytes[end] == b'\r' && bytes.get(end + 1) == Some(&b'\n') {
            start = end + 2;
        } else {
            start = end + 1;
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(src: &str) -> Vec<&str> {
        split_lines(src)
            .into_iter()
            .map(|line| &src[line.start..line.end])
            .collect()
    }

    #[test]
    fn splits_lf_crlf_and_lone_cr() {
        assert_eq!(texts("a\nb\n"), ["a", "b"]);
        assert_eq!(texts("a\r\nb\r\n"), ["a", "b"]);
        assert_eq!(texts("a\rb\r"), ["a", "b"]);
        assert_eq!(texts("a\r\nb\rc\nd"), ["a", "b", "c", "d"]);
    }

    #[test]
    fn a_trailing_cr_terminates_the_last_line_without_adding_one() {
        assert_eq!(texts("a\r"), ["a"]);
        assert_eq!(texts("a\r\n"), ["a"]);
        assert_eq!(texts("a\n"), ["a"]);
        assert!(texts("").is_empty());
    }

    #[test]
    fn a_cr_inside_a_quoted_scalar_is_not_a_line_break() {
        // `\r` escaped in a quoted scalar is two source characters, not a CR
        // byte, so the splitter leaves it inside the line.
        let src = "a: \"x\\ry\"\r\nb: 2\r\n";
        assert_eq!(texts(src), ["a: \"x\\ry\"", "b: 2"]);
        assert!(!texts(src)[0].contains('\r'));
    }
}
