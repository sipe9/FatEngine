//! DXC driver: location, identity, sandboxed compiles, cache keys.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use crate::{ShaderError, SourceSet, parse_diagnostics};

/// Shader model every engine shader targets (D-003: SM 6.6 bindless, 64-bit atomics).
pub const SHADER_MODEL: (u8, u8) = (6, 6);

/// Pipeline stage of an entry point.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    fe_reflect::Reflect,
)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    Compute,
    Amplification,
    Mesh,
    Vertex,
    Pixel,
}

impl Stage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Stage::Compute => "compute",
            Stage::Amplification => "amplification",
            Stage::Mesh => "mesh",
            Stage::Vertex => "vertex",
            Stage::Pixel => "pixel",
        }
    }

    const fn profile_prefix(self) -> &'static str {
        match self {
            Stage::Compute => "cs",
            Stage::Amplification => "as",
            Stage::Mesh => "ms",
            Stage::Vertex => "vs",
            Stage::Pixel => "ps",
        }
    }

    /// DXC target profile, e.g. `cs_6_6`.
    pub fn profile(self) -> String {
        format!(
            "{}_{}_{}",
            self.profile_prefix(),
            SHADER_MODEL.0,
            SHADER_MODEL.1
        )
    }
}

/// One entry point to compile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntryRequest {
    pub entry: String,
    pub stage: Stage,
    /// Preprocessor defines (permutation features), sorted.
    pub defines: BTreeMap<String, String>,
}

/// Compiler output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compiled {
    /// Signed DXIL container.
    pub bytecode: Vec<u8>,
}

/// The DXC compiler executable.
#[derive(Debug, Clone)]
pub struct Dxc {
    exe: PathBuf,
    identity: String,
}

/// Newest Windows SDK `bin/<version>/x64/dxc.exe`.
fn sdk_dxc() -> Option<PathBuf> {
    let base = std::env::var_os("ProgramFiles(x86)")
        .map_or_else(|| PathBuf::from(r"C:\Program Files (x86)"), PathBuf::from)
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut versions: Vec<PathBuf> = std::fs::read_dir(&base)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.join("x64").join("dxc.exe").is_file())
        .collect();
    versions.sort();
    versions.pop().map(|v| v.join("x64").join("dxc.exe"))
}

impl Dxc {
    /// `FE_DXC` if set, otherwise the newest Windows SDK's DXC.
    pub fn locate() -> Result<Dxc, ShaderError> {
        let exe = match std::env::var_os("FE_DXC") {
            Some(path) => PathBuf::from(path),
            None => sdk_dxc().ok_or_else(|| {
                ShaderError::CompilerNotFound(
                    "no dxc.exe in any Windows SDK (install the Windows 10/11 SDK or set FE_DXC)"
                        .to_owned(),
                )
            })?,
        };
        Dxc::at(&exe)
    }

    /// The process-wide compiler, located once.
    pub fn shared() -> Result<&'static Dxc, ShaderError> {
        static SHARED: OnceLock<Result<Dxc, ShaderError>> = OnceLock::new();
        SHARED
            .get_or_init(Dxc::locate)
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Uses the DXC at `exe`.
    pub fn at(exe: &Path) -> Result<Dxc, ShaderError> {
        let output = Command::new(exe)
            .arg("--version")
            .output()
            .map_err(|e| ShaderError::CompilerNotFound(format!("{}: {e}", exe.display())))?;
        let text = String::from_utf8_lossy(&output.stdout);
        let identity = text.lines().next().unwrap_or_default().trim().to_owned();
        if !output.status.success() || identity.is_empty() {
            return Err(ShaderError::CompilerNotFound(format!(
                "{} --version failed",
                exe.display()
            )));
        }
        Ok(Dxc {
            exe: exe.to_path_buf(),
            identity,
        })
    }

    pub fn exe(&self) -> &Path {
        &self.exe
    }

