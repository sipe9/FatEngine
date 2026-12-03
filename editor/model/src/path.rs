//! Locations in a document: JSON Pointers (RFC 6901), such as `/settings/lighting/sun_lux` or
//! `/settings/scenes/0/transform`. A token is a field name in an object and an index in an
//! array (`-` past the end, for inserts); which one is decided by the node it meets. Paths are
//! text in IPC, Python and commands, so they read the same everywhere.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A JSON Pointer, as its unescaped tokens.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct Path {
    tokens: Vec<String>,
}

/// Text that is not a JSON Pointer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathError(pub String);

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "'{}' is not a JSON Pointer (/field/0/...)", self.0)
    }
}

impl std::error::Error for PathError {}

impl Path {
    /// The whole document.
    pub fn root() -> Path {
        Path::default()
    }

    /// Parses `""` (the root) or `/token/token...`, with `~1` for `/` and `~0` for `~`.
    pub fn parse(text: &str) -> Result<Path, PathError> {
        if text.is_empty() {
            return Ok(Path::root());
        }
        let Some(rest) = text.strip_prefix('/') else {
            return Err(PathError(text.to_owned()));
        };
        let mut tokens = Vec::new();
        for raw in rest.split('/') {
            let mut token = String::with_capacity(raw.len());
            let mut chars = raw.chars();
            while let Some(c) = chars.next() {
                if c == '~' {
                    match chars.next() {
                        Some('0') => token.push('~'),
                        Some('1') => token.push('/'),
                        _ => return Err(PathError(text.to_owned())),
                    }
                } else {
                    token.push(c);
                }
            }
            tokens.push(token);
        }
        Ok(Path { tokens })
    }

    pub fn from_tokens<I: IntoIterator<Item = T>, T: Into<String>>(tokens: I) -> Path {
        Path {
            tokens: tokens.into_iter().map(Into::into).collect(),
        }
    }

    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    pub fn is_root(&self) -> bool {
        self.tokens.is_empty()
    }

    /// This path with `token` appended.
    pub fn child(&self, token: impl Into<String>) -> Path {
        let mut tokens = self.tokens.clone();
        tokens.push(token.into());
        Path { tokens }
    }

    /// The path of the container and the last token (`None` for the root).
    pub fn split_last(&self) -> Option<(Path, &str)> {
        let (last, parent) = self.tokens.split_last()?;
        Some((
            Path {
                tokens: parent.to_vec(),
            },
            last,
        ))
    }

    /// Whether `self` is `other` or inside it.
    pub fn starts_with(&self, other: &Path) -> bool {
        self.tokens.starts_with(&other.tokens)
    }
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for token in &self.tokens {
            f.write_str("/")?;
            f.write_str(&token.replace('~', "~0").replace('/', "~1"))?;
        }
        Ok(())
    }
}

impl std::str::FromStr for Path {
    type Err = PathError;

    fn from_str(s: &str) -> Result<Path, PathError> {
        Path::parse(s)
    }
}

impl Serialize for Path {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// A JSON Pointer string.
impl fe_reflect::Reflect for Path {
    fn reflect() -> fe_reflect::Type {
        fe_reflect::Type::String {
            format: Some("json-pointer"),
        }
    }
}

impl<'de> Deserialize<'de> for Path {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Path, D::Error> {
        let text = String::deserialize(deserializer)?;
        Path::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointers_parse_and_print_with_escapes() {
        for text in ["", "/a", "/a/0/b", "/a~1b/c~0d", "/", "/a//b"] {
            let path = Path::parse(text).expect(text);
            assert_eq!(path.to_string(), text);
        }
        assert_eq!(
            Path::parse("/a~1b/c~0d").expect("path").tokens(),
            ["a/b", "c~d"]
        );
        assert_eq!(Path::parse("/").expect("path").tokens(), [""]);
    }

    #[test]
    fn malformed_pointers_are_rejected() {
        for text in ["a", "a/b", "/a~2", "/a~"] {
            assert!(Path::parse(text).is_err(), "{text}");
        }
    }

    #[test]
    fn paths_split_and_nest() {
        let path = Path::parse("/settings/scenes/0").expect("path");
        let (parent, last) = path.split_last().expect("not root");
        assert_eq!(parent.to_string(), "/settings/scenes");
        assert_eq!(last, "0");
        assert!(path.starts_with(&parent));
        assert!(!parent.starts_with(&path));
        assert_eq!(parent.child("1").to_string(), "/settings/scenes/1");
        assert!(Path::root().split_last().is_none());
    }

    #[test]
    fn paths_serialize_as_text() {
        let path = Path::parse("/a/0").expect("path");
        assert_eq!(serde_json::to_string(&path).expect("json"), "\"/a/0\"");
        let back: Path = serde_json::from_str("\"/a/0\"").expect("json");
        assert_eq!(back, path);
        assert!(serde_json::from_str::<Path>("\"a\"").is_err());
    }
}
