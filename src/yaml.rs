//! The value tree used for every YAML and JSON document, and a strict YAML
//! loader built on `saphyr-parser` events.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use saphyr_parser::{Event, Parser, ScalarStyle, Span, Tag};

use crate::error::{ProfilerError, Result, Stage};

/// A YAML 1.2 core-schema / JSON value.
///
/// Maps keep insertion order. Non-finite floats never appear: the loader
/// rejects `.inf` and `.nan`.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Seq(Vec<Value>),
    Map(Map),
}

/// A map with string keys, in insertion order, with unique keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Map {
    entries: Vec<(String, Value)>,
}

impl Map {
    pub fn new() -> Self {
        Map {
            entries: Vec::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// Inserts at the end, or replaces in place when the key exists.
    /// Returns the old value.
    pub fn insert(&mut self, key: impl Into<String>, value: Value) -> Option<Value> {
        let key = key.into();
        if let Some(slot) = self.get_mut(&key) {
            return Some(std::mem::replace(slot, value));
        }
        self.entries.push((key, value));
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<Value> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        Some(self.entries.remove(index).1)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(k, _)| k)
    }

    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.entries.iter().map(|(_, v)| v)
    }

    /// Sorts the entries by key, comparing UTF-8 bytes.
    pub fn sort_keys(&mut self) {
        self.entries.sort_by(|a, b| a.0.cmp(&b.0));
    }

    /// Appends without looking for an existing key. The caller must know the
    /// key is new (the loader checks keys with a hash set first).
    pub(crate) fn push_new(&mut self, key: String, value: Value) {
        self.entries.push((key, value));
    }
}

impl FromIterator<(String, Value)> for Map {
    /// Later duplicates replace earlier ones in place.
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        let mut map = Map::new();
        for (k, v) in iter {
            map.insert(k, v);
        }
        map
    }
}

impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_seq(&self) -> Option<&[Value]> {
        match self {
            Value::Seq(items) => Some(items),
            _ => None,
        }
    }

    pub fn as_map(&self) -> Option<&Map> {
        match self {
            Value::Map(map) => Some(map),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    /// Map lookup; `None` when this is not a map or the key is absent.
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_map()?.get(key)
    }

    /// Shorthand for a string field of a map.
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    /// A sequence field of a map; an absent key gives an empty slice.
    pub fn get_seq(&self, key: &str) -> &[Value] {
        self.get(key).and_then(Value::as_seq).unwrap_or(&[])
    }

    /// The JSON Schema type name: null, boolean, integer, number, string, array or object.
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Null => "null",
            Value::Bool(_) => "boolean",
            Value::Int(_) => "integer",
            Value::Float(_) => "number",
            Value::String(_) => "string",
            Value::Seq(_) => "array",
            Value::Map(_) => "object",
        }
    }

    /// Converts to `serde_json::Value` (for the JSON Schema validator).
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            Value::Null => serde_json::Value::Null,
            Value::Bool(b) => serde_json::Value::Bool(*b),
            Value::Int(i) => serde_json::Value::from(*i),
            Value::Float(f) => serde_json::Number::from_f64(*f)
                .map(serde_json::Value::Number)
                .unwrap_or(serde_json::Value::Null),
            Value::String(s) => serde_json::Value::String(s.clone()),
            Value::Seq(items) => {
                serde_json::Value::Array(items.iter().map(Value::to_json).collect())
            }
            Value::Map(map) => serde_json::Value::Object(
                map.iter().map(|(k, v)| (k.clone(), v.to_json())).collect(),
            ),
        }
    }

    /// Converts from `serde_json::Value` (cargo metadata and tests).
    /// Integers outside i64 become floats.
    pub fn from_json(value: &serde_json::Value) -> Value {
        match value {
            serde_json::Value::Null => Value::Null,
            serde_json::Value::Bool(b) => Value::Bool(*b),
            serde_json::Value::Number(n) => match n.as_i64() {
                Some(i) => Value::Int(i),
                None => Value::Float(n.as_f64().unwrap_or(0.0)),
            },
            serde_json::Value::String(s) => Value::String(s.clone()),
            serde_json::Value::Array(items) => {
                Value::Seq(items.iter().map(Value::from_json).collect())
            }
            serde_json::Value::Object(map) => Value::Map(
                map.iter()
                    .map(|(k, v)| (k.clone(), Value::from_json(v)))
                    .collect(),
            ),
        }
    }
}

