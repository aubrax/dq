//! Shared tree-projection helpers used by format renderers.
//!
//! A format's `render` accepts any document tree. When the tree came from
//! another format it is projected into the target's native shape first: these
//! helpers build the copy, guard recursion and synthesise nodes, while the
//! format module itself owns the target-shaped projection rules.

use crate::core::doc::{Doc, Lit, Node, NodeId, ScalarKind, Span, TokKind};
use crate::core::error::RenderError;
use crate::formats::lexer::MAX_DEPTH;

/// A second document tree whose nodes point into a copy of the source text, so
/// scalar source spans (and therefore canonical number spellings) stay valid.
pub struct Builder {
    pub out: Doc,
    pub depth: usize,
}

impl Builder {
    pub fn new(src: &Doc, fmt: &'static str) -> Self {
        let mut out = Doc::new(fmt);
        out.src.push_str(&src.src);
        Self { out, depth: 0 }
    }

    pub fn into_doc(self) -> Doc {
        self.out
    }

    pub fn synth(&mut self, text: &str) -> NodeId {
        let start = self.out.src.len();
        self.out.src.push_str(text);
        let span = Span::new(start, self.out.src.len());
        self.out.push(Node::Scalar {
            kind: ScalarKind::Str,
            span,
            lit: Lit::Str(text.into()),
        })
    }

    pub fn copy_leaf(&mut self, src: &Doc, id: NodeId) -> NodeId {
        let node = src
            .node(id)
            .expect("copied node is inside the source document")
            .clone();
        self.out.push(node)
    }

    pub fn pair(&mut self, key: NodeId, value: NodeId) -> NodeId {
        self.out.push(Node::Pair { key, value })
    }

    pub fn map_of(&mut self, children: Vec<NodeId>) -> NodeId {
        self.out.push(Node::Map { children })
    }

    pub fn seq_of(&mut self, children: Vec<NodeId>) -> NodeId {
        self.out.push(Node::Seq { children })
    }
}

/// Shared JSON/YAML-style value projection: `Root` projects its content,
/// `Elem` becomes `{"tag":…,"attrs":{…},"children":[…]}` and `Raw` becomes its
/// decoded text as a string.
impl Builder {
    pub fn project_value(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        if self.depth >= MAX_DEPTH {
            return Err(nested_too_deeply());
        }
        self.depth += 1;
        let result = self.project_value_inner(src, id, keep_comments);
        self.depth -= 1;
        result
    }

