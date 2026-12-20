//! The jq-inspired query language: tokens, AST and a recursive-descent parser.
//!
//! # Grammar
//!
//! ```text
//! expr := path ('|' path)*
//! path := '.' seg*
//! seg  := '.' ident | '.' '*' | '.' '"' any '"' | '[' ']' | '[' int ']'
//!       | '[' '"' any '"' ']' | '..' ident | '..' | '@' ident
//!       | '@' '"' any '"'
//!       | '[' path op lit ']'
//! op   := == | != | < | <= | > | >=
//! lit  := '-'? digits ('.' digits)? | '"' any '"' | true | false | null
//! ```
//!
//! Whitespace between tokens is insignificant. `..` is written without a
//! preceding field (`..`, `..name`); as in jq, a path may also omit its leading
//! dot when it starts with a bracket or `@` (`[]`, `[0]`, `@"a"`), so the
//! milestone-1 forms keep working.
//!
//! Evaluation lives in [`eval`]; printing in [`print`].

pub mod eval;
pub mod print;

pub use eval::eval;

use std::fmt;

use crate::core::error::line_col;

/// A comparison operator in a predicate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Op {
    /// The source spelling of the operator.
    pub fn text(self) -> &'static str {
        match self {
            Op::Eq => "==",
            Op::Ne => "!=",
            Op::Lt => "<",
            Op::Le => "<=",
            Op::Gt => ">",
            Op::Ge => ">=",
        }
    }

    /// `true` for `<`, `<=`, `>` and `>=`: the operators booleans and null
    /// reject.
    pub fn is_ordered(self) -> bool {
        !matches!(self, Op::Eq | Op::Ne)
    }
}

/// The right-hand side of a predicate.
#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Int(i64),
    Float(f64),
    Str(String),
    Bool(bool),
    Null,
}

/// `[ path op lit ]`: keep a node when `path` (evaluated against the node)
/// yields any scalar that satisfies the comparison.
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    pub path: Vec<Step>,
    pub op: Op,
    pub lit: Lit,
    /// 1-based column of the operator, for evaluation errors.
    pub col: u32,
}

/// One step of a pipeline stage.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `.` - the node itself.
    Identity,
    /// `.name`, `."name"` or `["name"]` - named values.
    Field(String),
    /// `[]` - every logical child.
    Each,
    /// `[i]` - position in the logical child list, negative from the end.
    Index(i64),
    /// `.*` - every logical child.
    Wildcard,
    /// `@name` or `@"name"` - the key or attribute-name node.
    Attr(String),
    /// `..` - the node and all descendants, depth-first pre-order.
    Recurse,
    /// `..name` - [`Step::Recurse`] filtered by [`Step::Field`].
    RecurseField(String),
    /// `[ path op lit ]` - a filter on the current nodes.
    Predicate(Condition),
}

/// A pipeline: each stage is a sequence of steps applied to the whole frontier.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    pub stages: Vec<Vec<Step>>,
}

/// A malformed query expression or a comparison the language rejects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryError {
    pub msg: String,
    /// 1-based column the error is reported at, when one is known.
    pub col: Option<u32>,
}

impl QueryError {
    fn at(src: &str, pos: usize, msg: impl Into<String>) -> Self {
        let (_, col) = line_col(src, pos);
        Self {
            msg: msg.into(),
            col: Some(col),
        }
    }

    /// An error at a column computed earlier.
    pub(crate) fn at_col(col: u32, msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            col: Some(col),
        }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)?;
        if let Some(col) = self.col {
            write!(f, " (at column {col})")?;
        }
        Ok(())
    }
}

impl std::error::Error for QueryError {}

/// The tokens the parser sees; whitespace never reaches it.
#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Dot,
    DotDot,
    At,
    LBracket,
    RBracket,
    Star,
    Pipe,
    Ident(String),
    Str(String),
    /// The literal text of a number, so `[i]` can insist on an integer.
    Num(String),
    Op(Op),
    True,
    False,
    Null,
}

