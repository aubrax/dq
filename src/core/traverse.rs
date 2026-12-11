//! Typed, format-neutral walks over the document tree.

use std::borrow::Cow;

use super::doc::{Doc, Node, NodeId};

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

/// Keys and values of a map, in document order. Duplicate keys are kept.
pub fn pairs(doc: &Doc, map: NodeId) -> impl Iterator<Item = (NodeId, NodeId)> + '_ {
    doc.children(map)
        .iter()
        .filter_map(move |&child| match doc.node(child) {
            Some(Node::Pair { key, value }) => Some((*key, *value)),
            _ => None,
        })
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
    use crate::core::doc::{Doc, Node, ScalarKind, Span};

    fn scalar(doc: &mut Doc, text: &str, start: usize) -> NodeId {
        doc.push(Node::Scalar {
            kind: ScalarKind::Str,
            span: Span::new(start, start + text.len()),
        })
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
}
