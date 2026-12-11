//! The single `TokKind -> Style` table used by colour output.
//!
//! Renderers and parsers only name [`TokKind`]s; every colour decision lives
//! here, in [`DEFAULT`], and nowhere else.

use crate::core::doc::TokKind;

use super::ansi::Color;

/// How a token should look: an optional foreground colour plus attributes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub fg: Option<Color>,
    pub bold: bool,
    pub dim: bool,
}

impl Style {
    /// No colour and no attributes.
    pub const PLAIN: Style = Style {
        fg: None,
        bold: false,
        dim: false,
    };

    pub const fn fg(color: Color) -> Self {
        Self {
            fg: Some(color),
            bold: false,
            dim: false,
        }
    }

    pub const fn bold(color: Color) -> Self {
        Self {
            fg: Some(color),
            bold: true,
            dim: false,
        }
    }

    pub const fn dim(color: Color) -> Self {
        Self {
            fg: Some(color),
            bold: false,
            dim: true,
        }
    }

    /// True when the style adds nothing, so the sink can skip the escapes.
    pub fn is_plain(self) -> bool {
        self.fg.is_none() && !self.bold && !self.dim
    }
}

/// A complete style table. Build one with [`Theme::new`]; the crate ships
/// [`DEFAULT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    styles: [Style; TokKind::COUNT],
}

impl Theme {
    pub const fn new(styles: [Style; TokKind::COUNT]) -> Self {
        Self { styles }
    }

    pub fn style(&self, kind: TokKind) -> Style {
        self.styles[kind.index()]
    }
}

/// The theme used by `dq` when colour is on.
pub static DEFAULT: Theme = Theme::new([
    Style::bold(Color::Cyan),   // Key
    Style::fg(Color::Yellow),   // Attr
    Style::fg(Color::Green),    // Str
    Style::fg(Color::Magenta),  // Num
    Style::fg(Color::Yellow),   // Bool
    Style::dim(Color::Magenta), // Null
    Style::PLAIN,               // Punct
    Style::dim(Color::Cyan),    // Comment
    Style::bold(Color::Blue),   // Tag
    Style::fg(Color::Blue),     // Decl
    Style::PLAIN,               // Raw
]);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_has_an_entry() {
        for kind in [
            TokKind::Key,
            TokKind::Attr,
            TokKind::Str,
            TokKind::Num,
            TokKind::Bool,
            TokKind::Null,
            TokKind::Punct,
            TokKind::Comment,
            TokKind::Tag,
            TokKind::Decl,
            TokKind::Raw,
        ] {
            // Reading one entry per kind proves the table is complete.
            let _ = DEFAULT.style(kind);
        }
        assert_eq!(DEFAULT.style(TokKind::Str), Style::fg(Color::Green));
        assert_eq!(DEFAULT.style(TokKind::Punct), Style::PLAIN);
        assert!(Style::PLAIN.is_plain());
        assert!(!Style::bold(Color::Red).is_plain());
    }
}
