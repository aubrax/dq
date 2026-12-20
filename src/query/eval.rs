//! Evaluation: a frontier of node ids carried through the steps of each stage
//! in document order. Nodes are never invented: a missing child yields nothing.
//!
//! Semantics follow jq where the format-neutral tree allows it:
//!
//! * `.name` reads map pairs by key text and, on an element, an attribute of
//!   that name, falling back to child elements with that tag name.
//! * `[]`, `.*` and `[i]` share one logical child list: sequence elements, map
//!   values, root children and element children.
//! * `..` visits a node and its descendants depth-first, pre-order, once each.
//! * `[ path op lit ]` keeps a node when `path` relative to it yields any
//!   scalar that satisfies the comparison.

use std::borrow::Cow;

use crate::core::doc::{Doc, Lit as NodeLit, Node, NodeId};
use crate::core::traverse::{content, each, pairs, tag_name, text};

use super::{Condition, Lit, Op, Program, QueryError, Step};

/// Evaluate a program against a document. The result is in document order and
/// may be empty.
pub fn eval(doc: &Doc, program: &Program) -> Result<Vec<NodeId>, QueryError> {
    let mut frontier = vec![document_value(doc)];
    for stage in &program.stages {
        // `.` alone at the root is the document content, one value per
        // document. When the stage continues (`.root`, `.[0]`), the root stays
        // so its `field`/`index` steps can address the content list.
        if matches!(stage.as_slice(), [Step::Identity]) {
            frontier = frontier
                .into_iter()
                .flat_map(|id| {
                    if matches!(doc.node(id), Some(Node::Root { .. })) {
                        content(doc, id)
                    } else {
                        vec![id]
                    }
                })
                .collect();
            continue;
        }
        frontier = eval_steps(doc, frontier, stage)?;
    }
    Ok(frontier)
}

/// Apply `steps` to `frontier`, one step at a time, folding left to right.
fn eval_steps(
    doc: &Doc,
    mut frontier: Vec<NodeId>,
    steps: &[Step],
) -> Result<Vec<NodeId>, QueryError> {
    for step in steps {
        let mut next = Vec::new();
        for id in frontier {
            apply(doc, id, step, &mut next)?;
        }
        frontier = next;
    }
    Ok(frontier)
}

/// The document's value. A leading prolog, doctype or comment is metadata: in
/// that case the value is the synthetic root, so `.name` can match the real
/// element while `.` and `[i]` see the content list ([`content`]). When the
/// single content value is already the first child (JSON documents, or markup
/// without a prolog), evaluation starts there and nothing changes. A stream
/// with several documents also starts at the root, so `.` yields one value per
/// document.
fn document_value(doc: &Doc) -> NodeId {
    let Some(Node::Root { children }) = doc.node(doc.root) else {
        return doc.root;
    };
    let values = content(doc, doc.root);
    match values.as_slice() {
        [only] if children.first() == Some(only) => *only,
        _ => doc.root,
    }
}

fn apply(doc: &Doc, id: NodeId, step: &Step, out: &mut Vec<NodeId>) -> Result<(), QueryError> {
    match step {
        Step::Identity => out.push(id),
        Step::Field(name) => field(doc, id, name, out),
        Step::Each | Step::Wildcard => out.extend(each(doc, id)),
        Step::Index(position) => index(doc, id, *position, out),
        Step::Attr(name) => attr(doc, id, name, out),
        Step::Recurse => recurse(doc, id, out),
        Step::RecurseField(name) => {
            let mut descendants = Vec::new();
            recurse(doc, id, &mut descendants);
            for descendant in descendants {
                field(doc, descendant, name, out);
            }
        }
        Step::Predicate(condition) => {
            if predicate(doc, id, condition)? {
                out.push(id);
            }
        }
    }
    Ok(())
}

