//! Parse and evaluate the jq-inspired expression language.
//!
//! Milestone 1 supports only `.`, `.name`, `[]`, `[i]` and `|`. Evaluation is a
//! frontier of node ids carried through the stages in document order.

use std::fmt;

use crate::core::doc::{Doc, Node, NodeId};
use crate::core::traverse::{each, pairs, text};

/// One step of a pipeline stage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// `.` - the node itself.
    Identity,
    /// `.name` - map pairs whose key is `name`.
    Field(String),
    /// `[]` - every logical child.
    Each,
    /// `[i]` - sequence index, negative counts from the end.
    Index(i64),
}

/// A pipeline: each stage is a sequence of steps applied to the whole frontier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub stages: Vec<Vec<Step>>,
}

/// A malformed query expression.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryError {
    pub msg: String,
}

impl QueryError {
    fn new(msg: impl Into<String>) -> Self {
        Self { msg: msg.into() }
    }
}

impl fmt::Display for QueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for QueryError {}

/// Parse an expression such as `.items[-1].name | .id`.
pub fn parse(expr: &str) -> Result<Program, QueryError> {
    ExprParser {
        src: expr,
        bytes: expr.as_bytes(),
        pos: 0,
    }
    .parse_program()
}

/// Evaluate a program against a document. The result is in document order and
/// may be empty.
pub fn eval(doc: &Doc, program: &Program) -> Vec<NodeId> {
    let mut frontier = vec![document_value(doc)];
    for stage in &program.stages {
        for step in stage {
            let mut next = Vec::new();
            for &id in &frontier {
                apply(doc, id, step, &mut next);
            }
            frontier = next;
        }
    }
    frontier
}

/// The document's value: queries see the root value, not the synthetic root.
fn document_value(doc: &Doc) -> NodeId {
    match doc.node(doc.root) {
        Some(Node::Root { children }) if !children.is_empty() => children[0],
        _ => doc.root,
    }
}

fn apply(doc: &Doc, id: NodeId, step: &Step, out: &mut Vec<NodeId>) {
    match step {
        Step::Identity => out.push(id),
        Step::Field(name) => {
            for (key, value) in pairs(doc, id) {
                if text(doc, key).as_deref() == Some(name.as_str()) {
                    out.push(value);
                }
            }
        }
        Step::Each => out.extend(each(doc, id)),
        Step::Index(index) => {
            let Some(Node::Seq { children }) = doc.node(id) else {
                return;
            };
            let len = i64::try_from(children.len()).unwrap_or(i64::MAX);
            let target = if *index < 0 { len + index } else { *index };
            if target >= 0
                && target < len
                && let Some(&child) = children.get(target as usize)
            {
                out.push(child);
            }
        }
    }
}

struct ExprParser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl ExprParser<'_> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_char(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn skip_ws(&mut self) {
        while self.peek().is_some_and(|byte| byte.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn err_here(&self, msg: &str) -> QueryError {
        QueryError::new(format!("{msg} (at byte {})", self.pos))
    }

    fn err_at(&self, offset: usize, msg: &str) -> QueryError {
        QueryError::new(format!("{msg} (at byte {offset})"))
    }

    fn parse_program(&mut self) -> Result<Program, QueryError> {
        let mut stages = Vec::new();
        loop {
            let stage = self.parse_stage()?;
            if stage.is_empty() {
                let msg = if stages.is_empty() {
                    "empty query expression"
                } else {
                    "empty pipeline stage"
                };
                return Err(self.err_here(msg));
            }
            stages.push(stage);
            self.skip_ws();
            if self.peek() == Some(b'|') {
                self.pos += 1;
                continue;
            }
            break;
        }
        self.skip_ws();
        if let Some(c) = self.peek_char() {
            return Err(self.err_here(&format!("unexpected character {c:?}")));
        }
        Ok(Program { stages })
    }

    fn parse_stage(&mut self) -> Result<Vec<Step>, QueryError> {
        let mut steps = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                Some(b'.') => {
                    self.pos += 1;
                    steps.push(match self.ident() {
                        Some(name) => Step::Field(name),
                        None => Step::Identity,
                    });
                }
                Some(b'[') => steps.push(self.parse_bracket()?),
                Some(b'|') | None => break,
                Some(_) => return Err(self.err_here("expected '.' or '['")),
            }
        }
        Ok(steps)
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.pos;
        match self.peek() {
            Some(byte) if byte.is_ascii_alphabetic() || byte == b'_' => self.pos += 1,
            _ => return None,
        }
        while self
            .peek()
            .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        {
            self.pos += 1;
        }
        Some(self.src[start..self.pos].to_string())
    }

    fn parse_bracket(&mut self) -> Result<Step, QueryError> {
        let open = self.pos;
        self.pos += 1; // '['
        self.skip_ws();
        match self.peek() {
            Some(b']') => {
                self.pos += 1;
                Ok(Step::Each)
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.pos;
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                let digits = self.pos;
                while self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                    self.pos += 1;
                }
                if self.pos == digits {
                    return Err(self.err_at(start, "index needs a number"));
                }
                let index = self
                    .src
                    .get(start..self.pos)
                    .and_then(|text| text.parse::<i64>().ok())
                    .ok_or_else(|| self.err_at(start, "index is out of range"))?;
                self.skip_ws();
                if self.peek() != Some(b']') {
                    return Err(self.err_here("expected ']'"));
                }
                self.pos += 1;
                Ok(Step::Index(index))
            }
            _ => Err(self.err_at(open, "expected ']' or an index")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::{Format, ParseOpts, json::Json};

    fn stages(expr: &str) -> Vec<Vec<Step>> {
        parse(expr).expect("valid expression").stages
    }

    #[test]
    fn parses_the_m1_grammar() {
        use Step::{Each, Field, Identity, Index};
        assert_eq!(
            stages(".a[0][-1][] | .b"),
            vec![
                vec![Field("a".into()), Index(0), Index(-1), Each],
                vec![Field("b".into())],
            ]
        );
        assert_eq!(stages("."), vec![vec![Identity]]);
        assert_eq!(stages("[]"), vec![vec![Each]]);
        assert_eq!(
            stages(".a | ."),
            vec![vec![Field("a".into())], vec![Identity]]
        );
    }

    #[test]
    fn rejects_broken_expressions() {
        for expr in ["", "a", ".a |", "|", ".a[", ".a[]]", ".a[1", ".a[x]"] {
            assert!(parse(expr).is_err(), "{expr:?} should not parse");
        }
    }

    #[test]
    fn evaluates_fields_each_index_and_pipes() {
        let doc = Json
            .parse(
                r#"{"a":[10,{"b":1},30],"c":{"d":"x"}}"#,
                &ParseOpts::default(),
            )
            .expect("parse");

        let ids = eval(&doc, &parse(".a[]").expect("expr"));
        let printed: Vec<String> = ids
            .iter()
            .map(|&id| format!("{:?}", Json.tok(&doc, id)))
            .collect();
        assert_eq!(printed.len(), 3);

        assert_eq!(eval(&doc, &parse(".a[-1]").expect("expr")).len(), 1);
        assert_eq!(eval(&doc, &parse(".a[0] | .").expect("expr")).len(), 1);
        assert!(eval(&doc, &parse(".missing").expect("expr")).is_empty());
        assert_eq!(eval(&doc, &parse(".c.d").expect("expr")).len(), 1);
    }
}
