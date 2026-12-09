//! Cooker tests: incremental correctness, dependency tracking, parallel determinism (D-022/23).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_asset::manifest::AssetKind;

use super::*;
use crate::processors::MapProcessor;

const PROJECT: &str = r#"
[project]
name = "Game"
guid = "00000000-0000-0000-0000-000000000001"
engine_version = "0.1.0"
startup_map = "Maps/Boot"
"#;

fn map_json(guid: u128, name: &str, red: f32) -> String {
    MapSource {
        format: map_source::FORMAT.to_owned(),
        schema_version: map_source::SCHEMA_VERSION,
        guid: Guid::from_u128(guid),
        name: name.to_owned(),
        notes: None,
        editor: None,
        settings: map_source::MapSettingsSource {
            clear_color: [red, 0.5, 1.0],
            instance_field: None,
            scenes: Vec::new(),
            lighting: None,
        },
    }
    .to_canonical_json()
}

/// Test asset type with explicit dependencies, to exercise transitive invalidation.
/// File format (`.ftest`): first line `deps: A,B` (logical names), second line a value, an
/// optional third line `derived: a,b` (suffixes of derived assets to generate).
struct TestProcessor;

impl Processor for TestProcessor {
    fn id(&self) -> &'static str {
        "test.node"
    }
    fn version(&self) -> u32 {
        1
    }
    fn format_version(&self) -> u32 {
        1
    }
    fn source_extension(&self) -> &'static str {
        "ftest"
    }
    fn cooked_extension(&self) -> &'static str {
        "ctest"
    }
    fn kind(&self) -> AssetKind {
        AssetKind::Map
    }
    fn asset_dependencies(
        &self,
        ctx: &mut CookContext<'_>,
        name: &str,
    ) -> Result<Vec<String>, CookError> {
        let text = String::from_utf8(ctx.read_source(self, name)?).expect("utf8");
        let deps = text
            .lines()
            .next()
            .unwrap_or("")
            .trim_start_matches("deps:");
        Ok(deps
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect())
    }
    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let deps = self.asset_dependencies(ctx, name)?;
        let text = String::from_utf8(ctx.read_source(self, name)?).expect("utf8");
        let mut out = text.lines().nth(1).unwrap_or("").to_owned();
        for dep in deps {
            out.push(':');
            out.push_str(&ctx.depend_on_asset(&dep)?.to_hex()[..8]);
        }
        let guid = 1000 + name.bytes().map(u128::from).sum::<u128>();
        let derived = text
            .lines()
            .nth(2)
            .and_then(|line| line.strip_prefix("derived:"))
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|suffix| DerivedAsset {
                suffix: suffix.to_owned(),
                kind: AssetKind::Texture,
                extension: "ctestd".to_owned(),
                bytes: format!("{out}/{suffix}").into_bytes(),
            })
            .collect();
        Ok(CookedAsset {
            guid: Guid::from_u128(guid),
            bytes: out.into_bytes(),
            derived,
        })
    }
}

/// Uses an asset without declaring it.
struct SneakyProcessor;

impl Processor for SneakyProcessor {
    fn id(&self) -> &'static str {
        "test.sneaky"
    }
    fn version(&self) -> u32 {
        1
    }
    fn format_version(&self) -> u32 {
        1
    }
    fn source_extension(&self) -> &'static str {
        "fsneaky"
    }
    fn cooked_extension(&self) -> &'static str {
        "csneaky"
    }
    fn kind(&self) -> AssetKind {
        AssetKind::Map
    }
    fn cook(&self, ctx: &mut CookContext<'_>, _name: &str) -> Result<CookedAsset, CookError> {
        ctx.depend_on_asset("Maps/Boot")?;
        Ok(CookedAsset {
            guid: Guid::from_u128(77),
            bytes: Vec::new(),
            derived: Vec::new(),
        })
    }
}

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = tempfile::tempdir().expect("tempdir");
        let fixture = Fixture { dir };
        fs::create_dir_all(fixture.project().join("Content/Maps")).expect("dirs");
        fs::write(fixture.project().join("Game.fproject"), PROJECT).expect("project");
        fixture.write("Content/Maps/Boot.fmap", &map_json(2, "Boot", 0.25));
        fixture
    }

    fn project(&self) -> PathBuf {
        self.dir.path().join("Game")
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.project().join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, text).expect("write");
    }

    fn request(&self, out: &str) -> CookRequest {
        let mut req =
            CookRequest::new(&self.project(), &self.dir.path().join(out), "Win64", "test");
        req.jobs = 4;
        req
    }

    fn cook(&self, out: &str) -> CookReport {
        cook_project_with(&self.request(out), &[&MapProcessor, &TestProcessor]).expect("cook")
    }

    /// A tiny graph: Top -> Mid -> Leaf, plus Other (independent).
    fn with_graph(self) -> Fixture {
        self.write("Content/Nodes/Leaf.ftest", "deps:\nleaf\n");
        self.write("Content/Nodes/Mid.ftest", "deps: Nodes/Leaf\nmid\n");
        self.write("Content/Nodes/Top.ftest", "deps: Nodes/Mid\ntop\n");
        self.write("Content/Nodes/Other.ftest", "deps:\nother\n");
        self
    }
}