    fn project_value_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        match src
            .node(id)
            .ok_or_else(|| RenderError::new("node is outside the document"))?
        {
            Node::Root { .. } => self.project_root(src, keep_comments),
            Node::Map { .. } => self.project_map(src, id, keep_comments),
            Node::Seq { .. } => self.project_seq(src, id, keep_comments),
            Node::Scalar { .. } => Ok(self.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                let text = raw_text(src, *span).to_string();
                Ok(self.synth(&text))
            }
            Node::Elem { .. } => self.project_elem(src, id, keep_comments),
            Node::Comment { .. } if keep_comments => Ok(self.copy_leaf(src, id)),
            Node::Comment { .. } => Err(RenderError::new("cannot project a comment as a value")),
            Node::Pair { .. } => Err(RenderError::new("cannot project a bare pair")),
        }
    }

    fn project_root(&mut self, src: &Doc, keep_comments: bool) -> Result<NodeId, RenderError> {
        let mut values = Vec::new();
        for &child in src.children(src.root) {
            if !is_root_metadata(src, child) {
                values.push(child);
            }
        }
        let all_pairs = !values.is_empty()
            && values
                .iter()
                .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })));
        if all_pairs {
            return self.project_map(src, src.root, keep_comments);
        }
        if values.len() == 1 {
            return self.project_value(src, values[0], keep_comments);
        }
        let mut children = Vec::new();
        for id in values {
            children.push(self.project_value(src, id, keep_comments)?);
        }
        Ok(self.seq_of(children))
    }

    pub fn project_map(
        &mut self,
        src: &Doc,
        map: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(map) {
            match src.node(child) {
                Some(Node::Pair { key, value }) => {
                    let name = key_text(src, *key);
                    let key = self.synth(&name);
                    let value = self.project_value(src, *value, keep_comments)?;
                    children.push(self.pair(key, value));
                }
                Some(Node::Comment { .. }) if keep_comments => {
                    children.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => return Err(RenderError::new("map contains a node that is not a pair")),
            }
        }
        Ok(self.map_of(children))
    }

    fn project_seq(
        &mut self,
        src: &Doc,
        seq: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let mut children = Vec::new();
        for &child in src.children(seq) {
            match src.node(child) {
                Some(Node::Comment { .. }) if keep_comments => {
                    children.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => children.push(self.project_value(src, child, keep_comments)?),
            }
        }
        Ok(self.seq_of(children))
    }

    /// `Elem` projects to `{"tag":…,"attrs":{…},"children":[…]}`.
    fn project_elem(
        &mut self,
        src: &Doc,
        id: NodeId,
        keep_comments: bool,
    ) -> Result<NodeId, RenderError> {
        let Some(Node::Elem {
            name,
            attrs,
            children,
            ..
        }) = src.node(id)
        else {
            return Err(RenderError::new("expected an element node"));
        };
        let name = *name;
        let attrs = attrs.clone();
        let children = children.clone();

        let tag_key = self.synth("tag");
        let tag_value = self.synth(&key_text(src, name));
        let tag = self.pair(tag_key, tag_value);

        let attrs_key = self.synth("attrs");
        let mut attr_pairs = Vec::new();
        for attr in attrs {
            if let Some(Node::Pair { key, value }) = src.node(attr) {
                let name = key_text(src, *key);
                let key = self.synth(&name);
                let value = self.project_value(src, *value, keep_comments)?;
                attr_pairs.push(self.pair(key, value));
            }
        }
        let attrs_value = self.map_of(attr_pairs);
        let attrs = self.pair(attrs_key, attrs_value);

        let children_key = self.synth("children");
        let mut child_nodes = Vec::new();
        for child in children {
            match src.node(child) {
                Some(Node::Comment { .. }) if keep_comments => {
                    child_nodes.push(self.copy_leaf(src, child));
                }
                Some(Node::Comment { .. }) => {}
                _ => child_nodes.push(self.project_value(src, child, keep_comments)?),
            }
        }
        let children_value = self.seq_of(child_nodes);
        let child_pair = self.pair(children_key, children_value);

        Ok(self.map_of(vec![tag, attrs, child_pair]))
    }
}

/// The element-name rule shared by markup targets: a key is usable as an
/// element name when it matches `[A-Za-z_][A-Za-z0-9._-]*`; anything else
/// becomes `<entry name="…">`, which round-trips the original key.
pub fn element_name(text: &str) -> (String, Option<String>) {
    if valid_element_name(text) {
        (text.to_string(), None)
    } else {
        ("entry".to_string(), Some(text.to_string()))
    }
}

pub fn valid_element_name(text: &str) -> bool {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

/// The key text of a pair or element name, independent of its scalar kind.
pub fn key_text(src: &Doc, id: NodeId) -> String {
    src.leaf_text(id).unwrap_or_default().into_owned()
}

/// A comment or a document-level prolog/doctype is metadata, not a value.
pub fn is_root_metadata(src: &Doc, id: NodeId) -> bool {
    matches!(
        src.node(id),
        Some(Node::Comment { .. })
            | Some(Node::Raw {
                kind: TokKind::Decl,
                ..
            })
    )
}

/// Markup targets keep comments; only a prolog or doctype declaration is
/// metadata.
pub fn is_markup_metadata(src: &Doc, id: NodeId) -> bool {
    matches!(
        src.node(id),
        Some(Node::Raw {
            kind: TokKind::Decl,
            ..
        })
    )
}

/// The decoded text of a `Raw` token: XML CDATA markers are removed; other raw
/// tokens (HTML raw text, TOML date-times) already hold text.
pub fn raw_text(src: &Doc, span: Span) -> &str {
    let text = src.slice(span);
    text.strip_prefix("<![CDATA[")
        .and_then(|rest| rest.strip_suffix("]]>"))
        .unwrap_or(text)
}

/// `a.b[2]` style path for error messages.
pub fn path_string(path: &[String]) -> String {
    let mut out = String::new();
    for segment in path {
        if segment.starts_with('[') {
            out.push_str(segment);
        } else {
            if !out.is_empty() {
                out.push('.');
            }
            out.push_str(segment);
        }
    }
    out
}

pub fn nested_too_deeply() -> RenderError {
    RenderError::new(format!("document nested too deeply (limit {MAX_DEPTH})"))
}

/// Markup projections cannot carry a NUL character; reject one in any text a
/// projected document would emit.
pub fn reject_nul(doc: &Doc, format: &str) -> Result<(), RenderError> {
    for node in &doc.arena {
        let text = match node {
            Node::Scalar {
                lit: Lit::Str(text) | Lit::Raw(text),
                ..
            } => text.as_ref(),
            Node::Scalar { span, .. } | Node::Comment { span } | Node::Raw { span, .. } => {
                doc.slice(*span)
            }
            _ => continue,
        };
        if text.contains('\0') {
            return Err(RenderError::new(format!(
                "{format} cannot represent a NUL character"
            )));
        }
    }
    Ok(())
}

/// A human name for a node kind, for error messages.
pub fn kind_name(src: &Doc, id: NodeId) -> &'static str {
    match src.node(id) {
        Some(Node::Root { .. }) => "document root",
        Some(Node::Map { .. }) => "map",
        Some(Node::Seq { .. }) => "sequence",
        Some(Node::Pair { .. }) => "pair",
        Some(Node::Elem { .. }) => "element",
        Some(Node::Scalar { .. }) => "scalar",
        Some(Node::Comment { .. }) => "comment",
        Some(Node::Raw { .. }) => "raw token",
        None => "missing node",
    }
}

// ---------------------------------------------------------------------------
// Markup element building
// ---------------------------------------------------------------------------

/// What a recognised `{"tag":…,"attrs":{…},"children":[…]}` map projects to.
pub struct ProjectedElem {
    pub name: String,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<NodeId>,
}

pub fn elem_projection(src: &Doc, id: NodeId) -> Option<ProjectedElem> {
    let Some(Node::Map { children }) = src.node(id) else {
        return None;
    };
    let mut tag = None;
    let mut attrs = None;
    let mut kids = None;
    for &child in children {
        let Some(Node::Pair { key, value }) = src.node(child) else {
            return None;
        };
        match key_text(src, *key).as_str() {
            "tag" => tag = Some(*value),
            "attrs" => attrs = Some(*value),
            "children" => kids = Some(*value),
            _ => return None,
        }
    }
    let (Some(tag), Some(attrs), Some(kids)) = (tag, attrs, kids) else {
        return None;
    };
    let name = match src.node(tag) {
        Some(Node::Scalar { .. } | Node::Raw { .. }) => key_text(src, tag),
        _ => return None,
    };
    let mut attr_pairs = Vec::new();
    match src.node(attrs) {
        Some(Node::Map { children }) => {
            for &pair in children {
                let Some(Node::Pair { key, value }) = src.node(pair) else {
                    return None;
                };
                attr_pairs.push((key_text(src, *key), key_text(src, *value)));
            }
        }
        _ => return None,
    }
    let Some(Node::Seq { children }) = src.node(kids) else {
        return None;
    };
    Some(ProjectedElem {
        name,
        attrs: attr_pairs,
        children: children.clone(),
    })
}

/// Target-specific element naming and raw-text rules for a markup projection.
pub trait MarkupRules {
    /// Name and optional `name` attribute for an existing element node.
    fn elem_name(&self, name: &str, has_content: bool) -> (String, Option<String>);
    /// Name and optional `name` attribute for a map key.
    fn key_element(&self, name: &str, has_content: bool) -> (String, Option<String>);
    /// Name and optional `name` attribute for a projected element map.
    fn projected_name(&self, name: &str, has_content: bool) -> (String, Option<String>);
    /// Reject a foreign raw token the target cannot carry.
    fn check_raw(&self, text: &str) -> Result<(), RenderError> {
        let _ = text;
        Ok(())
    }
}

/// Builds the native element tree of a markup target from any document tree.
pub struct MarkupBuilder<'a> {
    pub builder: Builder,
    rules: &'a dyn MarkupRules,
}

