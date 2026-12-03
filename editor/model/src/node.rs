//! The document tree: JSON values whose objects keep their field order.
//!
//! Intermediate assets are canonical JSON with fields in schema order (D-008), and edits must
//! not reorder them, so documents are held as [`Node`]s rather than `serde_json::Value`
//! (whose maps sort their keys unless a workspace-wide feature is turned on).

use std::fmt;

use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, SerializeSeq};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::path::Path;

/// A JSON value with ordered objects.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Node {
    #[default]
    Null,
    Bool(bool),
    Number(serde_json::Number),
    String(String),
    Array(Vec<Node>),
    Object(Object),
}

/// Any JSON value.
impl fe_reflect::Reflect for Node {
    fn reflect() -> fe_reflect::Type {
        fe_reflect::Type::Json
    }
}

/// An object's fields, in order. Keys are unique.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Object {
    entries: Vec<(String, Node)>,
}

impl Object {
    pub fn new() -> Object {
        Object::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The position of `key`, if present.
    pub fn position(&self, key: &str) -> Option<usize> {
        self.entries.iter().position(|(k, _)| k == key)
    }

    pub fn get(&self, key: &str) -> Option<&Node> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Node> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// Adds `key` at `index` (at most the length). Returns false, changing nothing, if the
    /// key is present or the index is past the end.
    pub fn insert_at(&mut self, index: usize, key: impl Into<String>, value: Node) -> bool {
        let key = key.into();
        if index > self.entries.len() || self.position(&key).is_some() {
            return false;
        }
        self.entries.insert(index, (key, value));
        true
    }

    /// Adds `key` at the end, or replaces its value in place. Returns the old value.
    pub fn set(&mut self, key: impl Into<String>, value: Node) -> Option<Node> {
        let key = key.into();
        match self.get_mut(&key) {
            Some(slot) => Some(std::mem::replace(slot, value)),
            None => {
                self.entries.push((key, value));
                None
            }
        }
    }

    /// Removes `key`, returning its position and value.
    pub fn remove(&mut self, key: &str) -> Option<(usize, Node)> {
        let index = self.position(key)?;
        Some((index, self.entries.remove(index).1))
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Node)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }
}

impl<K: Into<String>> FromIterator<(K, Node)> for Object {
    fn from_iter<I: IntoIterator<Item = (K, Node)>>(iter: I) -> Object {
        let mut object = Object::new();
        for (k, v) in iter {
            object.set(k, v);
        }
        object
    }
}

/// A value could not be converted to or from a node.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeError(pub String);

impl fmt::Display for NodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NodeError {}

impl Node {
    /// An empty object.
    pub fn object() -> Node {
        Node::Object(Object::new())
    }

    /// Parses JSON text (object fields keep their order; duplicate keys are an error).
    pub fn parse(text: &str) -> Result<Node, NodeError> {
        serde_json::from_str(text).map_err(|e| NodeError(e.to_string()))
    }

    /// Any serializable value as a node (through JSON text, so field order is the value's
    /// serialization order).
    pub fn from_serialize<T: Serialize + ?Sized>(value: &T) -> Result<Node, NodeError> {
        let text = serde_json::to_string(value).map_err(|e| NodeError(e.to_string()))?;
        Node::parse(&text)
    }

    /// The node as a typed value.
    pub fn to_typed<T: DeserializeOwned>(&self) -> Result<T, NodeError> {
        let text = serde_json::to_string(self).map_err(|e| NodeError(e.to_string()))?;
        serde_json::from_str(&text).map_err(|e| NodeError(e.to_string()))
    }

    /// The canonical text form (D-008): 2-space indent, one field per line, the fields in
    /// their order, a trailing newline (the same writer as the cooker's).
    pub fn to_canonical_text(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("nodes always serialize");
        text.push('\n');
        text
    }

    /// Compact JSON text.
    pub fn to_compact_text(&self) -> String {
        serde_json::to_string(self).expect("nodes always serialize")
    }