/// `.name` / `."name"` / `["name"]`.
fn field(doc: &Doc, id: NodeId, name: &str, out: &mut Vec<NodeId>) {
    match doc.node(id) {
        Some(Node::Map { .. }) => {
            for (key, value) in pairs(doc, id) {
                if text(doc, key).as_deref() == Some(name) {
                    out.push(value);
                }
            }
        }
        Some(Node::Root { children }) => {
            // A document root addresses its direct child elements by tag name
            // and direct pairs by key, so `.rootElement` works past a prolog or
            // doctype. Bracket indexing still counts every real child.
            for &child in children {
                match doc.node(child) {
                    Some(Node::Elem { .. }) if tag_name(doc, child).as_deref() == Some(name) => {
                        out.push(child);
                    }
                    Some(Node::Pair { key, value }) if text(doc, *key).as_deref() == Some(name) => {
                        out.push(*value);
                    }
                    _ => {}
                }
            }
        }
        Some(Node::Elem {
            attrs, children, ..
        }) => {
            let mut found = false;
            for &attribute in attrs {
                if let Some(Node::Pair { key, value }) = doc.node(attribute)
                    && text(doc, *key).as_deref() == Some(name)
                {
                    out.push(*value);
                    found = true;
                }
            }
            if !found {
                for &child in children {
                    if tag_name(doc, child).as_deref() == Some(name) {
                        out.push(child);
                    }
                }
            }
        }
        _ => {}
    }
}

/// `[i]` over the same document content `.` yields at the root, and over the
/// logical child list `[]` walks elsewhere.
fn index(doc: &Doc, id: NodeId, position: i64, out: &mut Vec<NodeId>) {
    let children = if matches!(doc.node(id), Some(Node::Root { .. })) {
        content(doc, id)
    } else {
        each(doc, id)
    };
    let len = i64::try_from(children.len()).unwrap_or(i64::MAX);
    let target = if position < 0 {
        len + position
    } else {
        position
    };
    if target >= 0
        && let Some(&child) = children.get(target as usize)
    {
        out.push(child);
    }
}

/// `@name`: the key or attribute-name node, never the value.
fn attr(doc: &Doc, id: NodeId, name: &str, out: &mut Vec<NodeId>) {
    match doc.node(id) {
        Some(Node::Elem { attrs, .. }) => {
            for &attribute in attrs {
                if let Some(Node::Pair { key, .. }) = doc.node(attribute)
                    && text(doc, *key).as_deref() == Some(name)
                {
                    out.push(*key);
                }
            }
        }
        Some(Node::Map { .. }) => {
            for (key, _) in pairs(doc, id) {
                if text(doc, key).as_deref() == Some(name) {
                    out.push(key);
                }
            }
        }
        _ => {}
    }
}

/// `..`: the node and every descendant, pre-order. Each node is pushed once,
/// so the walk is linear in the subtree and always terminates on a tree.
fn recurse(doc: &Doc, id: NodeId, out: &mut Vec<NodeId>) {
    out.push(id);
    match doc.node(id) {
        Some(Node::Map { .. }) => {
            for (_, value) in pairs(doc, id) {
                recurse(doc, value, out);
            }
        }
        Some(Node::Root { children } | Node::Seq { children } | Node::Elem { children, .. }) => {
            for &child in children {
                recurse(doc, child, out);
            }
        }
        _ => {}
    }
}

/// `[ path op lit ]`: keep the node when any scalar `path` yields satisfies
/// the comparison.
fn predicate(doc: &Doc, id: NodeId, condition: &Condition) -> Result<bool, QueryError> {
    for candidate in eval_steps(doc, vec![id], &condition.path)? {
        if compare(doc, candidate, condition)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A node value as a comparison sees it, read from the parser's canonical
/// [`NodeLit`], never from the source spelling.
enum Operand<'a> {
    Int(i64),
    Float(f64),
    Text(Cow<'a, str>),
    Bool(bool),
    Null,
}

fn operand<'a>(doc: &'a Doc, id: NodeId) -> Option<Operand<'a>> {
    match doc.node(id)? {
        Node::Scalar { lit, .. } => Some(match lit {
            NodeLit::Str(text) | NodeLit::Raw(text) => Operand::Text(Cow::Borrowed(text)),
            NodeLit::Int(value) => Operand::Int(*value),
            NodeLit::Float(value) => Operand::Float(*value),
            NodeLit::Bool(value) => Operand::Bool(*value),
            NodeLit::Null => Operand::Null,
        }),
        Node::Raw { span, .. } => Some(Operand::Text(Cow::Borrowed(doc.slice(*span)))),
        _ => None,
    }
}