impl<'a> MarkupBuilder<'a> {
    pub fn new(src: &Doc, fmt: &'static str, rules: &'a dyn MarkupRules) -> Self {
        Self {
            builder: Builder::new(src, fmt),
            rules,
        }
    }

    pub fn root(&self) -> NodeId {
        self.builder.out.root
    }

    pub fn push_child(&mut self, parent: NodeId, child: NodeId) {
        self.builder.out.push_child(parent, child);
    }

    pub fn into_doc(self) -> Doc {
        self.builder.into_doc()
    }

    /// Keep a comment for a markup target. A markup comment is copied as-is;
    /// a comment from another format is wrapped in `<!--…-->`.
    pub fn markup_comment(&mut self, src: &Doc, id: NodeId) -> NodeId {
        let Some(Node::Comment { span }) = src.node(id) else {
            return self.builder.copy_leaf(src, id);
        };
        let raw = src.slice(*span);
        if raw.starts_with("<!--") {
            return self.builder.copy_leaf(src, id);
        }
        let text = format!("<!--{raw}-->");
        let start = self.builder.out.src.len();
        self.builder.out.src.push_str(&text);
        let end = self.builder.out.src.len();
        self.builder.out.push(Node::Comment {
            span: Span::new(start, end),
        })
    }

    /// Append the children that `id` contributes inside an element.
    pub fn markup_content(
        &mut self,
        src: &Doc,
        id: NodeId,
        parent: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        if self.builder.depth >= MAX_DEPTH {
            return Err(nested_too_deeply());
        }
        self.builder.depth += 1;
        let result = self.markup_content_inner(src, id, parent, out);
        self.builder.depth -= 1;
        result
    }

