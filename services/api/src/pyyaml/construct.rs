//! PyYAML 6.0.3's `SafeConstructor`: a document's nodes into Python objects.
//!
//! Python builds a collection in two steps: its constructor (a generator) yields the empty
//! collection at once, and fills it later, in rounds, each round filling the collections the
//! last one created. So the shallowest error wins, and an alias of a collection still being
//! filled is that very collection. Here the objects are built the same way, in an arena with
//! identities, then turned into [`Value`]s; a collection that holds itself holds
//! [`Value::Recursive`] there.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock};

use chrono::{NaiveDate, NaiveDateTime};
use regex::Regex;
use vt_contracts::python::{points, string_repr};

use super::compose::{Document, Node, NodeId, NodeKind};
use super::event::Mark;
use super::numbers::{Big, py_float, py_int};
use super::value::{SHARED_NAN, Value, exact_integer};
use super::{RECURSION, YamlError, tags};
use crate::pydatetime::{self, PyDateTime};

type ObjId = usize;

/// The most scalar text one document's value holds, each alias of a text counted again
/// (ruling: Python shares one string among its aliases, which a [`Value`] copies; a small file
/// of many aliases to a long text would otherwise exhaust memory where Python read it).
pub const MAX_TEXT: usize = 16 * 1024 * 1024;

/// The refusal of a document past [`MAX_TEXT`] or [`MAX_MERGED_PAIRS`], which `safe_load` reads
/// no further.
pub const TOO_LARGE: &str = "the YAML's aliases repeat too much text";

/// The most pairs one document's merges (`<<`) copy into the mappings that merge them (ruling:
/// a mapping merging nine aliases of one merging nine more grows ninefold a level, past memory
/// in a few hundred bytes, where Python only ran slowly). Six such levels still load.
pub const MAX_MERGED_PAIRS: usize = 1_000_000;

/// A Python object while it is built: collections refer to their items by identity.
#[derive(Debug, Clone)]
enum Obj {
    Null,
    Bool(bool),
    Int(String),
    Float(f64),
    Str(String),
    Binary(Vec<u8>),
    Date(NaiveDate),
    DateTime(PyDateTime),
    List(Vec<ObjId>),
    Dict(Vec<(ObjId, ObjId)>),
    Set(Vec<ObjId>),
    /// `!!omap` and `!!pairs`: a list of tuples.
    Pairs(Vec<(ObjId, ObjId)>),
}

/// The second step of a collection's constructor: filling it.
#[derive(Debug, Clone, Copy)]
enum Fill {
    Seq,
    Map,
    Set,
    Omap,
    Pairs,
}

/// A dictionary key as Python hashes and compares it (`1 == 1.0 == True`, NaN only itself).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Null,
    Number(String),
    Float(u64),
    Nan(ObjId),
    Str(String),
    Bytes(Vec<u8>),
    Date(NaiveDate),
    Naive(NaiveDateTime),
    Instant(NaiveDateTime),
}

/// `SafeConstructor.timestamp_regexp` (`$` as `\n?\z`).
static TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\A(?P<year>[0-9][0-9][0-9][0-9])-(?P<month>[0-9][0-9]?)-(?P<day>[0-9][0-9]?)",
        r"(?:(?:[Tt]|[ \t]+)(?P<hour>[0-9][0-9]?):(?P<minute>[0-9][0-9]):(?P<second>[0-9][0-9])",
        r"(?:\.(?P<fraction>[0-9]*))?",
        r"(?:[ \t]*(?P<tz>Z|(?P<tz_sign>[-+])(?P<tz_hour>[0-9][0-9]?)(?::(?P<tz_minute>[0-9][0-9]))?))?)?",
        r"\n?\z",
    ))
    .expect("a valid timestamp pattern")
});

struct Constructor {
    /// The document's nodes: merges change them, as `flatten_mapping` changes Python's.
    nodes: Vec<Node>,
    objects: Vec<Obj>,
    constructed: HashMap<NodeId, ObjId>,
    recursive: HashSet<NodeId>,
    /// The collections to fill in the next round.
    fills: Vec<(Fill, NodeId, ObjId)>,
    /// `SafeConstructor.nan_value`, once made.
    nan: Option<ObjId>,
    /// The depth of the `construct_object` frame running now, as Python counts frames.
    frame: usize,
    /// A collection's generator, which `construct_document` resumes to fill it.
    generator_frame: usize,
    /// The pairs merges copied so far, against [`MAX_MERGED_PAIRS`].
    merged: usize,
}

