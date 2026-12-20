//! Unit tests for query evaluation, moved out of `src/query/eval.rs` so the
//! query module itself does not import the format registry.

use dq::core::doc::{Doc, Lit as NodeLit, Node, NodeId, ScalarKind, Span};
use dq::core::sink::PlainSink;
use dq::formats::{Format, ParseOpts, json::Json};
use dq::query::{eval, parse, print};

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
    let xml = dq::formats::xml::Xml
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