fn tree(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                files.insert(
                    relative_path(dir, &path).expect("rel"),
                    fs::read(&path).expect("read"),
                );
            }
        }
    }
    files
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn first_cook_is_full_and_writes_manifest() {
    let fx = Fixture::new();
    let report = fx.cook("out");
    assert_eq!(report.cooked, names(&["Maps/Boot"]));
    assert!(report.full_cook_reason.is_some());
    let out = fx.dir.path().join("out");
    assert_eq!(
        ContentManifest::load(&out).expect("manifest"),
        report.manifest
    );
    let bytes = fs::read(out.join("Maps/Boot.cmap")).expect("cooked");
    assert_eq!(map::decode(&bytes).expect("decodes").name, "Boot");
    assert!(
        db::default_path(&out).is_file(),
        "cook db written next to the output"
    );
}

#[test]
fn unchanged_project_cooks_nothing() {
    let fx = Fixture::new().with_graph();
    fx.cook("out");
    let report = fx.cook("out");
    assert!(report.cooked.is_empty(), "recooked: {:?}", report.cooked);
    assert_eq!(report.up_to_date.len(), 5);
    assert_eq!(report.full_cook_reason, None);
}

#[test]
fn touching_without_change_cooks_nothing() {
    let fx = Fixture::new();
    fx.cook("out");
    fx.write("Content/Maps/Boot.fmap", &map_json(2, "Boot", 0.25));
    assert!(fx.cook("out").cooked.is_empty());
}

#[test]
fn change_recooks_asset_and_transitive_dependents_only() {
    let fx = Fixture::new().with_graph();
    fx.cook("out");
    fx.write("Content/Nodes/Leaf.ftest", "deps:\nleaf v2\n");
    let report = fx.cook("out");
    assert_eq!(
        report.cooked,
        names(&["Nodes/Leaf", "Nodes/Mid", "Nodes/Top"])
    );
    assert_eq!(report.up_to_date, names(&["Maps/Boot", "Nodes/Other"]));

    fx.write("Content/Nodes/Top.ftest", "deps: Nodes/Mid\ntop v2\n");
    assert_eq!(fx.cook("out").cooked, names(&["Nodes/Top"]));
}

#[test]
fn dependency_edits_are_tracked() {
    let fx = Fixture::new().with_graph();
    fx.cook("out");
    // Other gains a dependency on Leaf: Other recooks, and later Leaf changes reach it.
    fx.write("Content/Nodes/Other.ftest", "deps: Nodes/Leaf\nother\n");
    assert_eq!(fx.cook("out").cooked, names(&["Nodes/Other"]));
    fx.write("Content/Nodes/Leaf.ftest", "deps:\nleaf v3\n");
    let cooked = fx.cook("out").cooked;
    assert!(cooked.contains(&"Nodes/Other".to_owned()), "{cooked:?}");
}

#[test]
fn added_and_removed_assets() {
    let fx = Fixture::new();
    fx.cook("out");
    fx.write("Content/Maps/Second.fmap", &map_json(3, "Second", 0.5));
    let report = fx.cook("out");
    assert_eq!(report.cooked, names(&["Maps/Second"]));

    fs::remove_file(fx.project().join("Content/Maps/Second.fmap")).expect("rm");
    let report = fx.cook("out");
    assert_eq!(report.removed, names(&["Maps/Second"]));
    assert!(report.cooked.is_empty());
    assert!(!fx.dir.path().join("out/Maps/Second.cmap").exists());
}

#[test]
fn missing_or_tampered_output_is_recooked() {
    let fx = Fixture::new();
    fx.cook("out");
    let cooked = fx.dir.path().join("out/Maps/Boot.cmap");
    fs::write(&cooked, b"tampered").expect("tamper");
    assert_eq!(fx.cook("out").cooked, names(&["Maps/Boot"]));
    fs::remove_file(&cooked).expect("rm");
    assert_eq!(fx.cook("out").cooked, names(&["Maps/Boot"]));
}

#[test]
fn corrupt_or_foreign_db_falls_back_to_full_cook() {
    let fx = Fixture::new();
    fx.cook("out");
    let db_path = db::default_path(&fx.dir.path().join("out"));
    fs::write(&db_path, "{ not json").expect("corrupt");
    let report = fx.cook("out");
    assert_eq!(report.cooked, names(&["Maps/Boot"]));
    assert!(
        report
            .full_cook_reason
            .expect("reason")
            .contains("unreadable")
    );

    let mut req = fx.request("out");
    req.config = "shipping".to_owned();
    let report = cook_project(&req).expect("cook");
    assert_eq!(report.cooked, names(&["Maps/Boot"]));
}