/// Python's recursion limit: a frame deeper than this raises `RecursionError`.
const RECURSION_LIMIT: usize = 1000;

/// The api's Python frames below `yaml.load`, from a worker thread's bootstrap down to
/// `_safe_load` (ruling: an estimate; Python's limit depends on the caller's depth).
pub(crate) const CALLER_FRAMES: usize = 11;

/// `construct_document`: the document's value.
///
/// # Errors
/// A `ConstructorError` (`ErrorKind::Yaml`), or an exception Python let escape
/// (`ErrorKind::Escape`), at the node's line.
pub fn construct(document: &Document) -> Result<Value, YamlError> {
    construct_after(document, CALLER_FRAMES)
}

/// [`construct`], with `caller_frames` Python frames below `yaml.load`.
pub(crate) fn construct_after(
    document: &Document,
    caller_frames: usize,
) -> Result<Value, YamlError> {
    let document_frame = caller_frames + 3;
    let mut constructor = Constructor {
        nodes: document.nodes.clone(),
        objects: Vec::new(),
        constructed: HashMap::new(),
        recursive: HashSet::new(),
        fills: Vec::new(),
        nan: None,
        frame: 0,
        generator_frame: document_frame + 1,
        merged: 0,
    };
    let data = constructor.object(document.root, document_frame + 1)?;
    while !constructor.fills.is_empty() {
        let round = std::mem::take(&mut constructor.fills);
        for (fill, node, object) in round {
            constructor.fill(fill, node, object)?;
        }
    }
    constructor.value(data, document.nodes[document.root].start)
}

fn constructor_error(context: Option<(&str, Mark)>, problem: String, mark: Mark) -> YamlError {
    YamlError::marked(
        context.map(|(context, mark)| (context.to_owned(), mark)),
        problem,
        mark,
    )
}

impl Constructor {
    fn add(&mut self, object: Obj) -> ObjId {
        self.objects.push(object);
        self.objects.len() - 1
    }

    fn start(&self, node: NodeId) -> Mark {
        self.nodes[node].start
    }

    fn escape(&self, node: NodeId, text: impl Into<String>) -> YamlError {
        YamlError::escape(text, self.start(node))
    }

    /// `construct_object`, its frame at depth `frame`.
    fn object(&mut self, node: NodeId, frame: usize) -> Result<ObjId, YamlError> {
        self.frame = frame;
        if let Some(&object) = self.constructed.get(&node) {
            return Ok(object);
        }
        if self.recursive.contains(&node) {
            return Err(constructor_error(
                None,
                "found unconstructable recursive node".to_owned(),
                self.start(node),
            ));
        }
        self.recursive.insert(node);
        let tag = self.nodes[node].tag.clone();
        let object = match tag.as_str() {
            tags::NULL => {
                self.scalar(node)?;
                self.add(Obj::Null)
            }
            tags::BOOL => self.boolean(node)?,
            tags::INT => self.integer(node)?,
            tags::FLOAT => self.float(node)?,
            tags::BINARY => self.binary(node)?,
            tags::TIMESTAMP => self.timestamp(node)?,
            tags::STR => {
                let text = self.scalar(node)?;
                self.add(Obj::Str(text))
            }
            tags::OMAP => self.generator(Fill::Omap, Obj::Pairs(Vec::new()), node),
            tags::PAIRS => self.generator(Fill::Pairs, Obj::Pairs(Vec::new()), node),
            tags::SET => self.generator(Fill::Set, Obj::Set(Vec::new()), node),
            tags::SEQ => self.generator(Fill::Seq, Obj::List(Vec::new()), node),
            tags::MAP => self.generator(Fill::Map, Obj::Dict(Vec::new()), node),
            _ => {
                return Err(constructor_error(
                    None,
                    format!(
                        "could not determine a constructor for the tag {}",
                        string_repr(&points(&tag))
                    ),
                    self.start(node),
                ));
            }
        };
        self.constructed.insert(node, object);
        self.recursive.remove(&node);
        Ok(object)
    }

