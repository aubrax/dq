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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::doc::{Node, ScalarKind, Span};
    use crate::core::sink::PlainSink;
    use crate::formats::{Format, ParseOpts, json::Json};
    use crate::query::{parse, print};

    fn json_doc(json: &str) -> Doc {
        Json.parse(json, &ParseOpts::default())
            .expect("fixture parses")
    }

    fn ids(doc: &Doc, expr: &str) -> Vec<NodeId> {
        eval(doc, &parse(expr).expect("expression parses")).expect("evaluation succeeds")
    }

    fn texts(doc: &Doc, ids: &[NodeId]) -> Vec<String> {
        ids.iter()
            .map(|&id| doc.leaf_text(id).unwrap_or_default().into_owned())
            .collect()
    }

    fn rendered(doc: &Doc, ids: &[NodeId]) -> Vec<String> {
        ids.iter()
            .map(|&id| {
                let mut sink = PlainSink::new();
                print::write_result(doc, id, false, &mut sink).expect("prints");
                sink.into_string()
            })
            .collect()
    }

    fn texts_of(doc: &Doc, expr: &str) -> Vec<String> {
        texts(doc, &ids(doc, expr))
    }

    #[test]
    fn field_reads_map_pairs_and_keeps_duplicates() {
        let doc = json_doc(r#"{"a":1,"a":2,"b":{"c":3}}"#);
        assert_eq!(texts_of(&doc, ".a"), ["1", "2"]);
        assert_eq!(texts_of(&doc, r#"["a"]"#), ["1", "2"]);
        assert_eq!(texts_of(&doc, r#"."a""#), ["1", "2"]);
        assert_eq!(texts_of(&doc, ".b.c"), ["3"]);
        assert!(texts_of(&doc, ".missing").is_empty());
    }

    #[test]
    fn quoted_keys_may_hold_any_text() {
        let doc = json_doc(r#"{"a b":{"c.d":7}}"#);
        assert_eq!(texts_of(&doc, r#".["a b"]["c.d"]"#), ["7"]);
        assert_eq!(texts_of(&doc, r#"."a b"."c.d""#), ["7"]);
        assert_eq!(texts_of(&doc, r#"@"a b""#), ["a b"]);
    }

    #[test]
    fn quoted_attribute_step_yields_names_with_punctuation() {
        let xml = crate::formats::xml::Xml
            .parse(r#"<r id="x" data-id="7"/>"#, &ParseOpts::default())
            .expect("fixture parses");
        assert_eq!(texts_of(&xml, "@id"), ["id"]);
        assert_eq!(texts_of(&xml, r#"@"data-id""#), ["data-id"]);
        let map = json_doc(r#"{"a b":1}"#);
        assert_eq!(texts_of(&map, r#"@"a b""#), ["a b"]);
        assert!(texts_of(&map, "@a").is_empty());
    }

    #[test]
    fn each_and_wildcard_share_the_child_list() {
        let map = json_doc(r#"{"a":1,"b":2}"#);
        assert_eq!(texts_of(&map, "[]"), ["1", "2"]);
        assert_eq!(texts_of(&map, ".*"), ["1", "2"]);
        let seq = json_doc("[10,20]");
        assert_eq!(texts_of(&seq, "[]"), ["10", "20"]);
        assert_eq!(texts_of(&seq, ".*"), ["10", "20"]);
        assert!(texts_of(&json_doc("42"), "[]").is_empty());
    }

    #[test]
    fn indexes_count_from_both_ends_and_stop_at_the_edges() {
        let doc = json_doc("[10,20,30]");
        assert_eq!(texts_of(&doc, ".[1]"), ["20"]);
        assert_eq!(texts_of(&doc, ".[-1]"), ["30"]);
        assert_eq!(texts_of(&doc, ".[-3]"), ["10"]);
        assert!(texts_of(&doc, ".[3]").is_empty());
        assert!(texts_of(&doc, ".[99]").is_empty());
        assert!(texts_of(&doc, ".[-4]").is_empty());
        let map = json_doc(r#"{"a":1,"b":2}"#);
        assert_eq!(texts_of(&map, ".[-1]"), ["2"]);
    }

    #[test]
    fn attribute_step_yields_names_not_values() {
        let mut doc = Doc::new("test");
        doc.src.push_str("x a=\"1\" b c");
        let scalar = |doc: &mut Doc, start: usize, end: usize| {
            let text = doc.src[start..end].to_string();
            doc.push(Node::Scalar {
                kind: ScalarKind::Str,
                span: Span::new(start, end),
                lit: NodeLit::Str(text.into_boxed_str()),
            })
        };
        let name = scalar(&mut doc, 0, 1);
        let attr_key = scalar(&mut doc, 2, 3);
        let attr_value = scalar(&mut doc, 5, 6);
        let attribute = doc.push(Node::Pair {
            key: attr_key,
            value: attr_value,
        });
        let child_name = scalar(&mut doc, 8, 9);
        let child = doc.push(Node::Elem {
            name: child_name,
            attrs: Vec::new(),
            children: Vec::new(),
            self_closing: true,
        });
        let element = doc.push(Node::Elem {
            name,
            attrs: vec![attribute],
            children: vec![child],
            self_closing: false,
        });
        doc.push_child(doc.root, element);

        // The attribute wins over the child element with the same tag name.
        assert_eq!(texts_of(&doc, ".a"), ["1"]);
        assert_eq!(texts_of(&doc, ".b"), [""]);
        assert!(texts_of(&doc, ".c").is_empty());
        assert_eq!(texts_of(&doc, "@a"), ["a"]);
        assert!(texts_of(&doc, "@b").is_empty());
        assert_eq!(
            rendered(&doc, &ids(&doc, ".")),
            [r#"{"tag":"x","attrs":{"a":"1"},"children":[{"tag":"b","attrs":{},"children":[]}]}"#]
        );

        let map = json_doc(r#"{"k":1}"#);
        assert_eq!(texts_of(&map, "@k"), ["k"]);
        assert!(texts_of(&map, "@nope").is_empty());
    }

    #[test]
    fn recursive_descent_is_preorder_and_linear() {
        let doc = json_doc(r#"{"a":{"b":1},"c":[2,3]}"#);
        assert_eq!(
            rendered(&doc, &ids(&doc, "..")),
            [
                r#"{"a":{"b":1},"c":[2,3]}"#,
                r#"{"b":1}"#,
                "1",
                "[2,3]",
                "2",
                "3",
            ]
        );
        let nested = json_doc(r#"{"name":"top","inner":{"name":"deep","more":{"name":"last"}}}"#);
        assert_eq!(texts_of(&nested, "..name"), ["top", "deep", "last"]);
        assert_eq!(texts_of(&nested, "..more.name"), ["last"]);
        // Nested descent revisits nodes but still terminates.
        assert_eq!(ids(&nested, ".. | ..").len(), 15);
    }

    #[test]
    fn predicates_keep_matching_nodes() {
        let users = json_doc(
            r#"{"users":[{"name":"ana","age":31},{"name":"bo","age":24},{"name":"cy","age":30}]}"#,
        );
        assert_eq!(
            texts(&users, &ids(&users, ".users[] [.age >= 30] | .name")),
            ["ana", "cy"]
        );
        assert_eq!(
            texts(&users, &ids(&users, ".users[] | [.name == \"bo\"] | .age")),
            ["24"]
        );
        assert!(
            ids(&users, ".users[] [.age > 99]").is_empty(),
            "no user is older than 99"
        );
    }

    #[test]
    fn a_predicate_on_a_scalar_compares_the_scalar_itself() {
        let doc = json_doc("[1,2,3]");
        assert_eq!(texts_of(&doc, ".[] [. >= 2]"), ["2", "3"]);
        assert_eq!(texts_of(&doc, ".[] [. != 2]"), ["1", "3"]);
        let map = json_doc(r#"{"age":30}"#);
        assert_eq!(ids(&map, ".[.age == 30]").len(), 1);
    }

    #[test]
    fn every_operator_compares_by_type_not_by_text() {
        let doc = json_doc(r#"{"i":2,"f":2.5,"s":"b","b":true,"z":null}"#);
        for expr in [
            ".[.i == 2]",
            ".[.i == 2.0]",
            ".[.i != 3]",
            ".[.i < 2.5]",
            ".[.i <= 2]",
            ".[.f > 2]",
            ".[.f >= 2.5]",
            ".[.s == \"b\"]",
            ".[.s < \"c\"]",
            ".[.b == true]",
            ".[.b != false]",
            ".[.z == null]",
        ] {
            assert_eq!(ids(&doc, expr).len(), 1, "{expr} should keep the node");
        }
        for expr in [
            ".[.i > 2]",
            ".[.i < 2]",
            ".[.s != \"b\"]",
            ".[.s > \"c\"]",
            ".[.b == false]",
            ".[.z == 0]",
            ".[.i > \"x\"]",
        ] {
            assert!(ids(&doc, expr).is_empty(), "{expr} should drop the node");
        }
    }

    #[test]
    fn ordered_comparisons_on_booleans_and_null_are_errors() {
        let doc = json_doc(r#"{"b":true,"z":null}"#);
        for expr in [".[.b > 1]", ".[.b < 1]", ".[.z >= 0]", ".[.z <= 0]"] {
            let err = eval(&doc, &parse(expr).expect("parses")).expect_err(expr);
            assert!(err.col.is_some(), "{expr} lacks a column: {err}");
        }
    }

    #[test]
    fn missing_children_are_empty_frontiers_not_null() {
        let doc = json_doc(r#"{"a":{"b":1}}"#);
        assert!(ids(&doc, ".x").is_empty());
        assert!(ids(&doc, ".a.x").is_empty());
        assert!(ids(&doc, ".b[0]").is_empty());
        assert!(ids(&doc, ".a | .b | .c").is_empty());
    }
}