#[test]
fn files_the_cooker_did_not_write_survive_every_kind_of_cook() {
    let fx = Fixture::new().with_graph();
    let out = fx.dir.path().join("out");
    fx.cook("out");
    fs::write(out.join("notes.txt"), b"mine").expect("unrelated file");
    fs::create_dir_all(out.join("Nodes")).expect("dir");
    fs::write(out.join("Nodes/mine.bin"), b"mine too").expect("unrelated file");

    fx.cook("out"); // incremental
    fs::remove_file(db::default_path(&out)).expect("drop db"); // full cook (no database)
    fx.cook("out");
    let mut forced = fx.request("out");
    forced.force = true;
    cook_project_with(&forced, &[&MapProcessor, &TestProcessor]).expect("forced");
    fs::remove_file(fx.project().join("Content/Nodes/Other.ftest")).expect("remove asset");
    let report = fx.cook("out"); // prunes the removed asset's output

    assert_eq!(report.removed, names(&["Nodes/Other"]));
    assert!(!out.join("Nodes/Other.ctest").exists(), "stale output kept");
    assert_eq!(fs::read(out.join("notes.txt")).expect("survives"), b"mine");
    assert_eq!(
        fs::read(out.join("Nodes/mine.bin")).expect("survives"),
        b"mine too"
    );
}

#[test]
fn first_cook_refuses_a_directory_it_does_not_own() {
    let fx = Fixture::new();
    let out = fx.dir.path().join("out");
    fs::create_dir_all(&out).expect("dir");
    fs::write(out.join("precious.txt"), b"keep").expect("file");
    for force in [false, true] {
        let mut request = fx.request("out");
        request.force = force;
        let err = cook_project(&request).expect_err("must refuse");
        assert!(matches!(err, CookError::OutputNotOwned(_)), "{err}");
    }
    assert_eq!(
        fs::read(out.join("precious.txt")).expect("untouched"),
        b"keep"
    );
    assert_eq!(
        fs::read_dir(&out).expect("dir").count(),
        1,
        "nothing written"
    );
}

#[test]
fn legacy_output_without_a_ledger_is_recognized_by_its_manifest() {
    let fx = Fixture::new();
    let out = fx.dir.path().join("out");
    fx.cook("out");
    fs::remove_file(out.join(LEDGER_FILE)).expect("simulate pre-ledger output");
    fs::write(out.join("unrelated.txt"), b"x").expect("file");
    fx.cook("out");
    assert!(out.join(LEDGER_FILE).is_file());
    assert!(out.join("unrelated.txt").is_file());
}

#[test]
fn output_directories_overlapping_inputs_are_rejected() {
    let fx = Fixture::new();
    let engine = fx.dir.path().join("engine");
    fs::create_dir_all(&engine).expect("dir");
    for (out, engine_content) in [
        (fx.project().join("Content"), None),
        (fx.project().join("Content/Cooked"), None),
        (fx.project(), None),
        (fx.dir.path().to_path_buf(), None),
        (engine.join("Out"), Some(engine.clone())),
    ] {
        let mut request = CookRequest::new(&fx.project(), &out, "Win64", "test");
        request.engine_content = engine_content;
        let err = cook_project(&request).expect_err("overlap");
        assert!(
            err.to_string().contains("output directory"),
            "{}: {err}",
            out.display()
        );
    }
    // A sibling of Content inside the project is fine.
    let ok = CookRequest::new(&fx.project(), &fx.project().join("Cooked"), "Win64", "test");
    cook_project(&ok).expect("output next to Content");
}

#[test]
fn incremental_equals_clean_cook() {
    let fx = Fixture::new().with_graph();
    fx.cook("incremental");
    fx.write("Content/Nodes/Leaf.ftest", "deps:\nleaf v2\n");
    fx.write("Content/Maps/Second.fmap", &map_json(3, "Second", 0.5));
    fx.cook("incremental");
    fx.cook("clean");
    assert_eq!(
        tree(&fx.dir.path().join("incremental")),
        tree(&fx.dir.path().join("clean"))
    );
}

#[test]
fn parallel_cook_equals_serial_cook() {
    let fx = Fixture::new().with_graph();
    for i in 0..20 {
        fx.write(
            &format!("Content/Nodes/Wide{i}.ftest"),
            &format!("deps: Nodes/Top\nw{i}\n"),
        );
    }
    let mut serial = fx.request("serial");
    serial.jobs = 1;
    let mut parallel = fx.request("parallel");
    parallel.jobs = 8;
    let processors: [&dyn Processor; 2] = [&MapProcessor, &TestProcessor];
    cook_project_with(&serial, &processors).expect("serial");
    cook_project_with(&parallel, &processors).expect("parallel");
    assert_eq!(tree(&serial.out_dir), tree(&parallel.out_dir));
    assert_eq!(
        fs::read(&serial.db_path).expect("serial db"),
        fs::read(&parallel.db_path).expect("parallel db")
    );
}