    /// A collection's constructor: the empty collection now, its items in the next round.
    fn generator(&mut self, fill: Fill, empty: Obj, node: NodeId) -> ObjId {
        let object = self.add(empty);
        self.fills.push((fill, node, object));
        object
    }

    /// `SafeConstructor.construct_scalar`, called by a scalar's constructor: a scalar's text, or
    /// the text under a mapping's first `=` key, followed down. Each `=` is one more frame, and
    /// `BaseConstructor.construct_scalar` one more at the end, as Python counts them.
    fn scalar(&self, node: NodeId) -> Result<String, YamlError> {
        let mut current = node;
        // The scalar's constructor, then `construct_scalar`.
        let mut frame = self.frame + 2;
        loop {
            if frame > RECURSION_LIMIT {
                return Err(self.escape(current, RECURSION));
            }
            let NodeKind::Mapping(pairs) = &self.nodes[current].kind else {
                break;
            };
            let Some(&(_, value)) = pairs
                .iter()
                .find(|(key, _)| self.nodes[*key].tag == tags::VALUE)
            else {
                break;
            };
            current = value;
            frame += 1;
        }
        if frame + 1 > RECURSION_LIMIT {
            return Err(self.escape(current, RECURSION));
        }
        match &self.nodes[current].kind {
            NodeKind::Scalar { value, .. } => Ok(value.clone()),
            other => Err(constructor_error(
                None,
                format!("expected a scalar node, but found {}", other.id()),
                self.start(current),
            )),
        }
    }

    fn boolean(&mut self, node: NodeId) -> Result<ObjId, YamlError> {
        let value = self.scalar(node)?.to_lowercase();
        let truth = match value.as_str() {
            "yes" | "true" | "on" => true,
            "no" | "false" | "off" => false,
            // `bool_values[value.lower()]`: a `KeyError`, whose text is the key's `repr`.
            _ => return Err(self.escape(node, string_repr(&points(&value)))),
        };
        Ok(self.add(Obj::Bool(truth)))
    }

    fn integer(&mut self, node: NodeId) -> Result<ObjId, YamlError> {
        let value = self.scalar(node)?.replace('_', "");
        let index_error = || self.escape(node, "string index out of range");
        let first = value.chars().next().ok_or_else(index_error)?;
        let negative = first == '-';
        let value = if matches!(first, '+' | '-') {
            &value[1..]
        } else {
            value.as_str()
        };
        let number = if value == "0" {
            Ok(Big::zero())
        } else if let Some(rest) = value.strip_prefix("0b") {
            py_int(rest, 2)
        } else if let Some(rest) = value.strip_prefix("0x") {
            py_int(rest, 16)
        } else if value.is_empty() {
            return Err(index_error());
        } else if value.starts_with('0') {
            py_int(value, 8)
        } else if value.contains(':') {
            let mut digits = Vec::new();
            for part in value.split(':') {
                digits.push(py_int(part, 10).map_err(|error| self.escape(node, error))?);
            }
            let mut total = Big::zero();
            for digit in &digits {
                total = total.times(60).plus(digit);
            }
            Ok(total)
        } else {
            py_int(value, 10)
        };
        let number = number.map_err(|error| self.escape(node, error))?;
        let number = if negative { number.negated() } else { number };
        Ok(self.add(Obj::Int(number.digits())))
    }

    fn float(&mut self, node: NodeId) -> Result<ObjId, YamlError> {
        let value = self.scalar(node)?.replace('_', "").to_lowercase();
        let first = value
            .chars()
            .next()
            .ok_or_else(|| self.escape(node, "string index out of range"))?;
        let sign = if first == '-' { -1.0 } else { 1.0 };
        let value = if matches!(first, '+' | '-') {
            &value[1..]
        } else {
            value.as_str()
        };
        let float = if value == ".inf" {
            sign * f64::INFINITY
        } else if value == ".nan" {
            if let Some(nan) = self.nan {
                return Ok(nan);
            }
            let nan = self.add(Obj::Float(f64::from_bits(SHARED_NAN)));
            self.nan = Some(nan);
            return Ok(nan);
        } else if value.contains(':') {
            let mut digits = Vec::new();
            for part in value.split(':') {
                digits.push(py_float(part).map_err(|error| self.escape(node, error))?);
            }
            digits.reverse();
            let mut base = 1.0;
            let mut total = 0.0;
            for digit in digits {
                total += digit * base;
                base *= 60.0;
            }
            sign * total
        } else {
            sign * py_float(value).map_err(|error| self.escape(node, error))?
        };
        Ok(self.add(Obj::Float(float)))
    }