#[derive(Clone, Debug)]
struct Token {
    kind: Tok,
    /// Byte offset of the token in the expression.
    pos: usize,
}

/// Parse a query such as `.users[] [.age >= 30] | .name`.
pub fn parse(expr: &str) -> Result<Program, QueryError> {
    let tokens = lex(expr)?;
    Parser {
        src: expr,
        tokens: &tokens,
        pos: 0,
    }
    .parse_program()
}

fn describe(tok: &Tok) -> String {
    match tok {
        Tok::Dot => "'.'".to_string(),
        Tok::DotDot => "'..'".to_string(),
        Tok::At => "'@'".to_string(),
        Tok::LBracket => "'['".to_string(),
        Tok::RBracket => "']'".to_string(),
        Tok::Star => "'*'".to_string(),
        Tok::Pipe => "'|'".to_string(),
        Tok::Ident(name) => format!("identifier '{name}'"),
        Tok::Str(_) => "a string".to_string(),
        Tok::Num(text) => format!("number '{text}'"),
        Tok::Op(op) => format!("operator '{}'", op.text()),
        Tok::True => "'true'".to_string(),
        Tok::False => "'false'".to_string(),
        Tok::Null => "'null'".to_string(),
    }
}

fn lex(src: &str) -> Result<Vec<Token>, QueryError> {
    let bytes = src.as_bytes();
    let mut tokens = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let start = pos;
        let kind = match bytes[pos] {
            b' ' | b'\t' | b'\n' | b'\r' => {
                pos += 1;
                continue;
            }
            b'.' => {
                pos += 1;
                if bytes.get(pos) == Some(&b'.') {
                    pos += 1;
                    Tok::DotDot
                } else {
                    Tok::Dot
                }
            }
            b'@' => {
                pos += 1;
                Tok::At
            }
            b'[' => {
                pos += 1;
                Tok::LBracket
            }
            b']' => {
                pos += 1;
                Tok::RBracket
            }
            b'*' => {
                pos += 1;
                Tok::Star
            }
            b'|' => {
                pos += 1;
                Tok::Pipe
            }
            b'"' => {
                let (text, end) = lex_string(src, start)?;
                pos = end;
                Tok::Str(text)
            }
            b'<' => {
                pos += 1;
                if bytes.get(pos) == Some(&b'=') {
                    pos += 1;
                    Tok::Op(Op::Le)
                } else {
                    Tok::Op(Op::Lt)
                }
            }
            b'>' => {
                pos += 1;
                if bytes.get(pos) == Some(&b'=') {
                    pos += 1;
                    Tok::Op(Op::Ge)
                } else {
                    Tok::Op(Op::Gt)
                }
            }
            b'=' => {
                if bytes.get(pos + 1) != Some(&b'=') {
                    return Err(QueryError::at(src, start, "unknown operator '='"));
                }
                pos += 2;
                Tok::Op(Op::Eq)
            }
            b'!' => {
                if bytes.get(pos + 1) != Some(&b'=') {
                    return Err(QueryError::at(src, start, "unknown operator '!'"));
                }
                pos += 2;
                Tok::Op(Op::Ne)
            }
            b'-' | b'0'..=b'9' => {
                let (text, end) = lex_number(src, start)?;
                pos = end;
                Tok::Num(text)
            }
            byte if is_ident_start(byte) => {
                let mut end = pos + 1;
                while bytes.get(end).is_some_and(|&byte| is_ident_continue(byte)) {
                    end += 1;
                }
                pos = end;
                match &src[start..end] {
                    "true" => Tok::True,
                    "false" => Tok::False,
                    "null" => Tok::Null,
                    name => Tok::Ident(name.to_string()),
                }
            }
            _ => {
                let found = src[pos..].chars().next().unwrap_or('\u{fffd}');
                return Err(QueryError::at(
                    src,
                    start,
                    format!("unexpected character {found:?}"),
                ));
            }
        };
        tokens.push(Token { kind, pos: start });
    }
    Ok(tokens)
}