#[test]
fn processor_version_bump_recooks_its_assets() {
    struct MapNext;
    impl Processor for MapNext {
        fn id(&self) -> &'static str {
            MapProcessor.id()
        }
        fn version(&self) -> u32 {
            MapProcessor.version() + 1
        }
        fn format_version(&self) -> u32 {
            MapProcessor.format_version()
        }
        fn source_extension(&self) -> &'static str {
            MapProcessor.source_extension()
        }
        fn cooked_extension(&self) -> &'static str {
            MapProcessor.cooked_extension()
        }
        fn kind(&self) -> AssetKind {
            MapProcessor.kind()
        }
        fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
            MapProcessor.cook(ctx, name)
        }
    }
    let fx = Fixture::new().with_graph();
    fx.cook("out");
    let report = cook_project_with(&fx.request("out"), &[&MapNext, &TestProcessor]).expect("cook");
    assert_eq!(report.cooked, names(&["Maps/Boot"]));
}

#[test]
fn cycles_are_reported_with_their_path() {
    let fx = Fixture::new();
    fx.write("Content/Nodes/A.ftest", "deps: Nodes/B\na\n");
    fx.write("Content/Nodes/B.ftest", "deps: Nodes/A\nb\n");
    let err =
        cook_project_with(&fx.request("out"), &[&MapProcessor, &TestProcessor]).expect_err("cycle");
    let CookError::DependencyCycle(path) = err else {
        panic!("expected a cycle, got {err}");
    };
    assert_eq!(path.first(), path.last());
    assert!(path.len() == 3, "{path:?}");
}

#[test]
fn unknown_and_undeclared_dependencies_fail() {
    let fx = Fixture::new();
    fx.write("Content/Nodes/A.ftest", "deps: Nodes/Missing\na\n");
    let err = cook_project_with(&fx.request("out"), &[&MapProcessor, &TestProcessor])
        .expect_err("unknown dep");
    assert!(matches!(err, CookError::UnknownDependency { .. }), "{err}");

    let fx = Fixture::new();
    fx.write("Content/Sneaky.fsneaky", "");
    let err = cook_project_with(&fx.request("out"), &[&MapProcessor, &SneakyProcessor])
        .expect_err("undeclared");
    assert!(matches!(err, CookError::UndeclaredDependency(_)), "{err}");
}

#[test]
fn reads_outside_the_project_are_rejected() {
    struct Escaping;
    impl Processor for Escaping {
        fn id(&self) -> &'static str {
            "test.escape"
        }
        fn version(&self) -> u32 {
            1
        }
        fn format_version(&self) -> u32 {
            1
        }
        fn source_extension(&self) -> &'static str {
            "fescape"
        }
        fn cooked_extension(&self) -> &'static str {
            "cescape"
        }
        fn kind(&self) -> AssetKind {
            AssetKind::Map
        }
        fn cook(&self, ctx: &mut CookContext<'_>, _: &str) -> Result<CookedAsset, CookError> {
            ctx.read_file("../outside.txt")?;
            unreachable!("read outside the project must fail")
        }
    }
    let fx = Fixture::new();
    fx.write("Content/E.fescape", "");
    let err =
        cook_project_with(&fx.request("out"), &[&MapProcessor, &Escaping]).expect_err("escape");
    assert!(err.to_string().contains("project-relative"), "{err}");
}

#[test]
fn job_execution_is_self_contained() {
    // What a worker process / remote machine runs: same result as the in-process cook.
    let fx = Fixture::new();
    let report = fx.cook("out");
    let job = CookJob {
        name: "Maps/Boot".to_owned(),
        processor: "fe.map".to_owned(),
        platform: "Win64".to_owned(),
        config: "test".to_owned(),
        dep_keys: BTreeMap::new(),
        refs: BTreeMap::new(),
    };
    let input = LocalInput {
        project_dir: fx.project(),
        engine_content: None,
    };
    let result = execute_job(&job, &[&MapProcessor], &input).expect("job");
    let db = CookDb::load(&db::default_path(&fx.dir.path().join("out")))
        .expect("db")
        .expect("present");
    assert_eq!(result.record, db.assets["Maps/Boot"]);
    assert_eq!(report.manifest.assets[0].guid, result.record.guid);
    let job_json = serde_json::to_string(&job).expect("jobs serialize");
    assert_eq!(
        serde_json::from_str::<CookJob>(&job_json).expect("parse"),
        job
    );
}

#[test]
fn on_the_fly_matches_cooked() {
    let fx = Fixture::new();
    fx.cook("out");
    let cooked = map::decode(&fs::read(fx.dir.path().join("out/Maps/Boot.cmap")).expect("read"))
        .expect("decodes");
    let fly = cook_map_on_the_fly(&fx.project(), "Maps/Boot").expect("on the fly");
    assert_eq!(fly, cooked);
}

#[test]
fn missing_startup_map_fails() {
    let fx = Fixture::new();
    fs::remove_file(fx.project().join("Content/Maps/Boot.fmap")).expect("rm");
    assert!(matches!(
        cook_project(&fx.request("out")),
        Err(CookError::MissingStartupMap(_))
    ));
}

