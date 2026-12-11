//! PyYAML's `Composer`: events into one document's nodes (`get_single_node`), with anchors and
//! aliases, and pure PyYAML's messages. It is iterative, and refuses nesting deeper than
//! [`MAX_DEPTH`].

use std::collections::HashMap;

use vt_contracts::python::{points, string_repr};

use super::YamlError;
use super::event::{Event, EventKind, Mark, ScalarStyle};
use super::resolve::resolve_scalar;
use super::tags;

/// The deepest nesting of collections read. Python loaded 10,000 levels (its constructor is
/// iterative); deeper nesting is refused here (ruling).
pub const MAX_DEPTH: usize = 1000;

pub type NodeId = usize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Scalar { value: String, style: ScalarStyle },
    Sequence(Vec<NodeId>),
    Mapping(Vec<(NodeId, NodeId)>),
}

impl NodeKind {
    /// PyYAML's `node.id`.
    #[must_use]
    pub const fn id(&self) -> &'static str {
        match self {
            Self::Scalar { .. } => "scalar",
            Self::Sequence(_) => "sequence",
            Self::Mapping(_) => "mapping",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub tag: String,
    pub kind: NodeKind,
    pub start: Mark,
    pub end: Mark,
}

/// One document: its nodes (an alias is a second reference to a node) and its root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    pub nodes: Vec<Node>,
    pub root: NodeId,
}

/// The events, one at a time, with a look at the next.
struct Events<'a> {
    events: &'a mut dyn Iterator<Item = Result<Event, YamlError>>,
    next: Option<Event>,
}

impl Events<'_> {
    fn peek(&mut self) -> Result<&Event, YamlError> {
        if self.next.is_none() {
            let event = self.events.next().unwrap_or_else(|| {
                Err(YamlError::marked(
                    None,
                    "unexpected end of the events",
                    Mark::default(),
                ))
            })?;
            self.next = Some(event);
        }
        Ok(self.next.as_ref().expect("just filled"))
    }

    fn get(&mut self) -> Result<Event, YamlError> {
        self.peek()?;
        Ok(self.next.take().expect("just peeked"))
    }

    fn at_stream_end(&mut self) -> Result<bool, YamlError> {
        Ok(matches!(self.peek()?.kind, EventKind::StreamEnd))
    }
}

/// `get_single_node`: the stream's one document, or `None` for an empty stream.
///
/// # Errors
/// The events' own error, or the composer's: an undefined alias, a duplicate anchor, a second
/// document, or nesting deeper than [`MAX_DEPTH`].
pub fn compose(
    events: &mut dyn Iterator<Item = Result<Event, YamlError>>,
) -> Result<Option<Document>, YamlError> {
    let mut events = Events { events, next: None };
    // Drop the STREAM-START event.
    events.get()?;
    let mut document = None;
    if !events.at_stream_end()? {
        document = Some(compose_document(&mut events)?);
    }
    if !events.at_stream_end()? {
        let event = events.get()?;
        let start = document
            .as_ref()
            .map_or_else(Mark::default, |document: &Document| {
                document.nodes[document.root].start
            });
        return Err(YamlError::marked(
            Some(("expected a single document in the stream".to_owned(), start)),
            "but found another document",
            event.start,
        ));
    }
    // Drop the STREAM-END event.
    events.get()?;
    Ok(document)
}

/// An open collection, waiting for its items.
struct Open {
    node: NodeId,
    /// A mapping's key, waiting for its value.
    key: Option<NodeId>,
}

