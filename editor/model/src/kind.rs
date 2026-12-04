//! Document kinds: what an intermediate asset format must be to be edited and saved. Every
//! transaction is checked against the kinds of the documents it touched, and a document that
//! fails is rolled back, so the editor never holds (or saves) an asset the cooker would reject.
//!
//! [`JsonKind`] checks only the D-008 header; [`TypedKind`] parses the document into its Rust
//! source type (unknown fields and wrong types are errors), runs the type's own validation, and
//! saves through the type, so saved text is exactly what the cooker's `format` writes.

use std::marker::PhantomData;
use std::path::Path as FilePath;
use std::str::FromStr;

use serde::Serialize;
use serde::de::DeserializeOwned;

use fe_asset::Guid;

use crate::node::Node;

/// An intermediate asset format.
pub trait DocumentKind: Send + Sync {
    /// The file extension, without the dot (`fmap`).
    fn extension(&self) -> &str;
    /// The `format` header value (`fe.map`).
    fn format(&self) -> &str;
    /// Checks a document; `file` is its path (some formats tie fields to the file name).
    fn check(&self, doc: &Node, file: &FilePath) -> Result<(), String>;
    /// The document's text as saved: canonical (D-008).
    fn to_text(&self, doc: &Node) -> Result<String, String>;
    /// The document brought up from an older schema version (`None`: it is current). Runs on
    /// what is read from disk, before [`DocumentKind::check`]; an upgraded document is dirty
    /// until saved.
    fn upgrade(&self, _doc: &Node) -> Result<Option<Node>, String> {
        Ok(None)
    }
}

/// Checks the D-008 header of every intermediate asset: an object whose `format` is
/// `format`, with a `schema_version` and a valid, non-nil `guid`.
pub fn check_header(doc: &Node, format: &str) -> Result<(), String> {
    let object = doc
        .as_object()
        .ok_or_else(|| format!("the document is {}, not an object", doc.type_name()))?;
    match object.get("format").and_then(Node::as_str) {
        Some(f) if f == format => {}
        Some(f) => return Err(format!("format is '{f}', expected '{format}'")),
        None => return Err("no 'format' field".to_owned()),
    }
    if object
        .get("schema_version")
        .and_then(Node::as_u64)
        .is_none()
    {
        return Err("no 'schema_version' (a whole number)".to_owned());
    }
    let guid = object
        .get("guid")
        .and_then(Node::as_str)
        .ok_or("no 'guid' field")?;
    let guid = Guid::from_str(guid).map_err(|_| format!("guid '{guid}' is not a GUID"))?;
    if guid.is_nil() {
        return Err("guid must not be nil".to_owned());
    }
    Ok(())
}

/// A format known only by its header: any content, saved as is (canonical layout, the fields
/// in their order).
#[derive(Debug, Clone)]
pub struct JsonKind {
    extension: String,
    format: String,
}

impl JsonKind {
    pub fn new(extension: impl Into<String>, format: impl Into<String>) -> JsonKind {
        JsonKind {
            extension: extension.into(),
            format: format.into(),
        }
    }
}

impl DocumentKind for JsonKind {
    fn extension(&self) -> &str {
        &self.extension
    }

    fn format(&self) -> &str {
        &self.format
    }

    fn check(&self, doc: &Node, _file: &FilePath) -> Result<(), String> {
        check_header(doc, &self.format)
    }

    fn to_text(&self, doc: &Node) -> Result<String, String> {
        Ok(doc.to_canonical_text())
    }
}

/// The validation of a typed kind: the parsed source and the document's path.
pub type Validate<T> = fn(&T, &FilePath) -> Result<(), String>;

/// The cooker's upgrade of a typed kind's older schema versions (such as
/// `fe_cook::map_source::upgrade`): changes the JSON in place, returns whether it did.
pub type Upgrade = fn(&mut serde_json::Value) -> Result<bool, String>;

/// A format with a Rust source type `T` (such as `fe_cook::MapSource`).
pub struct TypedKind<T> {
    extension: String,
    format: String,
    validate: Validate<T>,
    upgrade: Option<Upgrade>,
    _type: PhantomData<fn() -> T>,
}

impl<T> std::fmt::Debug for TypedKind<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TypedKind")
            .field("extension", &self.extension)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

impl<T> TypedKind<T> {
    pub fn new(
        extension: impl Into<String>,
        format: impl Into<String>,
        validate: Validate<T>,
    ) -> TypedKind<T> {
        TypedKind {
            extension: extension.into(),
            format: format.into(),
            validate,
            upgrade: None,
            _type: PhantomData,
        }
    }

