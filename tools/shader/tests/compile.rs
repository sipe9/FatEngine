//! Compiler wrapper tests against the real DXC (TESTING.md → Shader pipeline).

use std::collections::BTreeMap;

use fe_shader::{Dxc, EntryRequest, Severity, ShaderError, SourceSet, Stage, cache_key, resolve};

fn sources(files: &[(&str, &str)]) -> SourceSet {
    let map: BTreeMap<String, Vec<u8>> = files
        .iter()
        .map(|(p, t)| ((*p).to_owned(), t.as_bytes().to_vec()))
        .collect();
    resolve(files[0].0, |p| {
        map.get(p).cloned().ok_or_else(|| "not found".to_owned())
    })
    .expect("resolves")
}

fn compute(entry: &str) -> EntryRequest {
    EntryRequest {
        entry: entry.to_owned(),
        stage: Stage::Compute,
        defines: BTreeMap::new(),
    }
}

const KERNEL: &str = "\
#include \"Common.hlsl\"
RWByteAddressBuffer output : register(u0);
[numthreads(64, 1, 1)]
void main(uint3 id : SV_DispatchThreadID) { output.Store(id.x * 4, VALUE + id.x); }
[numthreads(1, 1, 1)]
void other(uint3 id : SV_DispatchThreadID) { output.Store(0, 1); }
";

fn dxc() -> &'static Dxc {
    Dxc::shared().expect("DXC (Windows SDK) is required to build shaders")
}

#[test]
fn compiles_signed_deterministic_dxil_with_includes_and_defines() {
    let set = sources(&[("S/k.hlsl", KERNEL), ("S/Common.hlsl", "#define VALUE 5\n")]);
    let a = dxc().compile(&set, &compute("main")).expect("compiles");
    assert_eq!(&a.bytecode[..4], b"DXBC");
    let again = dxc().compile(&set, &compute("main")).expect("compiles");
    assert_eq!(a.bytecode, again.bytecode, "compiles must be deterministic");
    let other = dxc().compile(&set, &compute("other")).expect("compiles");
    assert_ne!(a.bytecode, other.bytecode);

    let changed = sources(&[("S/k.hlsl", KERNEL), ("S/Common.hlsl", "#define VALUE 6\n")]);
    let b = dxc().compile(&changed, &compute("main")).expect("compiles");
    assert_ne!(a.bytecode, b.bytecode, "include content must matter");
    assert_ne!(
        cache_key(dxc().identity(), &set, &compute("main")),
        cache_key(dxc().identity(), &changed, &compute("main"))
    );
}

#[test]
fn errors_are_mapped_to_logical_files_and_lines() {
    let set = sources(&[
        (
            "S/k.hlsl",
            "#include \"Inc/Bad.hlsl\"\n[numthreads(1,1,1)] void main() {}\n",
        ),
        ("S/Inc/Bad.hlsl", "// line 1\nflaot x;\n"),
    ]);
    let err = dxc().compile(&set, &compute("main")).unwrap_err();
    let ShaderError::Compile {
        entry, diagnostics, ..
    } = &err
    else {
        panic!("expected a compile error, got {err:?}");
    };
    assert_eq!(entry, "main");
    let first = diagnostics
        .iter()
        .find(|d| d.severity == Severity::Error)
        .expect("an error diagnostic");
    assert_eq!(first.file, "S/Inc/Bad.hlsl", "{diagnostics:#?}");
    assert_eq!(first.line, 2);
    assert!(err.to_string().contains("S/Inc/Bad.hlsl:2:"), "{err}");
}

#[test]
fn warnings_are_errors() {
    let set = sources(&[(
        "S/w.hlsl",
        "RWByteAddressBuffer o : register(u0);
[numthreads(1,1,1)] void main() { uint a = 1; a == 2; o.Store(0, a); }
",
    )]);
    let err = dxc().compile(&set, &compute("main")).unwrap_err();
    let ShaderError::Compile { diagnostics, .. } = &err else {
        panic!("expected a compile error, got {err:?}");
    };
    assert!(
        diagnostics
            .iter()
            .any(|d| d.message.contains("comparison result unused")),
        "{diagnostics:#?}"
    );
}

#[test]
fn includes_the_resolver_cannot_follow_are_rejected() {
    // A macro-built include path could name a file the resolver never read (an untracked
    // input). Such includes are rejected, so the sandbox always holds every file DXC needs.
    let files: BTreeMap<String, Vec<u8>> = [(
        "S/m.hlsl".to_owned(),
        b"#define INC(x) #x
#include INC(Secret.hlsl)
"
        .to_vec(),
    )]
    .into_iter()
    .collect();
    let err = resolve("S/m.hlsl", |p| {
        files.get(p).cloned().ok_or_else(|| "not found".to_owned())
    })
    .unwrap_err();
    assert!(
        matches!(err, ShaderError::Include { line: 2, .. }),
        "{err:?}"
    );
}

#[test]
fn every_d003_feature_compiles() {
    let cases = [
        (
            Stage::Compute,
            "[numthreads(64,1,1)] void main(uint3 id : SV_DispatchThreadID) {\n\
             RWByteAddressBuffer b = ResourceDescriptorHeap[0];\n\
             uint64_t old; b.InterlockedMax64(0, (uint64_t(id.x) << 32) | 7u, old); }\n",
        ),
        (
            Stage::Mesh,
            "struct V { float4 p : SV_Position; };\n\
             [outputtopology(\"triangle\")] [numthreads(1,1,1)]\n\
             void main(out vertices V v[3], out indices uint3 t[1]) {\n\
             SetMeshOutputCounts(3, 1); v[0].p = 0; v[1].p = 0; v[2].p = 0; t[0] = uint3(0,1,2); }\n",
        ),
        (
            Stage::Compute,
            "[numthreads(8,8,1)] void main(uint3 id : SV_DispatchThreadID) {\n\
             RaytracingAccelerationStructure s = ResourceDescriptorHeap[1];\n\
             RWByteAddressBuffer o = ResourceDescriptorHeap[0];\n\
             RayDesc r; r.Origin = float3(id.xy, -1); r.Direction = float3(0,0,1); r.TMin = 0; r.TMax = 100;\n\
             RayQuery<RAY_FLAG_NONE> q; q.TraceRayInline(s, 0, 0xFF, r); q.Proceed();\n\
             o.Store(0, q.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? 1u : 0u); }\n",
        ),
    ];
    for (stage, text) in cases {
        let set = sources(&[("S/f.hlsl", text)]);
        let request = EntryRequest {
            entry: "main".to_owned(),
            stage,
            defines: BTreeMap::new(),
        };
        dxc()
            .compile(&set, &request)
            .unwrap_or_else(|e| panic!("{} shader failed: {e}", stage.as_str()));
    }
}