#[test]
fn format_check_detects_and_fixes() {
    let fx = Fixture::new();
    let content = fx.project().join("Content");
    let project: &[&Path] = &[&content];
    assert!(check_format(project, false).expect("check").is_empty());
    fx.write(
        "Content/Maps/Boot.fmap",
        &map_json(2, "Boot", 0.25).replace('\n', "\r\n"),
    );
    assert_eq!(check_format(project, false).expect("check").len(), 1);
    assert_eq!(check_format(project, true).expect("fix").len(), 1);
    assert!(check_format(project, false).expect("check").is_empty());
}

// --- Shaders (M2.3) -----------------------------------------------------------------------

const SHADER_HLSL: &str = "#include \"Inc/Value.hlsl\"\n\
RWByteAddressBuffer o : register(u0);\n\
[numthreads(1, 1, 1)] void main() { o.Store(0, VALUE + FLAG); }\n";

fn shader_json(guid: u128, name: &str, features: &[&str], budget: u32) -> String {
    ShaderSource {
        format: shader_source::FORMAT.to_owned(),
        schema_version: shader_source::SCHEMA_VERSION,
        guid: Guid::from_u128(guid),
        name: name.to_owned(),
        notes: None,
        source: format!("{name}.hlsl"),
        features: features.iter().map(|f| (*f).to_owned()).collect(),
        max_permutations: budget,
        entries: vec![shader_source::EntrySource {
            name: "main".to_owned(),
            function: "main".to_owned(),
            stage: fe_shader::Stage::Compute,
        }],
    }
    .to_canonical_json()
}

impl Fixture {
    fn with_shader(self) -> Fixture {
        self.write(
            "Content/Shaders/Fill.fshader",
            &shader_json(50, "Fill", &["FLAG"], 2),
        );
        self.write("Content/Shaders/Fill.hlsl", SHADER_HLSL);
        self.write("Content/Shaders/Inc/Value.hlsl", "#define VALUE 3\n");
        self
    }

    fn cook_all(&self, out: &str) -> Result<CookReport, CookError> {
        cook_project(&self.request(out))
    }
}

#[test]
fn shaders_cook_into_libraries_with_every_permutation() {
    let fx = Fixture::new().with_shader();
    let report = fx.cook_all("out").expect("cook");
    let entry = report
        .manifest
        .find(AssetKind::Shader, "Shaders/Fill")
        .expect("shader in manifest");
    let bytes = fs::read(fx.dir.path().join("out").join(&entry.file)).expect("cooked file");
    let library = shader_asset::decode(&bytes).expect("decodes");
    assert_eq!(library.features, ["FLAG"]);
    let perms: Vec<u32> = library.entries.iter().map(|e| e.permutation).collect();
    assert_eq!(perms, [0, 1]);
    assert!(
        library
            .entries
            .iter()
            .all(|e| e.bytecode.starts_with(b"DXBC"))
    );
    assert_ne!(library.entries[0].bytecode, library.entries[1].bytecode);

    let db = CookDb::load(&db::default_path(&fx.dir.path().join("out")))
        .expect("db")
        .expect("present");
    let deps = &db.assets["Shaders/Fill"].deps;
    for file in [
        "Content/Shaders/Fill.fshader",
        "Content/Shaders/Fill.hlsl",
        "Content/Shaders/Inc/Value.hlsl",
    ] {
        assert!(
            deps.iter()
                .any(|d| matches!(d, db::Dependency::File { path, .. } if path == file)),
            "{file} not tracked: {deps:?}"
        );
    }
    assert!(
        deps.iter()
            .any(|d| matches!(d, db::Dependency::Tool { name, .. } if name == "dxc")),
        "compiler version not tracked"
    );
}

#[test]
fn changing_an_include_recooks_only_its_shader() {
    let fx = Fixture::new().with_shader();
    fx.cook_all("out").expect("cook");
    let unchanged = fx.cook_all("out").expect("recook");
    assert!(unchanged.cooked.is_empty(), "{:?}", unchanged.cooked);
    fx.write("Content/Shaders/Inc/Value.hlsl", "#define VALUE 4\n");
    let changed = fx.cook_all("out").expect("recook");
    assert_eq!(changed.cooked, ["Shaders/Fill"]);
}

#[test]
fn shader_cooks_are_deterministic_across_worker_counts() {
    let fx = Fixture::new().with_shader();
    fx.write(
        "Content/Shaders/Other.fshader",
        &shader_json(51, "Other", &[], 1),
    );
    fx.write(
        "Content/Shaders/Other.hlsl",
        &SHADER_HLSL.replace("FLAG", "1"),
    );
    let mut serial = fx.request("serial");
    serial.jobs = 1;
    cook_project(&serial).expect("serial");
    fx.cook_all("parallel").expect("parallel");
    assert_eq!(
        tree(&fx.dir.path().join("serial")),
        tree(&fx.dir.path().join("parallel"))
    );
}