/// Limits applied while loading untrusted YAML.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// How many alias nodes (`*name`) are allowed. 0 also rejects anchors.
    pub max_aliases: usize,
    /// The deepest nesting of collections.
    pub max_depth: usize,
    /// The total number of nodes after aliases are expanded.
    pub max_nodes: usize,
}

impl Limits {
    /// For extension definitions: 100 aliases, depth 256, 1,000,000 nodes.
    pub const DEFAULT: Limits = Limits {
        max_aliases: 100,
        max_depth: 256,
        max_nodes: 1_000_000,
    };
    /// For every generated resource other than the extension definition: no anchors or aliases.
    pub const NO_ALIASES: Limits = Limits {
        max_aliases: 0,
        max_depth: 256,
        max_nodes: 1_000_000,
    };
}

/// Parses one YAML document into a [`Value`].
///
/// Rules (all failures use `stage`, location `<origin>:<line>:<col>` when the
/// parser gives a position, else `<origin>`):
/// - exactly one document; an empty stream is an error ("is empty");
/// - YAML 1.2 core schema for plain scalars ([`resolve_plain`]); quoted and
///   block scalars are strings;
/// - only the tags `!!str`, `!!int`, `!!float`, `!!bool`, `!!null`, `!!map`, `!!seq`;
/// - mapping keys must be scalars that resolve to strings ("keys must be strings");
///   a plain `<<` key is refused ("merge keys are not supported");
/// - duplicate keys are an error ("duplicate key \"k\"");
/// - `.inf`/`.nan` and integers outside i64 are errors;
/// - the [`Limits`] are enforced; an alias is expanded by copying the anchored value.
pub fn parse(text: &str, origin: &str, stage: Stage, limits: &Limits) -> Result<Value> {
    Loader {
        origin,
        stage,
        limits,
        stack: Vec::new(),
        anchors: HashMap::new(),
        nodes: 0,
        aliases: 0,
        root: None,
    }
    .run(text)
}

/// Reads a file (64 MiB cap, UTF-8, no BOM) and parses it with [`parse`].
/// The root must be a mapping ("must be a YAML mapping").
pub fn load(path: &Path, origin: &str, stage: Stage, limits: &Limits) -> Result<Value> {
    let text = crate::read::read_utf8(path, origin, stage)?;
    let value = parse(&text, origin, stage, limits)?;
    if value.as_map().is_none() {
        return Err(ProfilerError::at(stage, origin, "must be a YAML mapping"));
    }
    Ok(value)
}

/// Resolves the text of a plain scalar with the YAML 1.2 core schema:
/// `null`/`Null`/`NULL`/`~`/empty → Null; `true`/`True`/`TRUE`/`false`/`False`/`FALSE` → Bool;
/// `[-+]?[0-9]+`, `0o[0-7]+`, `0x[0-9a-fA-F]+` → Int; `[-+]?(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?`
/// → Float; `[-+]?\.(inf|Inf|INF)` and `\.(nan|NaN|NAN)` → Float (the loader then rejects them);
/// anything else → String.
///
/// An integer that does not fit in i64 resolves to a Float here (so it is
/// still "not a string"); the loader rejects it.
pub fn resolve_plain(text: &str) -> Value {
    match classify(text) {
        Plain::Null => Value::Null,
        Plain::Bool(b) => Value::Bool(b),
        Plain::Int(Some(i)) => Value::Int(i),
        Plain::Int(None) => Value::Float(text.parse::<f64>().unwrap_or(f64::INFINITY)),
        Plain::Float(f) => Value::Float(f),
        Plain::Str => Value::String(text.to_owned()),
    }
}

/// What a plain scalar resolves to. `Int(None)` is an integer outside i64.
#[derive(Debug, PartialEq)]
enum Plain {
    Null,
    Bool(bool),
    Int(Option<i64>),
    Float(f64),
    Str,
}