fn compose_document(events: &mut Events<'_>) -> Result<Document, YamlError> {
    // Drop the DOCUMENT-START event.
    events.get()?;
    let mut nodes: Vec<Node> = Vec::new();
    let mut anchors: HashMap<String, NodeId> = HashMap::new();
    let mut open: Vec<Open> = Vec::new();
    let root = loop {
        let event = events.get()?;
        let sequence = matches!(event.kind, EventKind::SequenceStart { .. });
        let (anchor, node) = match event.kind {
            EventKind::Alias { anchor } => {
                let Some(&node) = anchors.get(&anchor) else {
                    return Err(YamlError::marked(
                        None,
                        format!("found undefined alias {}", string_repr(&points(&anchor))),
                        event.start,
                    ));
                };
                (None, Some(node))
            }
            EventKind::Scalar {
                anchor,
                tag,
                implicit,
                value,
                style,
            } => {
                check_anchor(&anchors, &nodes, anchor.as_deref(), event.start)?;
                let tag = match tag {
                    Some(tag) if tag != "!" => tag,
                    _ => resolve_scalar(&value, implicit).to_owned(),
                };
                nodes.push(Node {
                    tag,
                    kind: NodeKind::Scalar { value, style },
                    start: event.start,
                    end: event.end,
                });
                (anchor, Some(nodes.len() - 1))
            }
            EventKind::SequenceStart { anchor, tag, .. }
            | EventKind::MappingStart { anchor, tag, .. } => {
                check_anchor(&anchors, &nodes, anchor.as_deref(), event.start)?;
                if open.len() >= MAX_DEPTH {
                    return Err(YamlError::marked(
                        None,
                        "the YAML is nested too deeply",
                        event.start,
                    ));
                }
                let node = push_collection(&mut nodes, tag, sequence, event.start, event.end);
                if let Some(anchor) = anchor {
                    anchors.insert(anchor, node);
                }
                if let Some(parent) = open.last_mut() {
                    attach(&mut nodes, parent, node);
                }
                open.push(Open { node, key: None });
                continue;
            }
            EventKind::SequenceEnd | EventKind::MappingEnd => {
                let Some(closed) = open.pop() else {
                    return Err(YamlError::marked(
                        None,
                        "unexpected end of a collection",
                        event.start,
                    ));
                };
                nodes[closed.node].end = event.end;
                if open.is_empty() {
                    break closed.node;
                }
                continue;
            }
            _ => {
                return Err(YamlError::marked(None, "unexpected event", event.start));
            }
        };
        let Some(node) = node else { continue };
        if let Some(anchor) = anchor {
            anchors.insert(anchor, node);
        }
        match open.last_mut() {
            Some(parent) => attach(&mut nodes, parent, node),
            None => break node,
        }
    };
    // Drop the DOCUMENT-END event.
    events.get()?;
    Ok(Document { nodes, root })
}

/// A new, empty collection node: its tag, else the sequence's or the mapping's.
fn push_collection(
    nodes: &mut Vec<Node>,
    tag: Option<String>,
    sequence: bool,
    start: Mark,
    end: Mark,
) -> NodeId {
    let (implied, kind) = if sequence {
        (tags::SEQ, NodeKind::Sequence(Vec::new()))
    } else {
        (tags::MAP, NodeKind::Mapping(Vec::new()))
    };
    let tag = match tag {
        Some(tag) if tag != "!" => tag,
        _ => implied.to_owned(),
    };
    nodes.push(Node {
        tag,
        kind,
        start,
        end,
    });
    nodes.len() - 1
}

/// A second node with an anchor already used.
fn check_anchor(
    anchors: &HashMap<String, NodeId>,
    nodes: &[Node],
    anchor: Option<&str>,
    at: Mark,
) -> Result<(), YamlError> {
    if let Some(anchor) = anchor
        && let Some(&first) = anchors.get(anchor)
    {
        return Err(YamlError::marked(
            Some((
                format!(
                    "found duplicate anchor {}; first occurrence",
                    string_repr(&points(anchor))
                ),
                nodes[first].start,
            )),
            "second occurrence",
            at,
        ));
    }
    Ok(())
}

/// `node` as the open collection's next item, or a mapping's key then value.
fn attach(nodes: &mut [Node], parent: &mut Open, node: NodeId) {
    match &mut nodes[parent.node].kind {
        NodeKind::Sequence(items) => items.push(node),
        NodeKind::Mapping(pairs) => match parent.key.take() {
            Some(key) => pairs.push((key, node)),
            None => parent.key = Some(node),
        },
        NodeKind::Scalar { .. } => {}
    }
}