#[test]
fn permutation_budgets_and_compile_errors_fail_the_cook_clearly() {
    let fx = Fixture::new().with_shader();
    fx.write(
        "Content/Shaders/Fill.fshader",
        &shader_json(50, "Fill", &["FLAG", "MORE"], 2),
    );
    let err = fx.cook_all("out").expect_err("over budget");
    assert!(err.to_string().contains("over the budget of 2"), "{err}");

    let fx = Fixture::new().with_shader();
    fx.write(
        "Content/Shaders/Inc/Value.hlsl",
        "#define VALUE 3\nflaot broken;\n",
    );
    let err = fx.cook_all("out").expect_err("compile error");
    assert!(
        err.to_string()
            .contains("Content/Shaders/Inc/Value.hlsl:2:"),
        "{err}"
    );
}

#[test]
fn engine_content_is_mounted_cooked_and_reserved() {
    let fx = Fixture::new();
    let engine = fx.dir.path().join("engine-content");
    fs::create_dir_all(engine.join("Shaders/Inc")).expect("dirs");
    fs::write(
        engine.join("Shaders/Eng.fshader"),
        shader_json(60, "Eng", &[], 1),
    )
    .expect("w");
    fs::write(
        engine.join("Shaders/Eng.hlsl"),
        SHADER_HLSL.replace("FLAG", "0"),
    )
    .expect("w");
    fs::write(engine.join("Shaders/Inc/Value.hlsl"), "#define VALUE 9\n").expect("w");
    let mut request = fx.request("out");
    request.engine_content = Some(engine.clone());
    let report = cook_project(&request).expect("cook");
    let entry = report
        .manifest
        .find(AssetKind::Shader, "Engine/Shaders/Eng")
        .expect("engine shader in manifest");
    assert_eq!(entry.file, "Engine/Shaders/Eng.cshader");
    let cooked = fs::read(fx.dir.path().join("out").join(&entry.file)).expect("cooked");
    let fly = cook_in_memory(
        &fx.project(),
        Some(&engine),
        "Engine/Shaders/Eng",
        "Win64",
        "test",
    )
    .expect("on the fly");
    assert_eq!(fly, cooked, "cook-on-the-fly must equal the packaged bytes");
    let kinds = list_assets(&fx.project(), Some(&engine)).expect("list");
    assert!(kinds.contains(&("Engine/Shaders/Eng".to_owned(), AssetKind::Shader)));

    fx.write("Content/Engine/Shaders/X.fshader", "{}");
    let err = cook_project(&request).expect_err("reserved");
    assert!(err.to_string().contains("reserved"), "{err}");
}

/// JSON asset type (`.fref`) that references another asset by GUID and may carry a bulk
/// sidecar: `{"format", "guid", "uses": <guid or null>, "bulk": [...], "value"}`.
struct RefProcessor;

impl RefProcessor {
    fn parse(ctx: &mut CookContext<'_>, name: &str) -> serde_json::Value {
        serde_json::from_slice(&ctx.read_source(&RefProcessor, name).expect("source"))
            .expect("json")
    }
}

impl Processor for RefProcessor {
    fn id(&self) -> &'static str {
        "test.ref"
    }
    fn version(&self) -> u32 {
        1
    }
    fn format_version(&self) -> u32 {
        1
    }
    fn source_extension(&self) -> &'static str {
        "fref"
    }
    fn cooked_extension(&self) -> &'static str {
        "cref"
    }
    fn kind(&self) -> AssetKind {
        AssetKind::Map
    }
    fn asset_dependencies(
        &self,
        ctx: &mut CookContext<'_>,
        name: &str,
    ) -> Result<Vec<String>, CookError> {
        let v = Self::parse(ctx, name);
        match v["uses"].as_str() {
            Some(g) => Ok(vec![ctx.resolve(g.parse().expect("guid"))?.to_owned()]),
            None => Ok(Vec::new()),
        }
    }
    fn cook(&self, ctx: &mut CookContext<'_>, name: &str) -> Result<CookedAsset, CookError> {
        let v = Self::parse(ctx, name);
        let mut out = v["value"].as_str().unwrap_or("").to_owned();
        if let Some(g) = v["uses"].as_str() {
            let dep = ctx.resolve(g.parse().expect("guid"))?.to_owned();
            out.push_str(&format!(
                " uses {dep}:{}",
                &ctx.depend_on_asset(&dep)?.to_hex()[..8]
            ));
        }
        if let Some(list) = v.get("bulk") {
            let refs: Vec<crate::bulk::BulkRef> =
                serde_json::from_value(list.clone()).expect("bulk");
            for b in &refs {
                out.push_str(&format!(" bulk {}", ctx.read_bulk(self, name, b)?.len()));
            }
        }
        let derived = v["derived"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|suffix| {
                let suffix = suffix.as_str().expect("suffix");
                DerivedAsset {
                    suffix: suffix.to_owned(),
                    kind: AssetKind::Texture,
                    extension: "cderived".to_owned(),
                    bytes: format!("{out}/{suffix}").into_bytes(),
                }
            })
            .collect();
        Ok(CookedAsset {
            guid: v["guid"].as_str().expect("guid").parse().expect("guid"),
            bytes: out.into_bytes(),
            derived,
        })
    }
}