    fn markup_content_inner(
        &mut self,
        src: &Doc,
        id: NodeId,
        parent: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        match src
            .node(id)
            .ok_or_else(|| RenderError::new("node is outside the document"))?
        {
            Node::Root { .. } => {
                let children: Vec<NodeId> = src
                    .children(src.root)
                    .iter()
                    .copied()
                    .filter(|&id| !is_markup_metadata(src, id))
                    .collect();
                let content: Vec<NodeId> = children
                    .iter()
                    .copied()
                    .filter(|&id| !matches!(src.node(id), Some(Node::Comment { .. })))
                    .collect();
                let all_pairs = !content.is_empty()
                    && content
                        .iter()
                        .all(|&id| matches!(src.node(id), Some(Node::Pair { .. })));
                if all_pairs {
                    for &child in &children {
                        match src.node(child) {
                            Some(Node::Pair { key, value }) => {
                                self.markup_pair(src, *key, *value, out)?;
                            }
                            Some(Node::Comment { .. }) => {
                                out.push(self.markup_comment(src, child));
                            }
                            _ => {}
                        }
                    }
                } else {
                    for child in children {
                        self.markup_content(src, child, None, out)?;
                    }
                }
            }
            Node::Map { .. } => {
                if let Some(projected) = elem_projection(src, id) {
                    out.push(self.build_projected_elem(src, projected)?);
                    return Ok(());
                }
                for &child in src.children(id) {
                    match src.node(child) {
                        Some(Node::Pair { key, value }) => {
                            self.markup_pair(src, *key, *value, out)?;
                        }
                        Some(Node::Comment { .. }) => {
                            out.push(self.markup_comment(src, child));
                        }
                        _ => {}
                    }
                }
            }
            Node::Seq { .. } => {
                self.markup_seq(src, id, parent.unwrap_or("item"), None, out)?;
            }
            Node::Scalar { .. } => out.push(self.builder.copy_leaf(src, id)),
            Node::Raw { span, .. } => {
                if src.fmt == self.builder.out.fmt {
                    out.push(self.builder.copy_leaf(src, id));
                } else {
                    let rules = self.rules;
                    let text = raw_text(src, *span);
                    rules.check_raw(text)?;
                    let node = self.builder.synth(text);
                    out.push(node);
                }
            }
            Node::Comment { .. } => {
                let node = self.markup_comment(src, id);
                out.push(node);
            }
            Node::Elem { .. } => out.push(self.markup_elem(src, id)?),
            Node::Pair { .. } => return Err(RenderError::new("cannot render a bare pair")),
        }
        Ok(())
    }

