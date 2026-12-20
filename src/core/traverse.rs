//! Typed, format-neutral walks over the document tree.

use std::borrow::Cow;
use std::collections::HashMap;

use super::doc::{Doc, Node, NodeId, Span, TokKind};

/// Children of a container, in document order.
pub fn children(doc: &Doc, id: NodeId) -> &[NodeId] {
    doc.children(id)
}

/// The logical children a query sees: sequence elements, map values and the
/// values under the root. Attributes and pair keys are metadata, not children.
pub fn each(doc: &Doc, id: NodeId) -> Vec<NodeId> {
    match doc.node(id) {
        Some(Node::Map { .. }) => pairs(doc, id).map(|(_, value)| value).collect(),
        Some(Node::Seq { children } | Node::Root { children }) => children.clone(),
        Some(Node::Elem { children, .. }) => children.clone(),
        _ => Vec::new(),
    }
}

/// The document content a query sees at the synthetic root. Prolog, doctype
/// and comment children are metadata, not content. A root whose children are
/// bare pairs (an INI document) is one mapping value; otherwise the result is
/// one value per document, in document order (multi-document YAML).
pub fn content(doc: &Doc, id: NodeId) -> Vec<NodeId> {
    if !matches!(doc.node(id), Some(Node::Root { .. })) {
        return each(doc, id);
    }
    let children = doc.children(id);
    if children
        .iter()
        .any(|&child| matches!(doc.node(child), Some(Node::Pair { .. })))
    {
        return vec![id];
    }
    children
        .iter()
        .copied()
        .filter(|&child| {
            !matches!(
                doc.node(child),
                Some(Node::Comment { .. } | Node::Raw { .. })
            )
        })
        .collect()
}

/// The decoded text of a `Raw` token: XML CDATA markers are removed; other raw
/// tokens (HTML raw text, TOML date-times) already hold text.
pub fn raw_text(doc: &Doc, span: Span) -> &str {
    let text = doc.slice(span);
    text.strip_prefix("<![CDATA[")
        .and_then(|rest| rest.strip_suffix("]]>"))
        .unwrap_or(text)
}

/// Keys and values of a map, in document order. Duplicate keys are kept.
pub fn pairs(doc: &Doc, map: NodeId) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
    doc.children(map)
        .iter()
        .filter_map(move |&child| match doc.node(child) {
            Some(Node::Pair { key, value }) => Some((*key, *value)),
            _ => None,
        })
}

/// Structural roles derived from the tree alone, independent of format: a
/// pair's key is a [`TokKind::Key`], an element's name a [`TokKind::Tag`], an
/// attribute pair and its key a [`TokKind::Attr`], and comments a
/// [`TokKind::Comment`]. Nodes without an entry are values and keep their
/// format's own classification.
#[derive(Debug, Default)]
pub struct Roles {
    kinds: HashMap<NodeId, TokKind>,
}

impl Roles {
    /// Walk `doc` once and record every node that plays a role.
    pub fn of(doc: &Doc) -> Self {
        let mut roles = Self::default();
        roles.visit(doc, doc.root);
        roles
    }

    /// The structural token class of `id`, or `None` for a value.
    pub fn kind(&self, id: NodeId) -> Option<TokKind> {
        self.kinds.get(&id).copied()
    }

    fn visit(&mut self, doc: &Doc, id: NodeId) {
        match doc.node(id) {
            Some(Node::Root { children } | Node::Map { children } | Node::Seq { children }) => {
                for &child in children {
                    self.visit(doc, child);
                }
            }
            Some(Node::Pair { key, value }) => {
                self.kinds.insert(*key, TokKind::Key);
                self.visit(doc, *key);
                self.visit(doc, *value);
            }
            Some(Node::Elem {
                name,
                attrs,
                children,
                ..
            }) => {
                self.kinds.insert(*name, TokKind::Tag);
                for &attr in attrs {
                    self.kinds.insert(attr, TokKind::Attr);
                    if let Some(Node::Pair { key, value }) = doc.node(attr) {
                        // The attribute's name is the part a highlighter emits.
                        self.kinds.insert(*key, TokKind::Attr);
                        self.visit(doc, *value);
                    }
                }
                for &child in children {
                    self.visit(doc, child);
                }
            }
            Some(Node::Comment { .. }) => {
                self.kinds.insert(id, TokKind::Comment);
            }
            Some(Node::Scalar { .. } | Node::Raw { .. }) | None => {}
        }
    }
}

/// The name of an element node.
pub fn tag_name(doc: &Doc, id: NodeId) -> Option<Cow<'_, str>> {
    match doc.node(id)? {
        Node::Elem { name, .. } => doc.leaf_text(*name),
        _ => None,
    }
}

/// The value of a named attribute on an element node.
pub fn attr<'a>(doc: &'a Doc, id: NodeId, name: &str) -> Option<Cow<'a, str>> {
    let Node::Elem { attrs, .. } = doc.node(id)? else {
        return None;
    };
    attrs
        .iter()
        .find_map(|&attr_id| {
            let Node::Pair { key, value } = doc.node(attr_id)? else {
                return None;
            };
            (doc.leaf_text(*key)?.as_ref() == name).then_some(*value)
        })
        .and_then(|value| doc.leaf_text(value))
}

/// The text of a leaf node; `None` for containers.
pub fn text(doc: &Doc, id: NodeId) -> Option<Cow<'_, str>> {
    doc.leaf_text(id)
}