    fn binary(&mut self, node: NodeId) -> Result<ObjId, YamlError> {
        let value = self.scalar(node)?;
        if let Some(error) = ascii_error(&value) {
            return Err(constructor_error(
                None,
                format!("failed to convert base64 data into ascii: {error}"),
                self.start(node),
            ));
        }
        let bytes = a2b_base64(value.as_bytes()).map_err(|error| {
            constructor_error(
                None,
                format!("failed to decode base64 data: {error}"),
                self.start(node),
            )
        })?;
        Ok(self.add(Obj::Binary(bytes)))
    }

    fn timestamp(&mut self, node: NodeId) -> Result<ObjId, YamlError> {
        self.scalar(node)?;
        // The regular expression reads `node.value`, which is a list for a mapping.
        let NodeKind::Scalar { value, .. } = &self.nodes[node].kind else {
            return Err(self.escape(node, "expected string or bytes-like object, got 'list'"));
        };
        let Some(found) = TIMESTAMP.captures(value) else {
            return Err(self.escape(node, "'NoneType' object has no attribute 'groupdict'"));
        };
        let group = |name: &str| {
            found
                .name(name)
                .map(|group| group.as_str())
                .filter(|text| !text.is_empty())
        };
        let number = |name: &str| {
            group(name)
                .and_then(|text| text.parse::<i64>().ok())
                .unwrap_or(0)
        };
        let (year, month, day) = (number("year"), number("month"), number("day"));
        if group("hour").is_none() {
            let date =
                pydatetime::date(year, month, day).map_err(|error| self.escape(node, error))?;
            return Ok(self.add(Obj::Date(date)));
        }
        let micro = group("fraction").map_or(0, |fraction| {
            let mut digits: String = fraction.chars().take(6).collect();
            while digits.len() < 6 {
                digits.push('0');
            }
            digits.parse::<i64>().unwrap_or(0)
        });
        let offset = if let Some(sign) = group("tz_sign") {
            let mut seconds = number("tz_hour") * 3600 + number("tz_minute") * 60;
            if sign == "-" {
                seconds = -seconds;
            }
            Some(pydatetime::timezone(seconds).map_err(|error| self.escape(node, error))?)
        } else if group("tz").is_some() {
            Some(pydatetime::timezone(0).map_err(|error| self.escape(node, error))?)
        } else {
            None
        };
        let date = pydatetime::date(year, month, day).map_err(|error| self.escape(node, error))?;
        let time = pydatetime::time(number("hour"), number("minute"), number("second"), micro)
            .map_err(|error| self.escape(node, error))?;
        Ok(self.add(Obj::DateTime(PyDateTime {
            naive: NaiveDateTime::new(date, time),
            offset,
        })))
    }

    /// A collection's second step.
    fn fill(&mut self, fill: Fill, node: NodeId, object: ObjId) -> Result<(), YamlError> {
        match fill {
            Fill::Seq => {
                let items = self.sequence(node)?;
                self.objects[object] = Obj::List(items);
            }
            Fill::Map => {
                let entries = self.mapping(node)?;
                self.objects[object] = Obj::Dict(entries);
            }
            Fill::Set => {
                let entries = self.mapping(node)?;
                self.objects[object] = Obj::Set(entries.into_iter().map(|(key, _)| key).collect());
            }
            Fill::Omap | Fill::Pairs => {
                let context = if matches!(fill, Fill::Omap) {
                    "while constructing an ordered map"
                } else {
                    "while constructing pairs"
                };
                let pairs = self.pairs(node, context)?;
                self.objects[object] = Obj::Pairs(pairs);
            }
        }
        Ok(())
    }

    /// `construct_sequence`.
    fn sequence(&mut self, node: NodeId) -> Result<Vec<ObjId>, YamlError> {
        let NodeKind::Sequence(children) = &self.nodes[node].kind else {
            return Err(constructor_error(
                None,
                format!(
                    "expected a sequence node, but found {}",
                    self.nodes[node].kind.id()
                ),
                self.start(node),
            ));
        };
        let children = children.clone();
        children
            .into_iter()
            .map(|child| self.object(child, self.generator_frame + 2))
            .collect()
    }