fn classify(text: &str) -> Plain {
    match text {
        "" | "~" | "null" | "Null" | "NULL" => return Plain::Null,
        "true" | "True" | "TRUE" => return Plain::Bool(true),
        "false" | "False" | "FALSE" => return Plain::Bool(false),
        ".nan" | ".NaN" | ".NAN" => return Plain::Float(f64::NAN),
        _ => {}
    }
    let (negative, unsigned) = match text.as_bytes()[0] {
        b'-' => (true, &text[1..]),
        b'+' => (false, &text[1..]),
        _ => (false, text),
    };
    if matches!(unsigned, ".inf" | ".Inf" | ".INF") {
        return Plain::Float(if negative {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    let all_digits = |s: &str, radix: u32| !s.is_empty() && s.chars().all(|c| c.is_digit(radix));
    if all_digits(unsigned, 10) {
        return Plain::Int(text.parse::<i64>().ok());
    }
    if unsigned.len() == text.len() {
        if let Some(octal) = text.strip_prefix("0o").filter(|s| all_digits(s, 8)) {
            return Plain::Int(i64::from_str_radix(octal, 8).ok());
        }
        if let Some(hex) = text.strip_prefix("0x").filter(|s| all_digits(s, 16)) {
            return Plain::Int(i64::from_str_radix(hex, 16).ok());
        }
    }
    if is_float_text(unsigned) {
        // The pattern is a subset of what Rust's float parser accepts.
        return Plain::Float(text.parse::<f64>().unwrap_or(f64::NAN));
    }
    Plain::Str
}

/// `(\.[0-9]+|[0-9]+(\.[0-9]*)?)([eE][-+]?[0-9]+)?` without the sign.
fn is_float_text(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let start = *i;
        while *i < bytes.len() && bytes[*i].is_ascii_digit() {
            *i += 1;
        }
        *i - start
    };
    let whole = digits(&mut i);
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let fraction = digits(&mut i);
        if whole == 0 && fraction == 0 {
            return false;
        }
    } else if whole == 0 {
        return false;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        i += 1;
        if i < bytes.len() && (bytes[i] == b'-' || bytes[i] == b'+') {
            i += 1;
        }
        if digits(&mut i) == 0 {
            return false;
        }
    }
    i == bytes.len()
}

/// An anchored value: the value, its node count and its collection depth.
/// `None` while the anchored collection is still open.
type Anchored = Option<(Value, usize, usize)>;

enum Frame {
    Seq {
        items: Vec<Value>,
        anchor: usize,
        nodes: usize,
        depth: usize,
    },
    Map {
        map: Map,
        seen: HashSet<String>,
        key: Option<String>,
        anchor: usize,
        nodes: usize,
        depth: usize,
    },
}

struct Loader<'l> {
    origin: &'l str,
    stage: Stage,
    limits: &'l Limits,
    stack: Vec<Frame>,
    anchors: HashMap<usize, Anchored>,
    nodes: usize,
    aliases: usize,
    root: Option<Value>,
}