fn is_ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn is_ident_continue(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Scan a quoted string, returning its decoded text and the offset past it.
fn lex_string(src: &str, start: usize) -> Result<(String, usize), QueryError> {
    let bytes = src.as_bytes();
    let mut end = start + 1;
    loop {
        match bytes.get(end) {
            None => return Err(QueryError::at(src, start, "unterminated string")),
            Some(b'\\') => end += 2,
            Some(b'"') => {
                end += 1;
                break;
            }
            Some(_) => end += 1,
        }
    }
    Ok((crate::render::unescape(&src[start..end]), end))
}

/// Scan a decimal number: `-`? digits (`.` digits)?. No exponent.
fn lex_number(src: &str, start: usize) -> Result<(String, usize), QueryError> {
    let bytes = src.as_bytes();
    let mut end = start;
    if bytes[end] == b'-' {
        end += 1;
        if !bytes.get(end).is_some_and(u8::is_ascii_digit) {
            return Err(QueryError::at(src, start, "expected digits after '-'"));
        }
    }
    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
        end += 1;
    }
    if bytes.get(end) == Some(&b'.') {
        end += 1;
        if !bytes.get(end).is_some_and(u8::is_ascii_digit) {
            return Err(QueryError::at(src, end, "expected digits after '.'"));
        }
        while bytes.get(end).is_some_and(u8::is_ascii_digit) {
            end += 1;
        }
    }
    Ok((src[start..end].to_string(), end))
}