/// Every leaf node (scalar, comment, raw) below `id`, in document order.
pub fn leaves(doc: &Doc, id: NodeId, out: &mut Vec<NodeId>) {
    match doc.node(id) {
        Some(Node::Scalar { .. } | Node::Comment { .. } | Node::Raw { .. }) => out.push(id),
        Some(Node::Pair { key, value }) => {
            leaves(doc, *key, out);
            leaves(doc, *value, out);
        }
        Some(Node::Root { children } | Node::Map { children } | Node::Seq { children }) => {
            for &child in children {
                leaves(doc, child, out);
            }
        }
        Some(Node::Elem {
            name,
            attrs,
            children,
            ..
        }) => {
            leaves(doc, *name, out);
            for &attr in attrs {
                leaves(doc, attr, out);
            }
            for &child in children {
                leaves(doc, child, out);
            }
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::doc::{Doc, Lit, Node, ScalarKind, Span};

    fn scalar(doc: &mut Doc, text: &str, start: usize) -> NodeId {
        doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::new(start, start + text.len()),
            lit: Lit::Str(text.into()),
        })
    }

    fn leaf(doc: &mut Doc, text: &str) -> NodeId {
        let start = doc.src.len();
        doc.src.push_str(text);
        scalar(doc, text, start)
    }

    fn sample() -> (Doc, NodeId) {
        let mut doc = Doc::new("test");
        doc.src.push_str("root a=\"1\" body");
        let name = scalar(&mut doc, "root", 0);
        let attr_key = scalar(&mut doc, "a", 5);
        let attr_value = scalar(&mut doc, "1", 8);
        let attr = doc.push(Node::Pair {
            key: attr_key,
            value: attr_value,
        });
        let body = scalar(&mut doc, "body", 11);
        let elem = doc.push(Node::Elem {
            name,
            attrs: vec![attr],
            children: vec![body],
            self_closing: false,
        });
        (doc, elem)
    }

    #[test]
    fn reads_tags_attributes_and_text() {
        let (doc, elem) = sample();
        assert_eq!(tag_name(&doc, elem).as_deref(), Some("root"));
        assert_eq!(attr(&doc, elem, "a").as_deref(), Some("1"));
        assert!(attr(&doc, elem, "b").is_none());
        let body = doc.children(elem)[0];
        assert_eq!(text(&doc, body).as_deref(), Some("body"));
        assert_eq!(each(&doc, elem), vec![body]);
    }

    #[test]
    fn pairs_keep_document_order_and_duplicates() {
        let mut doc = Doc::new("test");
        doc.src.push_str("kkv");
        let map = doc.push(Node::Map {
            children: Vec::new(),
        });
        for (key, value) in [("k", "v"), ("k", "v")] {
            let key = scalar(&mut doc, key, 0);
            let value = scalar(&mut doc, value, 1);
            let pair = doc.push(Node::Pair { key, value });
            doc.push_child(map, pair);
        }
        let keys: Vec<_> = pairs(&doc, map)
            .map(|(key, _)| text(&doc, key).unwrap().into_owned())
            .collect();
        assert_eq!(keys, ["k", "k"]);
    }

    #[test]
    fn roles_mark_every_key_and_no_value() {
        let mut doc = Doc::new("test");
        let root_map = doc.push(Node::Map {
            children: Vec::new(),
        });
        let key_a = leaf(&mut doc, "a");
        let inner_map = doc.push(Node::Map {
            children: Vec::new(),
        });
        let pair_a = doc.push(Node::Pair {
            key: key_a,
            value: inner_map,
        });
        doc.push_child(root_map, pair_a);

        let key_b = leaf(&mut doc, "b");
        let seq = doc.push(Node::Seq {
            children: Vec::new(),
        });
        let pair_b = doc.push(Node::Pair {
            key: key_b,
            value: seq,
        });
        doc.push_child(inner_map, pair_b);
        let element = leaf(&mut doc, "1");
        doc.push_child(seq, element);
        doc.push_child(doc.root, root_map);

        let roles = doc.roles();
        assert!(std::ptr::eq(roles, doc.roles()), "roles are cached");
        assert_eq!(roles.kind(key_a), Some(TokKind::Key));
        assert_eq!(roles.kind(key_b), Some(TokKind::Key));
        for value in [root_map, inner_map, seq, pair_a, pair_b, element] {
            assert_eq!(roles.kind(value), None, "node {value} is not a key");
        }
    }

    #[test]
    fn roles_mark_element_names_attributes_and_comments() {
        let (mut doc, elem) = sample();
        let (name, attr) = match doc.node(elem) {
            Some(Node::Elem { name, attrs, .. }) => (*name, attrs[0]),
            other => panic!("not an element: {other:?}"),
        };
        let attr_key = match doc.node(attr) {
            Some(Node::Pair { key, .. }) => *key,
            other => panic!("not an attribute pair: {other:?}"),
        };
        let start = doc.src.len();
        doc.src.push_str("# note");
        let comment = doc.push(Node::Comment {
            span: Span::new(start, doc.src.len()),
        });
        doc.push_child(elem, comment);
        // `sample` leaves the element detached; the walk starts at the root.
        doc.push_child(doc.root, elem);

        let roles = doc.roles();
        assert_eq!(roles.kind(name), Some(TokKind::Tag));
        assert_eq!(roles.kind(attr), Some(TokKind::Attr));
        assert_eq!(roles.kind(attr_key), Some(TokKind::Attr));
        assert_eq!(roles.kind(comment), Some(TokKind::Comment));
    }
}