    /// `SafeConstructor.construct_mapping`: merges flattened, then each key and value, a key
    /// equal to an earlier one keeping its place and taking the later value.
    fn mapping(&mut self, node: NodeId) -> Result<Vec<(ObjId, ObjId)>, YamlError> {
        if matches!(self.nodes[node].kind, NodeKind::Mapping(_)) {
            self.flatten(node, self.generator_frame + 2)?;
        }
        let NodeKind::Mapping(pairs) = &self.nodes[node].kind else {
            return Err(constructor_error(
                None,
                format!(
                    "expected a mapping node, but found {}",
                    self.nodes[node].kind.id()
                ),
                self.start(node),
            ));
        };
        let pairs = pairs.clone();
        let mut entries: Vec<(ObjId, ObjId)> = Vec::new();
        let mut index: HashMap<Key, usize> = HashMap::new();
        for (key_node, value_node) in pairs {
            let key = self.object(key_node, self.generator_frame + 3)?;
            let Some(hash) = self.key(key) else {
                return Err(constructor_error(
                    Some(("while constructing a mapping", self.start(node))),
                    "found unhashable key".to_owned(),
                    self.start(key_node),
                ));
            };
            let value = self.object(value_node, self.generator_frame + 3)?;
            if let Some(&at) = index.get(&hash) {
                entries[at].1 = value;
            } else {
                index.insert(hash, entries.len());
                entries.push((key, value));
            }
        }
        Ok(entries)
    }

    /// `construct_yaml_omap` and `construct_yaml_pairs`, after their `yield`.
    fn pairs(&mut self, node: NodeId, context: &str) -> Result<Vec<(ObjId, ObjId)>, YamlError> {
        let start = self.start(node);
        let NodeKind::Sequence(subnodes) = &self.nodes[node].kind else {
            return Err(constructor_error(
                Some((context, start)),
                format!(
                    "expected a sequence, but found {}",
                    self.nodes[node].kind.id()
                ),
                start,
            ));
        };
        let subnodes = subnodes.clone();
        let mut pairs = Vec::new();
        for subnode in subnodes {
            let NodeKind::Mapping(items) = &self.nodes[subnode].kind else {
                return Err(constructor_error(
                    Some((context, start)),
                    format!(
                        "expected a mapping of length 1, but found {}",
                        self.nodes[subnode].kind.id()
                    ),
                    self.start(subnode),
                ));
            };
            if items.len() != 1 {
                return Err(constructor_error(
                    Some((context, start)),
                    format!(
                        "expected a single mapping item, but found {} items",
                        items.len()
                    ),
                    self.start(subnode),
                ));
            }
            let (key_node, value_node) = items[0];
            let key = self.object(key_node, self.generator_frame + 1)?;
            let value = self.object(value_node, self.generator_frame + 1)?;
            pairs.push((key, value));
        }
        Ok(pairs)
    }

    /// `flatten_mapping`, its first frame at depth `frame`: `<<` keys replaced by the pairs they
    /// merge (a list of mappings in reverse), `=` keys made `str`. It changes the nodes, as
    /// Python's does. Python calls itself for each merged mapping; here the calls are a stack of
    /// their own, and one deeper than Python's limit raises its `RecursionError`.
    fn flatten(&mut self, node: NodeId, frame: usize) -> Result<(), YamlError> {
        if frame > RECURSION_LIMIT {
            return Err(self.escape(node, RECURSION));
        }
        let mut calls = vec![Flattening::new(node)];
        while let Some(call) = calls.last_mut() {
            if let Some(child) = self.advance(call)? {
                if frame + calls.len() > RECURSION_LIMIT {
                    return Err(self.escape(child, RECURSION));
                }
                calls.push(Flattening::new(child));
                continue;
            }
            let Some(done) = calls.pop() else {
                break;
            };
            let mut merge = done.merge;
            if !merge.is_empty()
                && let NodeKind::Mapping(pairs) = &mut self.nodes[done.node].kind
            {
                merge.append(pairs);
                *pairs = merge;
            }
        }
        Ok(())
    }