    /// Upgrades older schema versions on open with the cooker's own function, so the editor
    /// reads every file the cooker reads, the same way.
    pub fn with_upgrade(mut self, upgrade: Upgrade) -> TypedKind<T> {
        self.upgrade = Some(upgrade);
        self
    }
}

impl<T: Serialize + DeserializeOwned> DocumentKind for TypedKind<T> {
    fn extension(&self) -> &str {
        &self.extension
    }

    fn format(&self) -> &str {
        &self.format
    }

    fn check(&self, doc: &Node, file: &FilePath) -> Result<(), String> {
        check_header(doc, &self.format)?;
        let source: T = doc.to_typed().map_err(|e| e.0)?;
        (self.validate)(&source, file)
    }

    fn upgrade(&self, doc: &Node) -> Result<Option<Node>, String> {
        let Some(upgrade) = self.upgrade else {
            return Ok(None);
        };
        let mut value: serde_json::Value = doc.to_typed().map_err(|e| e.0)?;
        if !upgrade(&mut value)? {
            return Ok(None);
        }
        Node::from_serialize(&value).map(Some).map_err(|e| e.0)
    }

    /// Through the type: fields in schema order whatever order edits left them in, `f32`
    /// fields in their short form.
    fn to_text(&self, doc: &Node) -> Result<String, String> {
        let source: T = doc.to_typed().map_err(|e| e.0)?;
        Ok(Node::from_serialize(&source)
            .map_err(|e| e.0)?
            .to_canonical_text())
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    const GUID: &str = "d6eaf7e1-21bb-4cc1-b6b4-7c95d4fb8be5";

    fn header(format: &str, guid: &str) -> Node {
        Node::parse(&format!(
            r#"{{"format": "{format}", "schema_version": 1, "guid": "{guid}"}}"#
        ))
        .expect("parse")
    }

    #[test]
    fn headers_are_checked() {
        assert_eq!(check_header(&header("fe.map", GUID), "fe.map"), Ok(()));
        let wrong = [
            (header("fe.mesh", GUID), "format is 'fe.mesh'"),
            (header("fe.map", "nope"), "is not a GUID"),
            (
                header("fe.map", "00000000-0000-0000-0000-000000000000"),
                "nil",
            ),
            (Node::from(1u32), "not an object"),
            (
                Node::parse(r#"{"format": "fe.map"}"#).unwrap(),
                "schema_version",
            ),
        ];
        for (doc, message) in wrong {
            let e = check_header(&doc, "fe.map").expect_err(message);
            assert!(e.contains(message), "{e}");
        }
    }

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Thing {
        format: String,
        schema_version: u32,
        guid: String,
        size: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        notes: Option<String>,
    }

    fn thing_kind() -> TypedKind<Thing> {
        TypedKind::new("fthing", "fe.thing", |t: &Thing, _| {
            if t.size > 0.0 {
                Ok(())
            } else {
                Err("size must be positive".to_owned())
            }
        })
    }

    #[test]
    fn typed_kinds_check_types_and_rules() {
        let kind = thing_kind();
        let file = FilePath::new("A.fthing");
        let doc = |extra: &str| {
            Node::parse(&format!(
                r#"{{"format": "fe.thing", "schema_version": 1, "guid": "{GUID}"{extra}}}"#
            ))
            .expect("parse")
        };
        assert_eq!(kind.check(&doc(r#", "size": 2"#), file), Ok(()));
        assert!(
            kind.check(&doc(r#", "size": -1"#), file)
                .unwrap_err()
                .contains("positive")
        );
        assert!(kind.check(&doc(r#", "size": "big""#), file).is_err());
        assert!(
            kind.check(&doc(r#", "size": 1, "extra": 0"#), file)
                .unwrap_err()
                .contains("extra")
        );
        assert!(kind.check(&doc(""), file).unwrap_err().contains("size"));
    }

    #[test]
    fn typed_kinds_save_in_schema_order() {
        // `notes` added before `size` in the tree; saved after it, as the type declares.
        let doc = Node::parse(&format!(
            r#"{{"notes": "n", "format": "fe.thing", "schema_version": 1, "guid": "{GUID}", "size": 0.25}}"#
        ))
        .expect("parse");
        let text = thing_kind().to_text(&doc).expect("text");
        let keys: Vec<_> = Node::parse(&text)
            .expect("parse")
            .as_object()
            .unwrap()
            .keys()
            .map(str::to_owned)
            .collect();
        assert_eq!(keys, ["format", "schema_version", "guid", "size", "notes"]);
        assert!(text.ends_with("}\n"));
    }
}