    fn markup_pair(
        &mut self,
        src: &Doc,
        key: NodeId,
        value: NodeId,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        if matches!(src.node(value), Some(Node::Elem { .. })) {
            out.push(self.markup_elem(src, value)?);
            return Ok(());
        }
        if let Some(projected) = elem_projection(src, value) {
            out.push(self.build_projected_elem(src, projected)?);
            return Ok(());
        }
        let text = key_text(src, key);
        let (name, name_attr) = self.key_element(src, &text, value);
        if matches!(src.node(value), Some(Node::Seq { .. })) {
            self.markup_seq(src, value, &name, name_attr.as_deref(), out)?;
            return Ok(());
        }
        let mut content = Vec::new();
        self.markup_content(src, value, Some(&name), &mut content)?;
        out.push(self.markup_element(&name, name_attr.as_deref(), content));
        Ok(())
    }

    fn markup_seq(
        &mut self,
        src: &Doc,
        seq: NodeId,
        name: &str,
        name_attr: Option<&str>,
        out: &mut Vec<NodeId>,
    ) -> Result<(), RenderError> {
        let children = src.children(seq).to_vec();
        if children.is_empty() {
            out.push(self.markup_element(name, name_attr, Vec::new()));
            return Ok(());
        }
        for child in children {
            if matches!(src.node(child), Some(Node::Comment { .. })) {
                let node = self.markup_comment(src, child);
                out.push(node);
                continue;
            }
            if matches!(src.node(child), Some(Node::Elem { .. })) {
                out.push(self.markup_elem(src, child)?);
                continue;
            }
            if let Some(projected) = elem_projection(src, child) {
                out.push(self.build_projected_elem(src, projected)?);
                continue;
            }
            let mut content = Vec::new();
            self.markup_content(src, child, Some(name), &mut content)?;
            out.push(self.markup_element(name, name_attr, content));
        }
        Ok(())
    }