    /// One call's work until it calls itself (the mapping to flatten) or returns (`None`).
    fn advance(&mut self, call: &mut Flattening) -> Result<Option<NodeId>, YamlError> {
        loop {
            match &mut call.waiting {
                Waiting::Mapping(value) => {
                    let value = *value;
                    call.waiting = Waiting::Nothing;
                    call.merge.extend(self.merged_pairs(value, call.node)?);
                }
                Waiting::List {
                    subnodes,
                    next,
                    gathered,
                    in_flight,
                } => {
                    if *in_flight {
                        gathered.push(self.merged_pairs(subnodes[*next], call.node)?);
                        *next += 1;
                        *in_flight = false;
                    }
                    if let Some(&subnode) = subnodes.get(*next) {
                        if !matches!(self.nodes[subnode].kind, NodeKind::Mapping(_)) {
                            return Err(constructor_error(
                                Some(("while constructing a mapping", self.start(call.node))),
                                format!(
                                    "expected a mapping for merging, but found {}",
                                    self.nodes[subnode].kind.id()
                                ),
                                self.start(subnode),
                            ));
                        }
                        *in_flight = true;
                        return Ok(Some(subnode));
                    }
                    let mut gathered = std::mem::take(gathered);
                    gathered.reverse();
                    for pairs in gathered {
                        call.merge.extend(pairs);
                    }
                    call.waiting = Waiting::Nothing;
                }
                Waiting::Nothing => {
                    let NodeKind::Mapping(pairs) = &self.nodes[call.node].kind else {
                        return Ok(None);
                    };
                    let Some(&(key, value)) = pairs.get(call.index) else {
                        return Ok(None);
                    };
                    if self.nodes[key].tag == tags::MERGE {
                        if let NodeKind::Mapping(pairs) = &mut self.nodes[call.node].kind {
                            pairs.remove(call.index);
                        }
                        match &self.nodes[value].kind {
                            NodeKind::Mapping(_) => {
                                call.waiting = Waiting::Mapping(value);
                                return Ok(Some(value));
                            }
                            NodeKind::Sequence(subnodes) => {
                                call.waiting = Waiting::List {
                                    subnodes: subnodes.clone(),
                                    next: 0,
                                    gathered: Vec::new(),
                                    in_flight: false,
                                };
                            }
                            NodeKind::Scalar { .. } => {
                                return Err(constructor_error(
                                    Some(("while constructing a mapping", self.start(call.node))),
                                    format!(
                                        "expected a mapping or list of mappings for merging, but \
                                         found {}",
                                        self.nodes[value].kind.id()
                                    ),
                                    self.start(value),
                                ));
                            }
                        }
                    } else {
                        if self.nodes[key].tag == tags::VALUE {
                            tags::STR.clone_into(&mut self.nodes[key].tag);
                        }
                        call.index += 1;
                    }
                }
            }
        }
    }

    /// A merged mapping node's pairs, as they are now, counted against [`MAX_MERGED_PAIRS`]
    /// before they are copied; past it, [`TOO_LARGE`] at the mapping that merges them.
    fn merged_pairs(
        &mut self,
        node: NodeId,
        merging: NodeId,
    ) -> Result<Vec<(NodeId, NodeId)>, YamlError> {
        let NodeKind::Mapping(pairs) = &self.nodes[node].kind else {
            return Ok(Vec::new());
        };
        self.merged = self.merged.saturating_add(pairs.len());
        if self.merged > MAX_MERGED_PAIRS {
            return Err(YamlError::marked(None, TOO_LARGE, self.start(merging)));
        }
        Ok(pairs.clone())
    }

    /// The key a hashable object is, or `None` for a list, dict or set.
    fn key(&self, object: ObjId) -> Option<Key> {
        Some(match &self.objects[object] {
            Obj::Null => Key::Null,
            Obj::Bool(truth) => Key::Number(if *truth { "1" } else { "0" }.to_owned()),
            Obj::Int(digits) => Key::Number(digits.clone()),
            Obj::Float(float) if float.is_nan() => Key::Nan(object),
            Obj::Float(float) => {
                exact_integer(*float).map_or(Key::Float(float.to_bits()), Key::Number)
            }
            Obj::Str(text) => Key::Str(text.clone()),
            Obj::Binary(bytes) => Key::Bytes(bytes.clone()),
            Obj::Date(date) => Key::Date(*date),
            Obj::DateTime(datetime) => match datetime.utc() {
                Some(instant) => Key::Instant(instant),
                None => Key::Naive(datetime.naive),
            },
            Obj::List(_) | Obj::Dict(_) | Obj::Set(_) | Obj::Pairs(_) => return None,
        })
    }

