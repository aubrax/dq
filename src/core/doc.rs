//! Format-neutral, arena-based document tree.
//!
//! Every format parses into this tree, so queries, traversal and output never
//! have to know where a document came from. Leaf nodes refer to their source
//! text through [`Span`]s into [`Doc::src`].

use std::borrow::Cow;
use std::cell::OnceCell;
use std::fmt;

use super::traverse::Roles;

/// Index into [`Doc::arena`].
pub type NodeId = u32;

/// Byte range into [`Doc::src`].
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const EMPTY: Span = Span { start: 0, end: 0 };

    pub fn new(start: usize, end: usize) -> Self {
        Self {
            start: start as u32,
            end: end as u32,
        }
    }

    pub fn len(self) -> usize {
        (self.end - self.start) as usize
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// The smallest span covering both spans.
    pub fn hull(self, other: Self) -> Self {
        Self {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
        }
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.start, self.end)
    }
}

/// What a scalar leaf holds. `Raw` is text the format did not classify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScalarKind {
    Str,
    Int,
    Float,
    Bool,
    Null,
    Raw,
}

/// Token classes a format can report for colouring and diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokKind {
    Key,
    Attr,
    Str,
    Num,
    Bool,
    Null,
    Punct,
    Comment,
    Tag,
    Decl,
    Raw,
}

impl TokKind {
    /// Number of token kinds, for table-sized arrays.
    pub const COUNT: usize = 11;

    /// Index into a `[_; TokKind::COUNT]` table.
    pub const fn index(self) -> usize {
        match self {
            TokKind::Key => 0,
            TokKind::Attr => 1,
            TokKind::Str => 2,
            TokKind::Num => 3,
            TokKind::Bool => 4,
            TokKind::Null => 5,
            TokKind::Punct => 6,
            TokKind::Comment => 7,
            TokKind::Tag => 8,
            TokKind::Decl => 9,
            TokKind::Raw => 10,
        }
    }

    /// The default token class for a tree node. Formats with richer
    /// classification override [`crate::formats::Format::tok`].
    pub fn from_node(doc: &Doc, id: NodeId) -> Self {
        match doc.node(id) {
            Some(Node::Root { .. } | Node::Map { .. } | Node::Seq { .. } | Node::Pair { .. }) => {
                TokKind::Punct
            }
            Some(Node::Elem { .. }) => TokKind::Tag,
            Some(Node::Scalar { kind, .. }) => match kind {
                ScalarKind::Str => TokKind::Str,
                ScalarKind::Int | ScalarKind::Float => TokKind::Num,
                ScalarKind::Bool => TokKind::Bool,
                ScalarKind::Null => TokKind::Null,
                ScalarKind::Raw => TokKind::Raw,
            },
            Some(Node::Comment { .. }) => TokKind::Comment,
            Some(Node::Raw { kind, .. }) => *kind,
            None => TokKind::Raw,
        }
    }
}

/// One node of the document tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    Root {
        children: Vec<NodeId>,
    },
    Map {
        children: Vec<NodeId>,
    },
    Seq {
        children: Vec<NodeId>,
    },
    Pair {
        key: NodeId,
        value: NodeId,
    },
    Elem {
        name: NodeId,
        attrs: Vec<NodeId>,
        children: Vec<NodeId>,
        self_closing: bool,
    },
    Scalar {
        kind: ScalarKind,
        span: Span,
    },
    Comment {
        span: Span,
    },
    Raw {
        kind: TokKind,
        span: Span,
    },
}

/// A parsed document: normalised source text, arena and root node.
#[derive(Debug)]
pub struct Doc {
    pub src: String,
    pub root: NodeId,
    pub fmt: &'static str,
    pub arena: Vec<Node>,
    /// Structural roles, derived by one walk on first use.
    roles: OnceCell<Roles>,
}

impl Doc {
    /// An empty document whose arena holds only the synthetic root.
    pub fn new(fmt: &'static str) -> Self {
        Self {
            src: String::new(),
            root: 0,
            fmt,
            arena: vec![Node::Root {
                children: Vec::new(),
            }],
            roles: OnceCell::new(),
        }
    }

    pub fn push(&mut self, node: Node) -> NodeId {
        let id = NodeId::try_from(self.arena.len()).expect("document arena exhausted");
        self.arena.push(node);
        id
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.arena.get(id as usize)
    }