    /// Copy an XML/HTML element, projecting its children through the same rules.
    pub fn markup_elem(&mut self, src: &Doc, id: NodeId) -> Result<NodeId, RenderError> {
        let Some(Node::Elem {
            name,
            attrs,
            children,
            self_closing,
        }) = src.node(id)
        else {
            return Err(RenderError::new("expected an element node"));
        };
        let parent_name = key_text(src, *name);
        let self_closing = *self_closing;
        let mut content = Vec::new();
        for child in children.clone() {
            self.markup_content(src, child, Some(&parent_name), &mut content)?;
        }
        let has_content = !content.is_empty();
        let (name_text, name_attr) = self.rules.elem_name(&parent_name, has_content);
        let name_id = self.builder.synth(&name_text);
        let mut attr_ids = Vec::new();
        if let Some(value) = name_attr {
            let key = self.builder.synth("name");
            let value = self.builder.synth(&value);
            attr_ids.push(self.builder.pair(key, value));
        }
        for attr in attrs.clone() {
            let Some(Node::Pair { key, value }) = src.node(attr) else {
                continue;
            };
            let key_id = self.builder.copy_leaf(src, *key);
            let value_id = match src.node(*value) {
                Some(Node::Scalar { .. }) => self.builder.copy_leaf(src, *value),
                _ => {
                    let text = src.leaf_text(*value).unwrap_or_default().into_owned();
                    self.builder.synth(&text)
                }
            };
            attr_ids.push(self.builder.pair(key_id, value_id));
        }
        Ok(self.builder.out.push(Node::Elem {
            name: name_id,
            attrs: attr_ids,
            children: content,
            self_closing,
        }))
    }

    /// Rebuild an element from its JSON projection.
    pub fn build_projected_elem(
        &mut self,
        src: &Doc,
        projected: ProjectedElem,
    ) -> Result<NodeId, RenderError> {
        let ProjectedElem {
            name,
            attrs,
            children,
        } = projected;
        let has_content = !children.is_empty();
        let (name, name_attr) = self.rules.projected_name(&name, has_content);
        let name_id = self.builder.synth(&name);
        let mut attr_ids = Vec::new();
        if let Some(value) = name_attr {
            let key = self.builder.synth("name");
            let value = self.builder.synth(&value);
            attr_ids.push(self.builder.pair(key, value));
        }
        for (key, value) in attrs {
            let key = self.builder.synth(&key);
            let value = self.builder.synth(&value);
            attr_ids.push(self.builder.pair(key, value));
        }
        let mut content = Vec::new();
        for child in children {
            self.markup_content(src, child, Some(&name), &mut content)?;
        }
        Ok(self.builder.out.push(Node::Elem {
            name: name_id,
            attrs: attr_ids,
            children: content,
            self_closing: false,
        }))
    }

    /// The element name for a map key, applying the target's content rule.
    fn key_element(&self, src: &Doc, text: &str, value: NodeId) -> (String, Option<String>) {
        let has_content = match src.node(value) {
            Some(Node::Map { children } | Node::Seq { children }) => !children.is_empty(),
            Some(Node::Scalar { .. } | Node::Raw { .. }) => true,
            _ => false,
        };
        self.rules.key_element(text, has_content)
    }

    /// A synthesized element. Empty elements keep an explicit end tag, which
    /// makes `<root></root>` stable across XML and HTML.
    pub fn markup_element(
        &mut self,
        name: &str,
        name_attr: Option<&str>,
        children: Vec<NodeId>,
    ) -> NodeId {
        let name_id = self.builder.synth(name);
        let mut attrs = Vec::new();
        if let Some(value) = name_attr {
            let key = self.builder.synth("name");
            let value = self.builder.synth(value);
            attrs.push(self.builder.pair(key, value));
        }
        self.builder.out.push(Node::Elem {
            name: name_id,
            attrs,
            children,
            self_closing: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_names_round_trip_only_when_valid() {
        assert_eq!(element_name("name"), ("name".into(), None));
        assert_eq!(element_name("a-b.c_1"), ("a-b.c_1".into(), None));
        assert_eq!(
            element_name("2 fast"),
            ("entry".into(), Some("2 fast".into()))
        );
        assert_eq!(element_name(""), ("entry".into(), Some(String::new())));
    }

    #[test]
    fn paths_read_like_jq() {
        let path = vec![
            "a".to_string(),
            "b".to_string(),
            "[2]".to_string(),
            "c".to_string(),
        ];
        assert_eq!(path_string(&path), "a.b[2].c");
    }
}