fn ref_json(guid: u128, uses: Option<u128>, value: &str) -> String {
    let uses = uses.map_or("null".to_owned(), |u| format!("\"{}\"", Guid::from_u128(u)));
    format!(
        "{{\"format\": \"test.ref\", \"guid\": \"{}\", \"uses\": {uses}, \"value\": \"{value}\"}}",
        Guid::from_u128(guid)
    )
}

fn cook_refs(fx: &Fixture, out: &str) -> Result<CookReport, CookError> {
    cook_project_with(&fx.request(out), &[&MapProcessor, &RefProcessor])
}

#[test]
fn guid_references_resolve_and_survive_renames() {
    let fx = Fixture::new();
    fx.write(
        "Content/Props/Rock.fref",
        &ref_json(0x100, Some(0x200), "rock"),
    );
    fx.write(
        "Content/Materials/Stone.fref",
        &ref_json(0x200, None, "stone"),
    );
    let first = cook_refs(&fx, "out").expect("cook");
    assert_eq!(
        first.cooked,
        names(&["Maps/Boot", "Materials/Stone", "Props/Rock"])
    );
    let rock = fs::read_to_string(fx.dir.path().join("out/Props/Rock.cref")).expect("rock");
    assert!(rock.starts_with("rock uses Materials/Stone:"), "{rock}");

    // Rename the referenced asset: the GUID reference still resolves; the referrer recooks
    // because its dependency's name changed.
    fs::create_dir_all(fx.project().join("Content/Library")).expect("dir");
    fs::rename(
        fx.project().join("Content/Materials/Stone.fref"),
        fx.project().join("Content/Library/Granite.fref"),
    )
    .expect("rename");
    let second = cook_refs(&fx, "out").expect("cook after rename");
    assert_eq!(second.cooked, names(&["Library/Granite", "Props/Rock"]));
    assert_eq!(second.removed, names(&["Materials/Stone"]));
    let rock = fs::read_to_string(fx.dir.path().join("out/Props/Rock.cref")).expect("rock");
    assert!(rock.starts_with("rock uses Library/Granite:"), "{rock}");

    // Nothing changed: nothing recooks.
    assert!(cook_refs(&fx, "out").expect("again").cooked.is_empty());
}

#[test]
fn unknown_references_and_duplicate_guids_fail_the_cook() {
    let fx = Fixture::new();
    fx.write(
        "Content/Props/Rock.fref",
        &ref_json(0x100, Some(0x999), "rock"),
    );
    let err = cook_refs(&fx, "out").expect_err("unknown reference");
    assert!(
        matches!(err, CookError::UnresolvedReference(g) if g == Guid::from_u128(0x999)),
        "{err}"
    );

    let fx = Fixture::new();
    fx.write("Content/A.fref", &ref_json(0x100, None, "a"));
    fx.write("Content/B.fref", &ref_json(0x100, None, "b"));
    let err = cook_refs(&fx, "out").expect_err("duplicate guid");
    assert!(matches!(err, CookError::DuplicateGuid { .. }), "{err}");
    assert!(!fx.dir.path().join("out/A.cref").exists(), "nothing cooked");
}

#[test]
fn bulk_sidecars_are_read_tracked_and_verified() {
    let fx = Fixture::new();
    let data = vec![7u8; 4096];
    fx.write("Content/Props/Mesh.fref.bulk", "");
    fs::write(fx.project().join("Content/Props/Mesh.fref.bulk"), &data).expect("bulk");
    let json = format!(
        "{{\"format\": \"test.ref\", \"guid\": \"{}\", \"uses\": null, \"value\": \"mesh\", \"bulk\": [{{\"file\": \"Mesh.fref.bulk\", \"hash\": \"{}\"}}]}}",
        Guid::from_u128(0x300),
        crate::hash::ContentHash::of(&data)
    );
    fx.write("Content/Props/Mesh.fref", &json);
    cook_refs(&fx, "out").expect("cook");
    let mesh = fs::read_to_string(fx.dir.path().join("out/Props/Mesh.cref")).expect("mesh");
    assert_eq!(mesh, "mesh bulk 4096");

    // Tampered sidecar: the recorded hash catches it.
    fs::write(
        fx.project().join("Content/Props/Mesh.fref.bulk"),
        vec![8u8; 4096],
    )
    .expect("tamper");
    let err = cook_refs(&fx, "out").expect_err("tampered");
    assert!(err.to_string().contains("recorded hash"), "{err}");
}

/// The GUID of the test processor's asset `name` (see `TestProcessor::cook`).
fn test_guid(name: &str) -> Guid {
    Guid::from_u128(1000 + name.bytes().map(u128::from).sum::<u128>())
}