    pub fn as_object(&self) -> Option<&Object> {
        match self {
            Node::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Object> {
        match self {
            Node::Object(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Node>> {
        match self {
            Node::Array(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Node::String(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Node::Number(n) => n.as_f64(),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Node::Number(n) => n.as_u64(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Node::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// A short name of the node's type, for messages.
    pub fn type_name(&self) -> &'static str {
        match self {
            Node::Null => "null",
            Node::Bool(_) => "a boolean",
            Node::Number(_) => "a number",
            Node::String(_) => "a string",
            Node::Array(_) => "an array",
            Node::Object(_) => "an object",
        }
    }

    /// A field of an object or an element of an array (`token` its index).
    pub fn child(&self, token: &str) -> Option<&Node> {
        match self {
            Node::Object(o) => o.get(token),
            Node::Array(a) => index_token(token).and_then(|i| a.get(i)),
            _ => None,
        }
    }

    pub fn child_mut(&mut self, token: &str) -> Option<&mut Node> {
        match self {
            Node::Object(o) => o.get_mut(token),
            Node::Array(a) => index_token(token).and_then(|i| a.get_mut(i)),
            _ => None,
        }
    }

    /// The node at `path`, if it exists.
    pub fn get(&self, path: &Path) -> Option<&Node> {
        path.tokens().iter().try_fold(self, |node, t| node.child(t))
    }

    pub fn get_mut(&mut self, path: &Path) -> Option<&mut Node> {
        path.tokens()
            .iter()
            .try_fold(self, |node, t| node.child_mut(t))
    }
}

/// An array index token: decimal digits without a leading zero (RFC 6901).
pub(crate) fn index_token(token: &str) -> Option<usize> {
    let digits = !token.is_empty() && token.bytes().all(|b| b.is_ascii_digit());
    if !digits || (token.len() > 1 && token.starts_with('0')) {
        return None;
    }
    token.parse().ok()
}

impl From<bool> for Node {
    fn from(v: bool) -> Node {
        Node::Bool(v)
    }
}

impl From<&str> for Node {
    fn from(v: &str) -> Node {
        Node::String(v.to_owned())
    }
}

impl From<String> for Node {
    fn from(v: String) -> Node {
        Node::String(v)
    }
}

impl From<u64> for Node {
    fn from(v: u64) -> Node {
        Node::Number(v.into())
    }
}

impl From<u32> for Node {
    fn from(v: u32) -> Node {
        Node::Number(v.into())
    }
}

impl From<i64> for Node {
    fn from(v: i64) -> Node {
        Node::Number(v.into())
    }
}

impl From<i32> for Node {
    fn from(v: i32) -> Node {
        Node::Number(v.into())
    }
}

/// Non-finite numbers have no JSON form: they become null.
impl From<f64> for Node {
    fn from(v: f64) -> Node {
        serde_json::Number::from_f64(v).map_or(Node::Null, Node::Number)
    }
}

/// The shortest decimal that reads back as the same `f32` (0.05, not 0.0500000007), as the
/// cooker writes `f32` fields.
impl From<f32> for Node {
    fn from(v: f32) -> Node {
        if !v.is_finite() {
            return Node::Null;
        }
        Node::from(v.to_string().parse::<f64>().expect("f32 display parses"))
    }
}

impl<T: Into<Node>> From<Vec<T>> for Node {
    fn from(v: Vec<T>) -> Node {
        Node::Array(v.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Node>, const N: usize> From<[T; N]> for Node {
    fn from(v: [T; N]) -> Node {
        Node::Array(v.into_iter().map(Into::into).collect())
    }
}

impl From<Object> for Node {
    fn from(v: Object) -> Node {
        Node::Object(v)
    }
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Node::Null => serializer.serialize_unit(),
            Node::Bool(b) => serializer.serialize_bool(*b),
            Node::Number(n) => n.serialize(serializer),
            Node::String(s) => serializer.serialize_str(s),
            Node::Array(a) => {
                let mut seq = serializer.serialize_seq(Some(a.len()))?;
                for v in a {
                    seq.serialize_element(v)?;
                }
                seq.end()
            }
            Node::Object(o) => {
                let mut map = serializer.serialize_map(Some(o.len()))?;
                for (k, v) in o.iter() {
                    map.serialize_entry(k, v)?;
                }
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Node, D::Error> {
        deserializer.deserialize_any(NodeVisitor)
    }
}

struct NodeVisitor;

impl<'de> Visitor<'de> for NodeVisitor {
    type Value = Node;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Node, E> {
        Ok(Node::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Node, E> {
        Ok(Node::Number(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Node, E> {
        Ok(Node::Number(v.into()))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Node, E> {
        serde_json::Number::from_f64(v)
            .map(Node::Number)
            .ok_or_else(|| E::custom("non-finite number"))
    }

    fn visit_str<E>(self, v: &str) -> Result<Node, E> {
        Ok(Node::String(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<Node, E> {
        Ok(Node::String(v))
    }

    fn visit_unit<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_none<E>(self) -> Result<Node, E> {
        Ok(Node::Null)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Node, D::Error> {
        Node::deserialize(deserializer)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Node, A::Error> {
        let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(v) = seq.next_element()? {
            out.push(v);
        }
        Ok(Node::Array(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Node, A::Error> {
        let mut object = Object::new();
        while let Some((k, v)) = map.next_entry::<String, Node>()? {
            if object.position(&k).is_some() {
                return Err(de::Error::custom(format!("duplicate field '{k}'")));
            }
            object.entries.push((k, v));
        }
        Ok(Node::Object(object))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_order_survives_a_round_trip() {
        let text =
            "{\n  \"zeta\": 1,\n  \"alpha\": [\n    0.05,\n    true\n  ],\n  \"mid\": {}\n}\n";
        let node = Node::parse(text).expect("parse");
        let keys: Vec<_> = node.as_object().expect("object").keys().collect();
        assert_eq!(keys, ["zeta", "alpha", "mid"]);
        assert_eq!(node.to_canonical_text(), text);
    }

    #[test]
    fn duplicate_keys_are_rejected() {
        assert!(Node::parse(r#"{"a": 1, "a": 2}"#).is_err());
    }

    #[test]
    fn f32_values_keep_their_short_form() {
        assert_eq!(Node::from(0.05f32).to_compact_text(), "0.05");
        assert_eq!(Node::from(f32::NAN), Node::Null);
        assert_eq!(Node::from(3u32).to_compact_text(), "3");
    }

    #[test]
    fn typed_values_convert_both_ways() {
        #[derive(Serialize, Deserialize, Debug, PartialEq)]
        struct T {
            b: u32,
            a: Vec<f32>,
        }
        let t = T {
            b: 7,
            a: vec![0.1, 2.5],
        };
        let node = Node::from_serialize(&t).expect("node");
        assert_eq!(node.to_compact_text(), r#"{"b":7,"a":[0.1,2.5]}"#);
        assert_eq!(node.to_typed::<T>().expect("typed"), t);
    }

    #[test]
    fn index_tokens_follow_rfc_6901() {
        assert_eq!(index_token("0"), Some(0));
        assert_eq!(index_token("12"), Some(12));
        assert_eq!(index_token("01"), None);
        assert_eq!(index_token("-"), None);
        assert_eq!(index_token(""), None);
        assert_eq!(index_token("1a"), None);
    }

    #[test]
    fn paths_reach_into_objects_and_arrays() {
        let node = Node::parse(r#"{"a": {"b": [10, {"c": "x"}]}}"#).expect("parse");
        let at = |p: &str| node.get(&Path::parse(p).expect("path"));
        assert_eq!(at("/a/b/1/c").and_then(Node::as_str), Some("x"));
        assert_eq!(at("/a/b/0").and_then(Node::as_u64), Some(10));
        assert_eq!(at(""), Some(&node));
        assert_eq!(at("/a/b/2"), None);
        assert_eq!(at("/a/x"), None);
    }
}
