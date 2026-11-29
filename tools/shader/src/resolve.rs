//! `#include` resolution through a tracked reader.
//!
//! Logical paths use `/` and are rooted at the cook input root (e.g.
//! `Engine/Shaders/Common/Bindless.hlsl`, `Content/Shaders/Water.hlsl`).
//! - `#include "x.hlsl"` is relative to the including file's directory.
//! - `#include <Engine/Shaders/x.hlsl>` is rooted.
//!
//! Every `#include` line is followed, also inside inactive `#if` blocks: over-approximating the
//! inputs keeps tracking complete (an extra dependency only causes an extra recook).

use std::collections::BTreeMap;

use crate::ShaderError;

/// A shader's main file plus every file it includes, by logical path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSet {
    pub main: String,
    pub files: BTreeMap<String, Vec<u8>>,
}

/// Normalizes `dir/relative` lexically; `None` if it escapes the root or is absolute.
fn join(dir: &str, relative: &str) -> Option<String> {
    if relative.starts_with('/') || relative.contains('\\') || relative.contains(':') {
        return None;
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
    for part in relative.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            p => parts.push(p),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn parent(path: &str) -> &str {
    path.rfind('/').map_or("", |i| &path[..i])
}

/// The include target of one line: `(rooted, path)`.
fn include_target(line: &str) -> Option<Result<(bool, &str), &'static str>> {
    let rest = line.trim_start().strip_prefix('#')?.trim_start();
    let rest = rest.strip_prefix("include")?.trim_start();
    let (close, rooted) = match rest.chars().next() {
        Some('"') => ('"', false),
        Some('<') => ('>', true),
        _ => return Some(Err("expected \"path\" or <path> after #include")),
    };
    let body = &rest[1..];
    Some(match body.find(close) {
        Some(end) => Ok((rooted, &body[..end])),
        None => Err("unterminated include path"),
    })
}

/// Reads `main` and, transitively, everything it includes through `read` (logical path →
/// bytes). Errors name the including file and line.
pub fn resolve(
    main: &str,
    mut read: impl FnMut(&str) -> Result<Vec<u8>, String>,
) -> Result<SourceSet, ShaderError> {
    let mut files = BTreeMap::new();
    let first = read(main).map_err(|message| ShaderError::Include {
        file: main.to_owned(),
        line: 0,
        message,
    })?;
    let mut pending = vec![(main.to_owned(), first)];
    while let Some((path, bytes)) = pending.pop() {
        let text = String::from_utf8(bytes.clone()).map_err(|_| ShaderError::Include {
            file: path.clone(),
            line: 0,
            message: "not UTF-8".to_owned(),
        })?;
        files.insert(path.clone(), bytes);
        for (index, line) in text.lines().enumerate() {
            let line_no = index as u32 + 1;
            let error = |message: String| ShaderError::Include {
                file: path.clone(),
                line: line_no,
                message,
            };
            let Some(target) = include_target(line) else {
                continue;
            };
            let (rooted, target) = target.map_err(|m| error(m.to_owned()))?;
            let base = if rooted { "" } else { parent(&path) };
            let resolved = join(base, target).ok_or_else(|| {
                error(format!(
                    "'{target}' escapes the content root or is absolute"
                ))
            })?;
            if files.contains_key(&resolved) || pending.iter().any(|(p, _)| *p == resolved) {
                continue;
            }
            let bytes = read(&resolved).map_err(|e| error(format!("'{resolved}': {e}")))?;
            pending.push((resolved, bytes));
        }
    }
    Ok(SourceSet {
        main: main.to_owned(),
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reader(
        files: &'static [(&'static str, &'static str)],
    ) -> impl FnMut(&str) -> Result<Vec<u8>, String> {
        move |path| {
            files
                .iter()
                .find(|(p, _)| *p == path)
                .map(|(_, text)| text.as_bytes().to_vec())
                .ok_or_else(|| "not found".to_owned())
        }
    }

    #[test]
    fn follows_relative_rooted_and_nested_includes_once() {
        let set = resolve(
            "Engine/Shaders/Fill.hlsl",
            reader(&[
                (
                    "Engine/Shaders/Fill.hlsl",
                    "#include \"Common/A.hlsl\"\n  #  include <Engine/Shaders/Common/B.hlsl>\nvoid f() {}",
                ),
                ("Engine/Shaders/Common/A.hlsl", "#include \"B.hlsl\"\n"),
                ("Engine/Shaders/Common/B.hlsl", "#include \"../Fill.hlsl\" // cycle\n"),
            ]),
        )
        .expect("resolves");
        let names: Vec<&str> = set.files.keys().map(String::as_str).collect();
        assert_eq!(
            names,
            [
                "Engine/Shaders/Common/A.hlsl",
                "Engine/Shaders/Common/B.hlsl",
                "Engine/Shaders/Fill.hlsl"
            ]
        );
    }

    #[test]
    fn includes_inside_inactive_blocks_are_still_tracked() {
        let set = resolve(
            "S/a.hlsl",
            reader(&[
                ("S/a.hlsl", "#if 0\n#include \"b.hlsl\"\n#endif\n"),
                ("S/b.hlsl", ""),
            ]),
        )
        .expect("resolves");
        assert!(set.files.contains_key("S/b.hlsl"));
    }

    #[test]
    fn errors_name_the_including_file_and_line() {
        let err = resolve(
            "S/a.hlsl",
            reader(&[("S/a.hlsl", "// x\n#include \"missing.hlsl\"\n")]),
        )
        .unwrap_err();
        assert_eq!(
            err,
            ShaderError::Include {
                file: "S/a.hlsl".to_owned(),
                line: 2,
                message: "'S/missing.hlsl': not found".to_owned()
            }
        );
        for bad in [
            "#include \"../../x.hlsl\"",
            "#include \"C:/x.hlsl\"",
            "#include x",
        ] {
            let files: &'static [(&str, &str)] =
                Box::leak(vec![("S/a.hlsl", bad)].into_boxed_slice());
            assert!(
                matches!(
                    resolve("S/a.hlsl", reader(files)),
                    Err(ShaderError::Include { line: 1, .. })
                ),
                "{bad}"
            );
        }
    }
}