struct Parser<'a> {
    src: &'a str,
    tokens: &'a [Token],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn err_at(&self, pos: usize, msg: impl Into<String>) -> QueryError {
        QueryError::at(self.src, pos, msg)
    }

    fn err_here(&self, msg: impl Into<String>) -> QueryError {
        match self.peek() {
            Some(token) => self.err_at(token.pos, msg),
            None => {
                let msg = format!("{} at end of query", msg.into());
                QueryError::at(self.src, self.src.len(), msg)
            }
        }
    }

    fn parse_program(&mut self) -> Result<Program, QueryError> {
        if self.peek().is_none() {
            return Err(QueryError::at(self.src, 0, "empty query expression"));
        }
        let mut stages = Vec::new();
        loop {
            stages.push(self.parse_path()?);
            match self.peek() {
                Some(Token {
                    kind: Tok::Pipe, ..
                }) => {
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if let Some(token) = self.peek() {
            return Err(self.err_at(
                token.pos,
                format!("unexpected {} after the expression", describe(&token.kind)),
            ));
        }
        Ok(Program { stages })
    }

    /// `path := '.' seg*`, plus jq's shorthand for a path that starts with a
    /// segment (`[]`, `[0]`, `["a"]`, `@name`, `@"a"`).
    fn parse_path(&mut self) -> Result<Vec<Step>, QueryError> {
        let Some(first) = self.peek() else {
            return Err(self.err_here("expected '.'"));
        };
        let mut steps = Vec::new();
        match first.kind {
            Tok::Dot => {
                self.pos += 1;
                let step = self.parse_dot_seg();
                steps.push(step);
            }
            Tok::DotDot => {
                self.pos += 1;
                let step = self.parse_recurse();
                steps.push(step);
            }
            Tok::LBracket | Tok::At => {}
            _ => {
                let found = describe(&first.kind);
                return Err(self.err_at(first.pos, format!("expected '.', found {found}")));
            }
        }
        while let Some(token) = self.peek() {
            let step = match token.kind {
                Tok::Dot => {
                    self.pos += 1;
                    self.parse_dot_seg()
                }
                Tok::DotDot => {
                    self.pos += 1;
                    self.parse_recurse()
                }
                Tok::At => {
                    self.pos += 1;
                    self.parse_attr()?
                }
                Tok::LBracket => self.parse_bracket()?,
                _ => break,
            };
            steps.push(step);
        }
        Ok(steps)
    }

    /// The segment after a single `.`.
    fn parse_dot_seg(&mut self) -> Step {
        match self.peek().map(|token| &token.kind) {
            Some(Tok::Ident(name)) => {
                let name = name.clone();
                self.pos += 1;
                Step::Field(name)
            }
            Some(Tok::Str(text)) => {
                let text = text.clone();
                self.pos += 1;
                Step::Field(text)
            }
            Some(Tok::Star) => {
                self.pos += 1;
                Step::Wildcard
            }
            _ => Step::Identity,
        }
    }

    /// The segment after `..`.
    fn parse_recurse(&mut self) -> Step {
        match self.peek().map(|token| &token.kind) {
            Some(Tok::Ident(name)) => {
                let name = name.clone();
                self.pos += 1;
                Step::RecurseField(name)
            }
            _ => Step::Recurse,
        }
    }

    /// The name after `@`: an identifier or a quoted string.
    fn parse_attr(&mut self) -> Result<Step, QueryError> {
        match self.peek() {
            Some(Token {
                kind: Tok::Ident(name),
                ..
            }) => {
                let name = name.clone();
                self.pos += 1;
                Ok(Step::Attr(name))
            }
            Some(Token {
                kind: Tok::Str(text),
                ..
            }) => {
                let text = text.clone();
                self.pos += 1;
                Ok(Step::Attr(text))
            }
            Some(token) => {
                let found = describe(&token.kind);
                Err(self.err_at(
                    token.pos,
                    format!("expected an attribute name, found {found}"),
                ))
            }
            None => Err(self.err_here("expected an attribute name")),
        }
    }

    fn expect_rbracket(&mut self) -> Result<(), QueryError> {
        match self.peek() {
            Some(Token {
                kind: Tok::RBracket,
                ..
            }) => {
                self.pos += 1;
                Ok(())
            }
            Some(token) => {
                let found = describe(&token.kind);
                Err(self.err_at(token.pos, format!("expected ']', found {found}")))
            }
            None => Err(self.err_here("expected ']'")),
        }
    }

    fn parse_bracket(&mut self) -> Result<Step, QueryError> {
        let open = self.peek().map(|token| token.pos).unwrap_or(0);
        self.pos += 1; // '['
        let Some(token) = self.peek() else {
            return Err(self.err_at(open, "unterminated '['"));
        };
        match &token.kind {
            Tok::RBracket => {
                self.pos += 1;
                Ok(Step::Each)
            }
            Tok::Str(text) => {
                let text = text.clone();
                self.pos += 1;
                self.expect_rbracket()?;
                Ok(Step::Field(text))
            }
            Tok::Num(text) if !text.contains('.') => {
                let index = text
                    .parse::<i64>()
                    .map_err(|_| self.err_at(token.pos, "index is out of range"))?;
                self.pos += 1;
                self.expect_rbracket()?;
                Ok(Step::Index(index))
            }
            Tok::Dot | Tok::DotDot => {
                let path = self.parse_path()?;
                let (op, op_pos) = match self.peek() {
                    Some(Token {
                        kind: Tok::Op(op),
                        pos,
                    }) => (*op, *pos),
                    Some(other) => {
                        let found = describe(&other.kind);
                        return Err(self.err_at(
                            other.pos,
                            format!("expected a comparison operator, found {found}"),
                        ));
                    }
                    None => return Err(self.err_here("expected a comparison operator")),
                };
                self.pos += 1;
                let lit = self.parse_lit()?;
                self.expect_rbracket()?;
                if op.is_ordered() && matches!(lit, Lit::Bool(_) | Lit::Null) {
                    return Err(
                        self.err_at(op_pos, "booleans and null compare only with == and !=")
                    );
                }
                let (_, col) = line_col(self.src, op_pos);
                Ok(Step::Predicate(Condition { path, op, lit, col }))
            }
            _ => {
                let found = describe(&token.kind);
                Err(self.err_at(
                    token.pos,
                    format!("expected ']', an index, a key or a predicate, found {found}"),
                ))
            }
        }
    }

    fn parse_lit(&mut self) -> Result<Lit, QueryError> {
        match self.peek() {
            Some(Token {
                kind: Tok::Num(text),
                pos,
            }) => {
                let pos = *pos;
                let lit = if text.contains('.') {
                    Lit::Float(
                        text.parse::<f64>()
                            .map_err(|_| self.err_at(pos, "number is out of range"))?,
                    )
                } else {
                    Lit::Int(
                        text.parse::<i64>()
                            .map_err(|_| self.err_at(pos, "integer is out of range"))?,
                    )
                };
                self.pos += 1;
                Ok(lit)
            }
            Some(Token {
                kind: Tok::Str(text),
                ..
            }) => {
                let text = text.clone();
                self.pos += 1;
                Ok(Lit::Str(text))
            }
            Some(Token {
                kind: Tok::True, ..
            }) => {
                self.pos += 1;
                Ok(Lit::Bool(true))
            }
            Some(Token {
                kind: Tok::False, ..
            }) => {
                self.pos += 1;
                Ok(Lit::Bool(false))
            }
            Some(Token {
                kind: Tok::Null, ..
            }) => {
                self.pos += 1;
                Ok(Lit::Null)
            }
            Some(token) => {
                let found = describe(&token.kind);
                Err(self.err_at(token.pos, format!("expected a literal, found {found}")))
            }
            None => Err(self.err_here("expected a literal")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stages(expr: &str) -> Vec<Vec<Step>> {
        parse(expr).expect("valid expression").stages
    }

    #[test]
    fn parses_every_segment_form() {
        use Step::{
            Attr, Each, Field, Identity, Index, Predicate, Recurse, RecurseField, Wildcard,
        };
        assert_eq!(
            stages(r#".a[0][-1][] | .b"#),
            vec![
                vec![Field("a".into()), Index(0), Index(-1), Each],
                vec![Field("b".into())],
            ]
        );
        assert_eq!(stages("."), vec![vec![Identity]]);
        assert_eq!(stages("[]"), vec![vec![Each]]);
        assert_eq!(
            stages(r#".a | ."with space"["also space"]@name"#),
            vec![
                vec![Field("a".into())],
                vec![
                    Field("with space".into()),
                    Field("also space".into()),
                    Attr("name".into()),
                ],
            ]
        );
        assert_eq!(
            stages(r#"@"data-id"@"a b""#),
            vec![vec![Attr("data-id".into()), Attr("a b".into())]]
        );
        assert_eq!(stages(".a.*"), vec![vec![Field("a".into()), Wildcard]]);
        assert_eq!(stages("..name"), vec![vec![RecurseField("name".into())]]);
        assert_eq!(stages(".. | .."), vec![vec![Recurse], vec![Recurse]]);
        assert_eq!(
            stages(".users[] [ .age>=30 ] | .name"),
            vec![
                vec![
                    Field("users".into()),
                    Each,
                    Predicate(Condition {
                        path: vec![Field("age".into())],
                        op: Op::Ge,
                        lit: Lit::Int(30),
                        col: 16,
                    }),
                ],
                vec![Field("name".into())],
            ]
        );
        assert_eq!(stages(".[] [. == \"dev\"]")[0].len(), 3);
        assert_eq!(stages(".[.a != null]")[0].len(), 2);
    }

    #[test]
    fn reports_columns_for_syntax_errors() {
        for expr in [
            "",
            "a",
            ".a |",
            "|",
            ".a[",
            ".a[]]",
            ".a[1",
            ".a[x]",
            ".[.age = 30]",
            ".[.age > true]",
            ".[.a == ]",
            ".[.a == 1.5] extra",
        ] {
            let err = parse(expr).expect_err(expr);
            assert!(err.col.is_some(), "{expr:?} has no column: {err}");
        }
        assert_eq!(parse(".[").expect_err("open bracket").col, Some(2));
    }

    #[test]
    fn rejects_ordered_comparisons_with_booleans_and_null() {
        for expr in [".[.a < true]", ".[.a >= false]", ".[.a > null]"] {
            assert!(parse(expr).is_err(), "{expr:?} should not parse");
        }
        for expr in [".[.a == true]", ".[.a != false]", ".[.a == null]"] {
            assert!(parse(expr).is_ok(), "{expr:?} should parse");
        }
    }
}