impl Loader<'_> {
    fn error(&self, span: &Span, message: impl Into<String>) -> ProfilerError {
        let location = format!(
            "{}:{}:{}",
            self.origin,
            span.start.line(),
            span.start.col() + 1
        );
        ProfilerError::at(self.stage, location, message)
    }

    fn run(mut self, text: &str) -> Result<Value> {
        let mut parser = Parser::new_from_str(text);
        let mut documents = 0usize;
        loop {
            let (event, span) = match parser.next_event() {
                None => break,
                Some(Ok(pair)) => pair,
                Some(Err(e)) => {
                    let location = format!(
                        "{}:{}:{}",
                        self.origin,
                        e.marker().line(),
                        e.marker().col() + 1
                    );
                    return Err(ProfilerError::at(
                        self.stage,
                        location,
                        format!("is not valid YAML: {}", e.info()),
                    ));
                }
            };
            match event {
                Event::Nothing | Event::StreamStart | Event::DocumentEnd => {}
                Event::StreamEnd => break,
                Event::DocumentStart(_) => {
                    documents += 1;
                    if documents > 1 {
                        return Err(self.error(&span, "must contain exactly one YAML document"));
                    }
                }
                Event::Alias(id) => self.alias(id, &span)?,
                Event::Scalar(text, style, anchor, tag) => {
                    self.count_node(&span)?;
                    let key_position = self.expects_key();
                    let value = self.scalar(&text, style, tag.as_deref(), &span)?;
                    if key_position && style == ScalarStyle::Plain && tag.is_none() && text == "<<"
                    {
                        return Err(self.error(&span, "merge keys are not supported"));
                    }
                    self.anchor_start(anchor, &span)?;
                    if anchor != 0 {
                        self.anchors.insert(anchor, Some((value.clone(), 1, 0)));
                    }
                    self.add(value, 1, 0, &span)?;
                }
                Event::SequenceStart(anchor, tag) => {
                    self.open(&span, tag.as_deref(), "seq")?;
                    self.anchor_start(anchor, &span)?;
                    self.stack.push(Frame::Seq {
                        items: Vec::new(),
                        anchor,
                        nodes: 1,
                        depth: 0,
                    });
                }
                Event::MappingStart(anchor, tag) => {
                    self.open(&span, tag.as_deref(), "map")?;
                    self.anchor_start(anchor, &span)?;
                    self.stack.push(Frame::Map {
                        map: Map::new(),
                        seen: HashSet::new(),
                        key: None,
                        anchor,
                        nodes: 1,
                        depth: 0,
                    });
                }
                Event::SequenceEnd | Event::MappingEnd => {
                    let (value, anchor, nodes, depth) = match self.stack.pop() {
                        Some(Frame::Seq {
                            items,
                            anchor,
                            nodes,
                            depth,
                        }) => (Value::Seq(items), anchor, nodes, depth + 1),
                        Some(Frame::Map {
                            map,
                            anchor,
                            nodes,
                            depth,
                            ..
                        }) => (Value::Map(map), anchor, nodes, depth + 1),
                        None => return Err(self.error(&span, "is not valid YAML")),
                    };
                    if anchor != 0 {
                        self.anchors
                            .insert(anchor, Some((value.clone(), nodes, depth)));
                    }
                    self.add(value, nodes, depth, &span)?;
                }
            }
        }
        match self.root {
            Some(value) if documents == 1 => Ok(value),
            _ => Err(ProfilerError::at(self.stage, self.origin, "is empty")),
        }
    }

    /// True when the next node is a mapping key.
    fn expects_key(&self) -> bool {
        matches!(self.stack.last(), Some(Frame::Map { key: None, .. }))
    }

    fn count_node(&mut self, span: &Span) -> Result<()> {
        self.nodes += 1;
        if self.nodes > self.limits.max_nodes {
            return Err(self.error(
                span,
                format!("has more than {} YAML nodes", self.limits.max_nodes),
            ));
        }
        Ok(())
    }

    fn anchor_start(&mut self, anchor: usize, span: &Span) -> Result<()> {
        if anchor == 0 {
            return Ok(());
        }
        if self.limits.max_aliases == 0 {
            return Err(self.error(span, "anchors and aliases are not allowed"));
        }
        self.anchors.insert(anchor, None);
        Ok(())
    }

    fn open(&mut self, span: &Span, tag: Option<&Tag>, expected: &str) -> Result<()> {
        if self.expects_key() {
            return Err(self.error(span, "keys must be strings"));
        }
        if let Some(tag) = tag
            && !(tag.is_yaml_core_schema() && tag.suffix == expected)
        {
            return Err(self.error(span, format!("unsupported tag \"{tag}\"")));
        }
        self.count_node(span)?;
        if self.stack.len() + 1 > self.limits.max_depth {
            return Err(self.error(
                span,
                format!("is nested more than {} levels deep", self.limits.max_depth),
            ));
        }
        Ok(())
    }

    fn alias(&mut self, id: usize, span: &Span) -> Result<()> {
        if self.limits.max_aliases == 0 {
            return Err(self.error(span, "anchors and aliases are not allowed"));
        }
        self.aliases += 1;
        if self.aliases > self.limits.max_aliases {
            return Err(self.error(
                span,
                format!("has more than {} aliases", self.limits.max_aliases),
            ));
        }
        if self.expects_key() {
            return Err(self.error(span, "keys must be strings"));
        }
        let Some(Some((value, nodes, depth))) = self.anchors.get(&id).cloned() else {
            return Err(self.error(span, "an alias refers to a node that contains it"));
        };
        self.nodes += nodes;
        if self.nodes > self.limits.max_nodes {
            return Err(self.error(
                span,
                format!("has more than {} YAML nodes", self.limits.max_nodes),
            ));
        }
        if self.stack.len() + depth > self.limits.max_depth {
            return Err(self.error(
                span,
                format!("is nested more than {} levels deep", self.limits.max_depth),
            ));
        }
        self.add(value, nodes, depth, span)
    }

    fn scalar(
        &self,
        text: &str,
        style: ScalarStyle,
        tag: Option<&Tag>,
        span: &Span,
    ) -> Result<Value> {
        let resolved = match tag {
            None if style == ScalarStyle::Plain => classify(text),
            None => Plain::Str,
            Some(tag) if !tag.is_yaml_core_schema() => {
                return Err(self.error(span, format!("unsupported tag \"{tag}\"")));
            }
            Some(tag) => {
                let plain = classify(text);
                let ok = match tag.suffix.as_str() {
                    "str" => Some(Plain::Str),
                    "null" => matches!(plain, Plain::Null).then_some(plain),
                    "bool" => matches!(plain, Plain::Bool(_)).then_some(plain),
                    "int" => matches!(plain, Plain::Int(_)).then_some(plain),
                    "float" => match plain {
                        Plain::Float(_) => Some(plain),
                        Plain::Int(_) => {
                            Some(Plain::Float(text.parse::<f64>().unwrap_or(f64::NAN)))
                        }
                        _ => None,
                    },
                    _ => return Err(self.error(span, format!("unsupported tag \"{tag}\""))),
                };
                match ok {
                    Some(plain) => plain,
                    None => {
                        return Err(
                            self.error(span, format!("\"{text}\" is not a valid !!{}", tag.suffix))
                        );
                    }
                }
            }
        };
        Ok(match resolved {
            Plain::Null => Value::Null,
            Plain::Bool(b) => Value::Bool(b),
            Plain::Int(Some(i)) => Value::Int(i),
            Plain::Int(None) => {
                return Err(self.error(span, format!("the integer {text} does not fit in 64 bits")));
            }
            Plain::Float(f) if !f.is_finite() => {
                return Err(self.error(span, "non-finite numbers are not allowed"));
            }
            Plain::Float(f) => Value::Float(f),
            Plain::Str => Value::String(text.to_owned()),
        })
    }

    /// Places a finished node into its parent (or makes it the root).
    fn add(
        &mut self,
        value: Value,
        child_nodes: usize,
        child_depth: usize,
        span: &Span,
    ) -> Result<()> {
        let outcome = match self.stack.last_mut() {
            None => {
                self.root = Some(value);
                Ok(())
            }
            Some(Frame::Seq {
                items,
                nodes,
                depth,
                ..
            }) => {
                items.push(value);
                *nodes += child_nodes;
                *depth = (*depth).max(child_depth);
                Ok(())
            }
            Some(Frame::Map {
                map,
                seen,
                key,
                nodes,
                depth,
                ..
            }) => {
                *nodes += child_nodes;
                *depth = (*depth).max(child_depth);
                match (key.take(), value) {
                    (Some(k), value) => {
                        map.push_new(k, value);
                        Ok(())
                    }
                    (None, Value::String(k)) => {
                        if seen.insert(k.clone()) {
                            *key = Some(k);
                            Ok(())
                        } else {
                            Err(format!("duplicate key \"{k}\""))
                        }
                    }
                    (None, _) => Err("keys must be strings".to_owned()),
                }
            }
        };
        outcome.map_err(|message| self.error(span, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Value {
        parse(text, "t.yaml", Stage::Bindings, &Limits::DEFAULT).expect("valid YAML")
    }

    fn err(text: &str, limits: &Limits) -> String {
        let e = parse(text, "t.yaml", Stage::Bindings, limits).expect_err("invalid YAML");
        assert_eq!(e.stage, Stage::Bindings);
        format!("{}: {}", e.location.unwrap_or_default(), e.message)
    }

    #[test]
    fn plain_scalars_follow_the_core_schema() {
        for text in ["", "~", "null", "Null", "NULL"] {
            assert_eq!(resolve_plain(text), Value::Null, "{text:?}");
        }
        assert_eq!(resolve_plain("True"), Value::Bool(true));
        assert_eq!(resolve_plain("FALSE"), Value::Bool(false));
        assert_eq!(resolve_plain("yes"), Value::String("yes".into()));
        assert_eq!(resolve_plain("-12"), Value::Int(-12));
        assert_eq!(resolve_plain("+7"), Value::Int(7));
        assert_eq!(resolve_plain("0o17"), Value::Int(15));
        assert_eq!(resolve_plain("0x1F"), Value::Int(31));
        assert_eq!(resolve_plain("0b101"), Value::String("0b101".into()));
        assert_eq!(resolve_plain("1_000"), Value::String("1_000".into()));
        assert_eq!(resolve_plain("1.5"), Value::Float(1.5));
        assert_eq!(resolve_plain(".5"), Value::Float(0.5));
        assert_eq!(resolve_plain("-2."), Value::Float(-2.0));
        assert_eq!(resolve_plain("1e3"), Value::Float(1000.0));
        assert_eq!(resolve_plain("1.048576e+06"), Value::Float(1048576.0));
        assert_eq!(resolve_plain("."), Value::String(".".into()));
        assert_eq!(resolve_plain("1e"), Value::String("1e".into()));
        assert_eq!(resolve_plain("0.4.0"), Value::String("0.4.0".into()));
        assert_eq!(resolve_plain("1.85"), Value::Float(1.85));
        assert!(matches!(resolve_plain("-.inf"), Value::Float(f) if f == f64::NEG_INFINITY));
        assert!(matches!(resolve_plain(".NaN"), Value::Float(f) if f.is_nan()));
        assert_eq!(
            resolve_plain("8894ee14a"),
            Value::String("8894ee14a".into())
        );
        assert!(matches!(
            resolve_plain("99999999999999999999"),
            Value::Float(_)
        ));
    }

    #[test]
    fn parses_nested_documents_in_order() {
        let value = ok("b: 1\na:\n  - x\n  - 'y'\n  - \"2\"\n  - 2\nc: |\n  text\n");
        let keys: Vec<_> = value.as_map().unwrap().keys().cloned().collect();
        assert_eq!(keys, ["b", "a", "c"]);
        assert_eq!(value.get("b"), Some(&Value::Int(1)));
        assert_eq!(
            value.get_seq("a"),
            &[
                Value::String("x".into()),
                Value::String("y".into()),
                Value::String("2".into()),
                Value::Int(2)
            ]
        );
        assert_eq!(value.get_str("c"), Some("text\n"));
        assert_eq!(ok("[1, {a: ~}]").as_seq().unwrap().len(), 2);
        assert_eq!(ok("--- 3\n"), Value::Int(3));
        assert_eq!(ok("k:\n").get("k"), Some(&Value::Null));
    }

    #[test]
    fn rejects_duplicate_and_non_string_keys() {
        assert_eq!(
            err("a: 1\nb: 2\na: 3\n", &Limits::DEFAULT),
            "t.yaml:3:1: duplicate key \"a\""
        );
        assert_eq!(
            err("x:\n  a: 1\n  'a': 2\n", &Limits::DEFAULT),
            "t.yaml:3:3: duplicate key \"a\""
        );
        assert!(err("1: a\n", &Limits::DEFAULT).ends_with("keys must be strings"));
        assert!(err("null: a\n", &Limits::DEFAULT).ends_with("keys must be strings"));
        assert!(err("? [a]\n: b\n", &Limits::DEFAULT).ends_with("keys must be strings"));
        assert!(err("a: &k b\n*k : c\n", &Limits::DEFAULT).ends_with("keys must be strings"));
        assert!(
            err("a: &m {x: 1}\nb:\n  <<: *m\n", &Limits::DEFAULT)
                .ends_with("merge keys are not supported")
        );
        // A quoted "1" is a string key.
        assert_eq!(ok("'1': a").get_str("1"), Some("a"));
    }

    #[test]
    fn aliases_follow_the_limits() {
        let text = "base: &b {x: 1, y: [1, 2]}\ncopy: *b\n";
        let value = ok(text);
        assert_eq!(value.get("copy"), value.get("base"));
        assert_eq!(
            err(text, &Limits::NO_ALIASES),
            "t.yaml:1:7: anchors and aliases are not allowed"
        );
        let few = Limits {
            max_aliases: 1,
            ..Limits::DEFAULT
        };
        assert!(err("a: &a 1\nb: *a\nc: *a\n", &few).ends_with("has more than 1 aliases"));
        assert!(
            err("a: &a [1, *a]\n", &Limits::DEFAULT)
                .ends_with("an alias refers to a node that contains it")
        );
        assert!(err("a: *nope\n", &Limits::DEFAULT).contains("is not valid YAML"));
    }

    #[test]
    fn enforces_depth_and_node_limits() {
        let shallow = Limits {
            max_depth: 2,
            ..Limits::DEFAULT
        };
        assert!(
            parse("a: {b: 1}", "t", Stage::Bindings, &shallow).is_ok(),
            "two levels are allowed"
        );
        assert!(err("a: {b: [1]}", &shallow).ends_with("is nested more than 2 levels deep"));
        assert!(
            err("a: &x {b: 1}\nc: [*x]\n", &shallow).ends_with("is nested more than 2 levels deep")
        );
        let small = Limits {
            max_nodes: 4,
            ..Limits::DEFAULT
        };
        assert!(parse("a: b", "t", Stage::Bindings, &small).is_ok());
        assert!(err("a: [1, 2, 3]", &small).ends_with("has more than 4 YAML nodes"));
        assert!(err("a: &x [1]\nb: *x\n", &small).ends_with("has more than 4 YAML nodes"));
    }

    #[test]
    fn tags_are_limited_to_the_core_schema() {
        assert_eq!(ok("a: !!str 12").get_str("a"), Some("12"));
        assert_eq!(ok("a: !!int '12'").get("a"), Some(&Value::Int(12)));
        assert_eq!(ok("a: !!float 2").get("a"), Some(&Value::Float(2.0)));
        assert_eq!(ok("a: !!null ''").get("a"), Some(&Value::Null));
        assert_eq!(ok("a: !!bool true").get("a"), Some(&Value::Bool(true)));
        assert!(ok("a: !!map {}").get("a").unwrap().as_map().is_some());
        assert!(ok("a: !!seq []").get("a").unwrap().as_seq().is_some());
        assert!(err("a: !!int x", &Limits::DEFAULT).ends_with("\"x\" is not a valid !!int"));
        assert!(err("a: !custom x", &Limits::DEFAULT).contains("unsupported tag"));
        assert!(err("a: !!binary eA==", &Limits::DEFAULT).contains("unsupported tag"));
        assert!(err("a: !!seq {}", &Limits::DEFAULT).contains("unsupported tag"));
        assert!(err("a: !!map x", &Limits::DEFAULT).contains("unsupported tag"));
    }

    #[test]
    fn rejects_bad_numbers_documents_and_syntax() {
        assert_eq!(
            err("a: .inf", &Limits::DEFAULT),
            "t.yaml:1:4: non-finite numbers are not allowed"
        );
        assert!(err("a: .nan", &Limits::DEFAULT).ends_with("non-finite numbers are not allowed"));
        assert!(err("a: 1e999", &Limits::DEFAULT).ends_with("non-finite numbers are not allowed"));
        assert!(
            err("a: 9223372036854775808", &Limits::DEFAULT)
                .ends_with("the integer 9223372036854775808 does not fit in 64 bits")
        );
        assert_eq!(
            ok("a: -9223372036854775808").get("a"),
            Some(&Value::Int(i64::MIN))
        );
        assert_eq!(
            err("a: 1\n---\nb: 2\n", &Limits::DEFAULT),
            "t.yaml:2:1: must contain exactly one YAML document"
        );
        assert_eq!(err("", &Limits::DEFAULT), "t.yaml: is empty");
        assert_eq!(
            err("# only a comment\n", &Limits::DEFAULT),
            "t.yaml: is empty"
        );
        let syntax = err("a: [1, 2\nb: c\n", &Limits::DEFAULT);
        assert!(syntax.starts_with("t.yaml:"), "{syntax}");
        assert!(syntax.contains(": is not valid YAML: "), "{syntax}");
    }

    #[test]
    fn load_requires_a_mapping() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.yaml");
        std::fs::write(&path, "- a\n").unwrap();
        let e = load(&path, "x.yaml", Stage::Bindings, &Limits::NO_ALIASES).unwrap_err();
        assert_eq!(e.location.as_deref(), Some("x.yaml"));
        assert_eq!(e.message, "must be a YAML mapping");
        std::fs::write(&path, "\u{feff}a: 1\n").unwrap();
        let e = load(&path, "x.yaml", Stage::Bindings, &Limits::NO_ALIASES).unwrap_err();
        assert_eq!(e.message, "starts with a byte order mark");
        std::fs::write(&path, "a: 1\n").unwrap();
        let value = load(&path, "x.yaml", Stage::Bindings, &Limits::NO_ALIASES).unwrap();
        assert_eq!(value.get("a"), Some(&Value::Int(1)));
    }
}