    /// Compiler and validator versions (e.g. `dxcompiler.dll: 1.8 - …; dxil.dll: 1.8(…)`);
    /// part of every cache and cook key.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Compiles one entry point. Only the files in `sources` exist for the compiler.
    pub fn compile(
        &self,
        sources: &SourceSet,
        request: &EntryRequest,
    ) -> Result<Compiled, ShaderError> {
        let sandbox = tempfile::Builder::new()
            .prefix("fe-shader-")
            .tempdir()
            .map_err(|e| ShaderError::Io(format!("sandbox: {e}")))?;
        for (path, bytes) in &sources.files {
            let target = sandbox.path().join(path);
            if let Some(dir) = target.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| ShaderError::Io(format!("{}: {e}", dir.display())))?;
            }
            std::fs::write(&target, bytes)
                .map_err(|e| ShaderError::Io(format!("{}: {e}", target.display())))?;
        }
        let out = sandbox.path().join("out.dxil");
        let mut cmd = Command::new(&self.exe);
        cmd.current_dir(sandbox.path())
            .args(["-T", &request.stage.profile()])
            .args(["-E", &request.entry])
            .args(["-HV", "2021"])
            .arg("-WX") // warnings are errors
            .arg("-Zpr") // row-major matrices, like Rust arrays
            .arg("-Qstrip_debug")
            .arg("-Qstrip_reflect")
            .args(["-I", "."]);
        for (name, value) in &request.defines {
            cmd.args(["-D", &format!("{name}={value}")]);
        }
        cmd.arg("-Fo").arg(&out).arg(&sources.main);
        let output = cmd
            .output()
            .map_err(|e| ShaderError::CompilerNotFound(format!("{}: {e}", self.exe.display())))?;
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() {
            let sandbox_str = sandbox.path().to_string_lossy().into_owned();
            return Err(ShaderError::Compile {
                entry: request.entry.clone(),
                diagnostics: parse_diagnostics(&text, &sandbox_str),
                output: text.trim().to_owned(),
            });
        }
        let bytecode =
            std::fs::read(&out).map_err(|e| ShaderError::Output(format!("no output file: {e}")))?;
        validate_container(&bytecode)?;
        Ok(Compiled { bytecode })
    }
}

/// Checks for a DXBC container signed by the DXIL validator (non-zero digest). Unsigned DXIL
/// is rejected by the D3D12 runtime at pipeline creation.
pub(crate) fn validate_container(bytes: &[u8]) -> Result<(), ShaderError> {
    if bytes.len() < 32 || &bytes[..4] != b"DXBC" {
        return Err(ShaderError::Output("not a DXBC container".to_owned()));
    }
    if bytes[4..20].iter().all(|&b| b == 0) {
        return Err(ShaderError::Output(
            "DXIL is not signed (dxil.dll must be next to dxc.exe)".to_owned(),
        ));
    }
    Ok(())
}

/// Everything that determines a compile's output. Equal keys mean byte-identical bytecode.
pub fn cache_key(identity: &str, sources: &SourceSet, request: &EntryRequest) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    let mut field = |name: &str, value: &[u8]| {
        h.update(name.as_bytes());
        h.update(&(value.len() as u64).to_le_bytes());
        h.update(value);
    };
    field("fe.shader.compile", b"1");
    field("compiler", identity.as_bytes());
    field("profile", request.stage.profile().as_bytes());
    field("main", sources.main.as_bytes());
    for (path, bytes) in &sources.files {
        field("file", path.as_bytes());
        field("hash", blake3::hash(bytes).as_bytes());
    }
    field("entry", request.entry.as_bytes());
    for (name, value) in &request.defines {
        field("define", name.as_bytes());
        field("value", value.as_bytes());
    }
    *h.finalize().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles() {
        assert_eq!(Stage::Compute.profile(), "cs_6_6");
        assert_eq!(Stage::Mesh.profile(), "ms_6_6");
        assert_eq!(Stage::Pixel.profile(), "ps_6_6");
    }

    #[test]
    fn container_validation() {
        assert!(validate_container(b"nope").is_err());
        let mut unsigned = vec![0u8; 64];
        unsigned[..4].copy_from_slice(b"DXBC");
        assert!(
            matches!(validate_container(&unsigned), Err(ShaderError::Output(m)) if m.contains("not signed"))
        );
        unsigned[7] = 1;
        assert!(validate_container(&unsigned).is_ok());
    }

    #[test]
    fn cache_key_covers_every_input() {
        let sources = SourceSet {
            main: "S/a.hlsl".to_owned(),
            files: [
                ("S/a.hlsl".to_owned(), b"A".to_vec()),
                ("S/b.hlsl".to_owned(), b"B".to_vec()),
            ]
            .into_iter()
            .collect(),
        };
        let request = EntryRequest {
            entry: "main".to_owned(),
            stage: Stage::Compute,
            defines: BTreeMap::new(),
        };
        let base = cache_key("dxc 1", &sources, &request);
        assert_eq!(base, cache_key("dxc 1", &sources, &request), "stable");
        let mut include_changed = sources.clone();
        include_changed
            .files
            .insert("S/b.hlsl".to_owned(), b"B2".to_vec());
        let mut defined = request.clone();
        defined.defines.insert("X".to_owned(), "1".to_owned());
        let other_entry = EntryRequest {
            entry: "other".to_owned(),
            ..request.clone()
        };
        let other_stage = EntryRequest {
            stage: Stage::Mesh,
            ..request.clone()
        };
        for (what, key) in [
            ("compiler", cache_key("dxc 2", &sources, &request)),
            ("include", cache_key("dxc 1", &include_changed, &request)),
            ("define", cache_key("dxc 1", &sources, &defined)),
            ("entry", cache_key("dxc 1", &sources, &other_entry)),
            ("stage", cache_key("dxc 1", &sources, &other_stage)),
        ] {
            assert_ne!(key, base, "{what} must change the key");
        }
    }
}