    /// The object as a [`Value`]: shared objects stay shared, and a collection reached again
    /// while it is being turned is [`Value::Recursive`]. Depth first and in order, as a
    /// recursion would go, but on a stack of its own, so that a deep document needs no deep
    /// call stack.
    ///
    /// # Errors
    /// [`TOO_LARGE`], at `mark`, past [`MAX_TEXT`] of scalar text.
    fn value(&self, root: ObjId, mark: Mark) -> Result<Value, YamlError> {
        let mut converted: HashMap<ObjId, Value> = HashMap::new();
        let mut open: HashSet<ObjId> = HashSet::new();
        let mut text = 0_usize;
        let mut count = |value: &Value| -> Result<(), YamlError> {
            text += match value {
                Value::Str(copied) | Value::Int(copied) => copied.len(),
                Value::Binary(bytes) => bytes.len(),
                _ => 0,
            };
            if text > MAX_TEXT {
                return Err(YamlError::marked(None, TOO_LARGE, mark));
            }
            Ok(())
        };
        if let Some(value) = self.ready(root, &converted, &open) {
            count(&value)?;
            return Ok(value);
        }
        open.insert(root);
        let mut stack = vec![Turning::new(root, self.items(root))];
        while let Some(top) = stack.last_mut() {
            if let Some(&item) = top.items.get(top.done.len()) {
                if let Some(value) = self.ready(item, &converted, &open) {
                    count(&value)?;
                    top.done.push(value);
                } else {
                    open.insert(item);
                    stack.push(Turning::new(item, self.items(item)));
                }
                continue;
            }
            let Some(finished) = stack.pop() else {
                break;
            };
            let value = self.assemble(finished.object, finished.done);
            open.remove(&finished.object);
            converted.insert(finished.object, value.clone());
            match stack.last_mut() {
                Some(parent) => parent.done.push(value),
                None => return Ok(value),
            }
        }
        Ok(Value::Null)
    }

    /// The value of an object that needs no turning: one already turned, a collection being
    /// turned ([`Value::Recursive`]), or a scalar.
    fn ready(
        &self,
        object: ObjId,
        converted: &HashMap<ObjId, Value>,
        open: &HashSet<ObjId>,
    ) -> Option<Value> {
        if let Some(value) = converted.get(&object) {
            return Some(value.clone());
        }
        if open.contains(&object) {
            return Some(Value::Recursive);
        }
        scalar_value(&self.objects[object])
    }

    /// A collection's items in order, a mapping's as key, value, key, value.
    fn items(&self, object: ObjId) -> Vec<ObjId> {
        match &self.objects[object] {
            Obj::List(items) | Obj::Set(items) => items.clone(),
            Obj::Dict(entries) | Obj::Pairs(entries) => entries
                .iter()
                .flat_map(|&(key, value)| [key, value])
                .collect(),
            _ => Vec::new(),
        }
    }

    /// A collection's value from its items' values, in [`Constructor::items`]' order.
    fn assemble(&self, object: ObjId, done: Vec<Value>) -> Value {
        match &self.objects[object] {
            Obj::List(_) => Value::Seq(Arc::new(done)),
            Obj::Set(_) => Value::Set(Arc::new(done)),
            Obj::Dict(_) => Value::Map(Arc::new(pairs_of(done))),
            Obj::Pairs(_) => Value::Pairs(Arc::new(pairs_of(done))),
            scalar => scalar_value(scalar).unwrap_or(Value::Null),
        }
    }
}

/// One `flatten_mapping` call: its node, its `merge` list, the index of the pair it is at, and
/// what it waits for.
struct Flattening {
    node: NodeId,
    merge: Vec<(NodeId, NodeId)>,
    index: usize,
    waiting: Waiting,
}

impl Flattening {
    fn new(node: NodeId) -> Self {
        Self {
            node,
            merge: Vec::new(),
            index: 0,
            waiting: Waiting::Nothing,
        }
    }
}