/// A processor's derived assets are regular cooked assets: listed in the manifest under stable
/// GUIDs and names, kept up to date with their source, recooked when missing and pruned when
/// the source stops generating them; an incremental cook ends where a clean one does.
#[test]
fn derived_assets_are_cooked_listed_and_pruned() {
    let fx = Fixture::new();
    fx.write(
        "Content/Nodes/Baked.ftest",
        "deps:\nbaked\nderived: albedo, normal\n",
    );
    let report = fx.cook("out");
    let out = fx.dir.path().join("out");
    let parent = test_guid("Nodes/Baked");
    for suffix in ["albedo", "normal"] {
        let name = format!("Nodes/Baked~{suffix}");
        let entry = report
            .manifest
            .assets
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("{name} in the manifest"));
        assert_eq!(entry.guid, derived_guid(parent, suffix));
        assert_eq!(entry.kind, AssetKind::Texture);
        assert_eq!(entry.file, format!("{name}.ctestd"));
        assert_eq!(
            fs::read(out.join(&entry.file)).expect("derived output"),
            format!("baked/{suffix}").into_bytes()
        );
    }
    assert!(fx.cook("out").cooked.is_empty(), "nothing changed");

    // A missing derived output recooks its source.
    fs::remove_file(out.join("Nodes/Baked~normal.ctestd")).expect("remove");
    assert_eq!(fx.cook("out").cooked, names(&["Nodes/Baked"]));
    assert!(out.join("Nodes/Baked~normal.ctestd").exists(), "restored");

    // Dropping one prunes it; the incremental result matches a clean cook.
    fx.write(
        "Content/Nodes/Baked.ftest",
        "deps:\nbaked\nderived: albedo\n",
    );
    let report = fx.cook("out");
    assert!(!out.join("Nodes/Baked~normal.ctestd").exists(), "pruned");
    assert!(
        report
            .manifest
            .assets
            .iter()
            .all(|e| e.name != "Nodes/Baked~normal")
    );
    fx.cook("clean");
    assert_eq!(tree(&out), tree(&fx.dir.path().join("clean")));
}

#[test]
fn derived_guids_are_stable_and_distinct() {
    let (a, b) = (Guid::from_u128(1), Guid::from_u128(2));
    assert_eq!(derived_guid(a, "albedo"), derived_guid(a, "albedo"));
    assert_ne!(derived_guid(a, "albedo"), derived_guid(a, "normal"));
    assert_ne!(derived_guid(a, "albedo"), derived_guid(b, "albedo"));
    let bytes = derived_guid(a, "albedo");
    let bytes = bytes.as_bytes();
    assert_eq!(bytes[6] >> 4, 8, "version 8");
    assert_eq!(bytes[8] >> 6, 0b10, "RFC variant");
    // Pinned: cooked references to derived assets must survive cooker updates.
    assert_eq!(
        derived_guid(a, "albedo").to_string(),
        PINNED_DERIVED_GUID,
        "derived GUIDs changed: every cooked reference to a derived asset breaks"
    );
}

const PINNED_DERIVED_GUID: &str = "c216f037-d0d0-8a97-929c-ef3c9bca8977";

#[test]
fn derived_suffixes_and_the_separator_are_checked() {
    for (source, problem) in [
        ("deps:\nx\nderived: Albedo\n", "lowercase"),
        ("deps:\nx\nderived: a, a\n", "two derived assets"),
    ] {
        let fx = Fixture::new();
        fx.write("Content/Nodes/Bad.ftest", source);
        let err = cook_project_with(&fx.request("out"), &[&MapProcessor, &TestProcessor])
            .expect_err(problem);
        assert!(err.to_string().contains(problem), "{err}");
    }
    let fx = Fixture::new();
    fx.write("Content/Nodes/A~b.ftest", "deps:\nx\n");
    let err = cook_project_with(&fx.request("out"), &[&MapProcessor, &TestProcessor])
        .expect_err("reserved separator");
    assert!(
        err.to_string().contains("reserved for derived assets"),
        "{err}"
    );
}

/// Cooking a source on the fly hands back its derived assets (they have no source to cook from).
#[test]
fn on_the_fly_cooks_return_derived_assets() {
    let fx = Fixture::new();
    fx.write(
        "Content/Materials/Baked.fref",
        r#"{"format": "test.ref", "guid": "00000000-0000-0000-0000-000000000300", "value": "baked", "derived": ["albedo"]}"#,
    );
    let report = cook_refs(&fx, "out").expect("cook");
    let fly = cook_asset_on_the_fly_with(
        &fx.project(),
        None,
        Guid::from_u128(0x300),
        &[&MapProcessor, &RefProcessor],
    )
    .expect("on the fly");
    let entry = report
        .manifest
        .assets
        .iter()
        .find(|e| e.name == "Materials/Baked~albedo")
        .expect("derived entry");
    let bytes = fs::read(fx.dir.path().join("out").join(&entry.file)).expect("cooked");
    assert_eq!(fly.derived, vec![(entry.guid, AssetKind::Texture, bytes)]);
}
