//! FatEngine shader compiler wrapper (D-005, [shader-pipeline.md](../../../docs/features/shader-pipeline.md)).
//!
//! - **Language:** HLSL 2021, Shader Model 6.6, compiled to signed DXIL by DXC. Sources avoid
//!   Slang-incompatible constructs so the D-005 Slang decision stays open.
//! - **Tracked inputs (D-022):** [`resolve`] follows `#include`s through a caller-supplied
//!   reader (the cooker's `CookContext`), so every file a shader uses is recorded.
//! - **Sandboxed compiles (D-023):** [`Dxc::compile`] writes exactly the resolved files into a
//!   temporary directory and runs DXC there. A shader that needs a file the resolver did not
//!   see fails instead of silently reading it, and the sandbox is what a remote cook worker
//!   would receive.
//! - **Diagnostics** are mapped back to logical paths ([`Diagnostic`]); warnings are errors.
//! - [`cache_key`]: everything that determines the output (compiler identity, every source
//!   file, entry, stage, defines), for the DDC.

mod compiler;
mod diagnostics;
mod resolve;

pub use compiler::{Compiled, Dxc, EntryRequest, SHADER_MODEL, Stage, cache_key};
pub use diagnostics::{Diagnostic, Severity, parse_diagnostics};
pub use resolve::{SourceSet, resolve};

use std::fmt;

/// Shader compilation errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShaderError {
    /// DXC could not be found or started.
    CompilerNotFound(String),
    /// An `#include` could not be resolved or read.
    Include {
        file: String,
        line: u32,
        message: String,
    },
    /// The compiler rejected the shader.
    Compile {
        entry: String,
        diagnostics: Vec<Diagnostic>,
        output: String,
    },
    /// The compiler produced no or invalid bytecode.
    Output(String),
    Io(String),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ShaderError::CompilerNotFound(e) => write!(f, "shader compiler not found: {e}"),
            ShaderError::Include {
                file,
                line,
                message,
            } => write!(f, "{file}:{line}: include error: {message}"),
            ShaderError::Compile {
                entry,
                diagnostics,
                output,
            } => {
                write!(f, "shader entry '{entry}' failed to compile")?;
                if diagnostics.is_empty() {
                    write!(f, ":\n{output}")
                } else {
                    for d in diagnostics {
                        write!(f, "\n  {d}")?;
                    }
                    Ok(())
                }
            }
            ShaderError::Output(e) => write!(f, "shader compiler output invalid: {e}"),
            ShaderError::Io(e) => write!(f, "shader compiler I/O: {e}"),
        }
    }
}

impl std::error::Error for ShaderError {}