/// What a `flatten_mapping` call waits for.
enum Waiting {
    /// Nothing: it goes on through its pairs.
    Nothing,
    /// The merged mapping it is flattening, whose pairs then extend its `merge`.
    Mapping(NodeId),
    /// A merged list: its items, the next one, the pairs of those flattened so far, and whether
    /// `subnodes[next]` is being flattened now.
    List {
        subnodes: Vec<NodeId>,
        next: usize,
        gathered: Vec<Vec<(NodeId, NodeId)>>,
        in_flight: bool,
    },
}

/// A collection being turned into a [`Value`]: its items, and the values of those turned so far.
struct Turning {
    object: ObjId,
    items: Vec<ObjId>,
    done: Vec<Value>,
}

impl Turning {
    fn new(object: ObjId, items: Vec<ObjId>) -> Self {
        let done = Vec::with_capacity(items.len());
        Self {
            object,
            items,
            done,
        }
    }
}

/// A scalar object's value; `None` for a collection.
fn scalar_value(object: &Obj) -> Option<Value> {
    Some(match object {
        Obj::Null => Value::Null,
        Obj::Bool(truth) => Value::Bool(*truth),
        Obj::Int(digits) => Value::Int(digits.clone()),
        Obj::Float(float) => Value::Float(*float),
        Obj::Str(text) => Value::Str(text.clone()),
        Obj::Binary(bytes) => Value::Binary(bytes.clone()),
        Obj::Date(date) => Value::Date(*date),
        Obj::DateTime(datetime) => Value::DateTime(*datetime),
        Obj::List(_) | Obj::Dict(_) | Obj::Set(_) | Obj::Pairs(_) => return None,
    })
}

/// Key, value, key, value… as pairs.
fn pairs_of(values: Vec<Value>) -> Vec<(Value, Value)> {
    let mut pairs = Vec::with_capacity(values.len() / 2);
    let mut values = values.into_iter();
    while let (Some(key), Some(value)) = (values.next(), values.next()) {
        pairs.push((key, value));
    }
    pairs
}

/// `str.encode('ascii')`'s `UnicodeEncodeError` text for `text`, if it has a non-ASCII
/// character: the first run of them, by position in characters.
fn ascii_error(text: &str) -> Option<String> {
    let characters: Vec<char> = text.chars().collect();
    let start = characters.iter().position(|c| !c.is_ascii())?;
    let end = characters[start..]
        .iter()
        .position(char::is_ascii)
        .map_or(characters.len(), |length| start + length);
    if end - start == 1 {
        let code = u32::from(characters[start]);
        let shown = if code <= 0xff {
            format!("\\x{code:02x}")
        } else if code <= 0xffff {
            format!("\\u{code:04x}")
        } else {
            format!("\\U{code:08x}")
        };
        Some(format!(
            "'ascii' codec can't encode character '{shown}' in position {start}: ordinal not in range(128)"
        ))
    } else {
        Some(format!(
            "'ascii' codec can't encode characters in position {start}-{}: ordinal not in range(128)",
            end - 1
        ))
    }
}

/// `binascii.a2b_base64` as Python 3.14 runs it, not strict: characters outside the alphabet
/// are skipped, and so is `=` except at the end, where the `=`s after the last data character
/// must complete its group of four.
fn a2b_base64(text: &[u8]) -> Result<Vec<u8>, String> {
    let decode = |byte: u8| -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let mut quad = 0_u8;
    let mut left = 0_u8;
    let mut pads = 0_usize;
    let mut data = 0_usize;
    for &byte in text {
        if byte == b'=' {
            if quad >= 2 {
                pads += 1;
            }
            continue;
        }
        let Some(value) = decode(byte) else {
            continue;
        };
        data += 1;
        pads = 0;
        match quad {
            0 => {
                quad = 1;
                left = value;
            }
            1 => {
                quad = 2;
                bytes.push((left << 2) | (value >> 4));
                left = value & 0x0f;
            }
            2 => {
                quad = 3;
                bytes.push((left << 4) | (value >> 2));
                left = value & 0x03;
            }
            _ => {
                quad = 0;
                bytes.push((left << 6) | value);
                left = 0;
            }
        }
    }
    match quad {
        0 => Ok(bytes),
        1 => Err(format!(
            "Invalid base64-encoded string: number of data characters ({data}) cannot be 1 more \
             than a multiple of 4"
        )),
        _ if usize::from(quad) + pads >= 4 => Ok(bytes),
        _ => Err("Incorrect padding".to_owned()),
    }
}