    pub fn node_mut(&mut self, id: NodeId) -> Option<&mut Node> {
        self.arena.get_mut(id as usize)
    }

    /// Structural roles of the tree, computed by a single walk and then cached;
    /// the tree must not change afterwards. A pair key, element name, attribute
    /// or comment keeps its role even when only part of the document is
    /// rendered.
    pub fn roles(&self) -> &Roles {
        self.roles.get_or_init(|| Roles::of(self))
    }

    /// Source text behind a span; empty when the span is out of bounds.
    pub fn slice(&self, span: Span) -> &str {
        self.src
            .get(span.start as usize..span.end as usize)
            .unwrap_or("")
    }

    /// Container children in document order; empty for leaves and pairs.
    pub fn children(&self, id: NodeId) -> &[NodeId] {
        match self.node(id) {
            Some(
                Node::Root { children }
                | Node::Map { children }
                | Node::Seq { children }
                | Node::Elem { children, .. },
            ) => children,
            _ => &[],
        }
    }

    /// Append `child` to a container's children.
    pub fn push_child(&mut self, parent: NodeId, child: NodeId) {
        if let Some(
            Node::Root { children }
            | Node::Map { children }
            | Node::Seq { children }
            | Node::Elem { children, .. },
        ) = self.node_mut(parent)
        {
            children.push(child);
        }
    }

    /// Text of a leaf, with quoted strings decoded. Containers have no text.
    pub fn leaf_text(&self, id: NodeId) -> Option<Cow<'_, str>> {
        match self.node(id)? {
            Node::Scalar {
                kind: ScalarKind::Str,
                span,
            } => Some(Cow::Owned(unescape(self.slice(*span)))),
            Node::Scalar { span, .. } | Node::Comment { span } | Node::Raw { span, .. } => {
                Some(Cow::Borrowed(self.slice(*span)))
            }
            _ => None,
        }
    }

    /// Span of any node: leaves carry one, containers get the hull of their
    /// children. Used by diagnostics and by tests that check span sanity.
    pub fn span(&self, id: NodeId) -> Span {
        match self.node(id) {
            Some(Node::Scalar { span, .. } | Node::Comment { span } | Node::Raw { span, .. }) => {
                *span
            }
            Some(Node::Pair { key, value }) => self.span(*key).hull(self.span(*value)),
            Some(Node::Root { children } | Node::Map { children } | Node::Seq { children }) => {
                hull_all(self, children)
            }
            Some(Node::Elem {
                name,
                attrs,
                children,
                ..
            }) => {
                let mut span = self.span(*name);
                for &attr in attrs {
                    span = span.hull(self.span(attr));
                }
                for &child in children {
                    span = span.hull(self.span(child));
                }
                span
            }
            None => Span::EMPTY,
        }
    }
}

fn hull_all(doc: &Doc, children: &[NodeId]) -> Span {
    let Some(&first) = children.first() else {
        return Span::EMPTY;
    };
    children
        .iter()
        .skip(1)
        .fold(doc.span(first), |span, &child| span.hull(doc.span(child)))
}

/// Decode a quoted string body according to JSON escape rules. The parser has
/// already validated the input, so unreadable escapes become U+FFFD instead of
/// failing.
pub fn unescape(text: &str) -> String {
    let body = text
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(text);
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000c}'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('u') => push_unicode(&mut out, &mut chars),
            Some(other) => out.push(other),
            None => break,
        }
    }
    out
}

fn push_unicode(out: &mut String, chars: &mut std::str::Chars<'_>) {
    let Some(mut code) = read_hex4(chars) else {
        out.push('\u{fffd}');
        return;
    };
    if (0xd800..0xdc00).contains(&code) {
        // A high surrogate is only valid as the first half of a pair.
        if chars.next() != Some('\\') || chars.next() != Some('u') {
            out.push('\u{fffd}');
            return;
        }
        let Some(low) = read_hex4(chars) else {
            out.push('\u{fffd}');
            return;
        };
        if (0xdc00..0xe000).contains(&low) {
            code = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
        } else {
            out.push('\u{fffd}');
            return;
        }
    }
    match char::from_u32(code) {
        Some(ch) => out.push(ch),
        None => out.push('\u{fffd}'),
    }
}

fn read_hex4(chars: &mut std::str::Chars<'_>) -> Option<u32> {
    let mut code = 0_u32;
    for _ in 0..4 {
        code = code * 16 + chars.next()?.to_digit(16)?;
    }
    Some(code)
}