fn compare(doc: &Doc, id: NodeId, condition: &Condition) -> Result<bool, QueryError> {
    let Some(left) = operand(doc, id) else {
        return Ok(false);
    };
    if condition.op.is_ordered() && matches!(left, Operand::Bool(_) | Operand::Null) {
        return Err(QueryError::at_col(
            condition.col,
            "booleans and null compare only with == and !=",
        ));
    }
    Ok(match (left, &condition.lit) {
        (Operand::Int(left), Lit::Int(right)) => ordered(condition.op, left, *right),
        (Operand::Float(left), Lit::Float(right)) => float_ordered(condition.op, left, *right),
        (Operand::Int(left), Lit::Float(right)) => int_float_ordered(condition.op, left, *right),
        (Operand::Float(left), Lit::Int(right)) => {
            int_float_ordered_reversed(condition.op, *right, left)
        }
        (Operand::Text(left), Lit::Str(right)) => {
            ordered(condition.op, left.as_ref(), right.as_str())
        }
        (Operand::Bool(left), Lit::Bool(right)) => matches!(
            (condition.op, left == *right),
            (Op::Eq, true) | (Op::Ne, false)
        ),
        (Operand::Null, Lit::Null) => condition.op == Op::Eq,
        _ => false,
    })
}

fn ordered<T: PartialOrd>(op: Op, left: T, right: T) -> bool {
    match op {
        Op::Eq => left == right,
        Op::Ne => left != right,
        Op::Lt => left < right,
        Op::Le => left <= right,
        Op::Gt => left > right,
        Op::Ge => left >= right,
    }
}

fn ordered_by(op: Op, ordering: std::cmp::Ordering) -> bool {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match op {
        Op::Eq => ordering == Equal,
        Op::Ne => ordering != Equal,
        Op::Lt => ordering == Less,
        Op::Le => ordering != Greater,
        Op::Gt => ordering == Greater,
        Op::Ge => ordering != Less,
    }
}

/// Float/float comparison: NaN satisfies no operator, including `!=`.
fn float_ordered(op: Op, left: f64, right: f64) -> bool {
    if left.is_nan() || right.is_nan() {
        return false;
    }
    left.partial_cmp(&right)
        .is_some_and(|ordering| ordered_by(op, ordering))
}

/// Exact integer/float comparison. Out-of-range floats are decided by
/// magnitude, and NaN satisfies no operator.
fn int_float_ordered(op: Op, int: i64, float: f64) -> bool {
    int_float_cmp(int, float).is_some_and(|ordering| ordered_by(op, ordering))
}

fn int_float_ordered_reversed(op: Op, int: i64, float: f64) -> bool {
    int_float_cmp(int, float).is_some_and(|ordering| ordered_by(op, ordering.reverse()))
}

fn int_float_cmp(int: i64, float: f64) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering;
    if float.is_nan() {
        return None;
    }
    // 2^63 is the first f64 above every i64, and -2^63 is exactly i64::MIN.
    const LIMIT: f64 = 9_223_372_036_854_775_808.0;
    if float >= LIMIT {
        return Some(Ordering::Less);
    }
    if float < -LIMIT {
        return Some(Ordering::Greater);
    }
    let truncated = float.trunc();
    let base = truncated as i64;
    match int.cmp(&base) {
        Ordering::Equal => {
            let fraction = float - truncated;
            if fraction > 0.0 {
                Some(Ordering::Less)
            } else if fraction < 0.0 {
                Some(Ordering::Greater)
            } else {
                Some(Ordering::Equal)
            }
        }
        ordering => Some(ordering),
    }
}
