//! Compiler diagnostics (`path:line:col: error: message`) mapped back to logical paths.

use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

/// One compiler message, with the logical path of the file it refers to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub line: u32,
    pub column: u32,
    pub severity: Severity,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        };
        write!(
            f,
            "{}:{}:{}: {severity}: {}",
            self.file, self.line, self.column, self.message
        )
    }
}

/// Parses DXC output. `sandbox` is the directory the compile ran in; paths inside it are made
/// logical again (`/` separators, no leading `./`).
pub fn parse_diagnostics(output: &str, sandbox: &str) -> Vec<Diagnostic> {
    let sandbox = sandbox.replace('\\', "/");
    let mut found = Vec::new();
    for line in output.lines() {
        let Some((location, severity, message)) = [
            (": fatal error: ", Severity::Error),
            (": error: ", Severity::Error),
            (": warning: ", Severity::Warning),
            (": note: ", Severity::Note),
        ]
        .iter()
        .find_map(|(marker, severity)| {
            line.find(marker)
                .map(|at| (&line[..at], *severity, &line[at + marker.len()..]))
        }) else {
            continue;
        };
        // location = path:line:col (the path itself may contain ':' as in "C:/...").
        let mut parts = location.rsplitn(3, ':');
        let (Some(col), Some(row), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let (Ok(column), Ok(line_no)) = (col.trim().parse(), row.trim().parse()) else {
            continue;
        };
        let mut path = path.replace('\\', "/");
        if let Some(rest) = path.strip_prefix(&sandbox) {
            path = rest.trim_start_matches('/').to_owned();
        }
        let path = path.trim_start_matches("./").to_owned();
        found.push(Diagnostic {
            file: path,
            line: line_no,
            column,
            severity,
            message: message.trim().to_owned(),
        });
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_errors_warnings_and_maps_sandbox_paths() {
        let out = "\
In file included from C:\\Temp\\sbx\\Engine/Shaders/Fill.hlsl:1:
C:\\Temp\\sbx\\Engine/Shaders/Common.hlsl:2:3: error: unknown type name 'flaot'
./Engine/Shaders/Fill.hlsl:10:5: warning: implicit truncation [-Wconversion]
note line without location
Engine/Shaders/Fill.hlsl:4:1: fatal error: 'x.hlsl' file not found";
        let d = parse_diagnostics(out, "C:\\Temp\\sbx");
        assert_eq!(d.len(), 3, "{d:#?}");
        assert_eq!(d[0].file, "Engine/Shaders/Common.hlsl");
        assert_eq!((d[0].line, d[0].column), (2, 3));
        assert_eq!(d[0].severity, Severity::Error);
        assert_eq!(d[0].message, "unknown type name 'flaot'");
        assert_eq!(d[1].file, "Engine/Shaders/Fill.hlsl");
        assert_eq!(d[1].severity, Severity::Warning);
        assert_eq!(d[2].severity, Severity::Error);
        assert_eq!(
            d[0].to_string(),
            "Engine/Shaders/Common.hlsl:2:3: error: unknown type name 'flaot'"
        );
    }
}
