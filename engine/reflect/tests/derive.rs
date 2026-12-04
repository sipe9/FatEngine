//! The derive against serde itself: for every serde form the derive models, the description
//! names exactly what serde writes (`check_strict` of serde's output), the fields it marks
//! optional are the ones serde lets you leave out (`minimal` deserializes), and every field it
//! describes is one serde knows (`maximal` deserializes under `deny_unknown_fields`).

use std::collections::BTreeMap;
use std::fmt::Debug;

use fe_reflect::{
    Reflect, Registry, Tagging, Type, VariantKind, check, check_strict, maximal, minimal,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The description and serde agree on `T`, both ways.
fn agrees<T: Reflect + Serialize + DeserializeOwned + Debug>() {
    let ty = T::reflect();
    for (what, value) in [("minimal", minimal(ty)), ("maximal", maximal(ty))] {
        let parsed: T = serde_json::from_value(value.clone())
            .unwrap_or_else(|e| panic!("serde rejects the {what} {value}: {e}"));
        let written = serde_json::to_value(&parsed).expect("serialize");
        check_strict(ty, &written)
            .unwrap_or_else(|p| panic!("serde wrote {written} for the {what} value: {p:?}"));
        check(ty, &value).unwrap_or_else(|p| panic!("the {what} {value} fails its check: {p:?}"));
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(deny_unknown_fields)]
/// A struct with every field form.
struct Plain {
    /// Required.
    #[reflect(min = 1, max = 9, unit = "m")]
    a: u32,
    #[serde(default)]
    b: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    c: Option<String>,
    /// Optional without a default: serde reads a missing Option as None.
    d: Option<i8>,
    #[serde(skip)]
    hidden: u8,
    #[serde(rename = "E")]
    e: Vec<bool>,
    #[reflect(min = -1.0, max = 1.0)]
    f: [f64; 2],
    g: BTreeMap<String, u16>,
    r#type: u8,
    #[serde(default = "seven", skip_serializing_if = "is_seven")]
    h: u64,
    inner: Inner,
}

fn seven() -> u64 {
    7
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde's signature")]
fn is_seven(v: &u64) -> bool {
    *v == 7
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(default)]
struct Inner {
    x: i16,
    y: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
struct Newtype(Vec<u8>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(transparent)]
struct Transparent {
    value: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Reflect)]
#[serde(rename_all = "snake_case")]
enum Slot {
    /// The first.
    BaseColor,
    Normal,
    #[serde(rename = "spec")]
    Specular,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
enum External {
    Unit,
    New(u32),
    Record { x: f32, slots: BTreeMap<Slot, bool> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Internal {
    Empty,
    Point { x: f32, y: f32 },
    Wrapped(Inner),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(tag = "t", content = "c")]
enum Adjacent {
    None,
    Some(String),
    Pair { a: u8, b: u8 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
#[serde(untagged)]
enum Untagged {
    Number(u32),
    Named { name: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Reflect)]
struct Tree {
    label: String,
    children: Vec<Tree>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    next: Option<Box<Tree>>,
}

#[test]
fn descriptions_agree_with_serde() {
    agrees::<Plain>();
    agrees::<Inner>();
    agrees::<Newtype>();
    agrees::<Transparent>();
    agrees::<Slot>();
    agrees::<External>();
    agrees::<Internal>();
    agrees::<Adjacent>();
    agrees::<Untagged>();
    agrees::<Tree>();
}

#[test]
fn fields_are_described_as_serde_names_and_reads_them() {
    let Type::Struct(info) = Plain::reflect() else {
        panic!("a struct")
    };
    let names: Vec<_> = info.fields.iter().map(|f| f.name).collect();
    assert_eq!(
        names,
        ["a", "b", "c", "d", "E", "f", "g", "type", "h", "inner"]
    );
    assert_eq!(info.doc, "A struct with every field form.");
    assert!(info.closed);
    let required: Vec<_> = info
        .fields
        .iter()
        .filter(|f| f.required())
        .map(|f| f.name)
        .collect();
    assert_eq!(required, ["a", "E", "f", "g", "type", "inner"]);
    let a = &info.fields[0];
    assert_eq!(a.doc, "Required.");
    assert_eq!(
        (a.hints.min, a.hints.max, a.hints.unit),
        (Some(1.0), Some(9.0), Some("m"))
    );
    assert!(matches!(Newtype::reflect(), Type::List(_)));
    assert!(matches!(
        Transparent::reflect(),
        Type::String { format: None }
    ));

    let Type::Enum(slot) = Slot::reflect() else {
        panic!("an enum")
    };
    assert!(slot.is_unit_only());
    let names: Vec<_> = slot.variants.iter().map(|v| v.name).collect();
    assert_eq!(names, ["base_color", "normal", "spec"]);
    assert_eq!(slot.variants[0].doc, "The first.");
    let Type::Enum(internal) = Internal::reflect() else {
        panic!("an enum")
    };
    assert_eq!(internal.tagging, Tagging::Internal { tag: "type" });
    assert!(matches!(internal.variants[1].kind, VariantKind::Struct(f) if f.len() == 2));
}

/// serde's rename rules, applied by the derive as serde applies them.
#[test]
fn rename_rules_match_serde() {
    macro_rules! rules {
        ($($rule:literal => $s:ident, $e:ident;)*) => {$(
            #[derive(Serialize, Reflect, Default)]
            #[serde(rename_all = $rule)]
            #[allow(non_snake_case, reason = "the test")]
            struct $s { one_two_three: u8, x: u8 }
            #[derive(Serialize, Reflect)]
            #[serde(rename_all = $rule)]
            #[allow(clippy::upper_case_acronyms, reason = "the test")]
            enum $e { OneTwo, X, ABc }
            {
                let written = serde_json::to_value($s::default()).unwrap();
                let Type::Struct(info) = $s::reflect() else { panic!() };
                for f in info.fields {
                    assert!(written.get(f.name).is_some(), "{}: field {} not in {written}", $rule, f.name);
                }
                let Type::Enum(info) = $e::reflect() else { panic!() };
                for (v, value) in info.variants.iter().zip([$e::OneTwo, $e::X, $e::ABc]) {
                    assert_eq!(json!(v.name), serde_json::to_value(value).unwrap(), "{}", $rule);
                }
            }
        )*};
    }
    rules! {
        "lowercase" => S1, E1;
        "UPPERCASE" => S2, E2;
        "PascalCase" => S3, E3;
        "camelCase" => S4, E4;
        "snake_case" => S5, E5;
        "SCREAMING_SNAKE_CASE" => S6, E6;
        "kebab-case" => S7, E7;
        "SCREAMING-KEBAB-CASE" => S8, E8;
    }
}

#[test]
fn checks_find_what_does_not_fit() {
    let good = serde_json::to_value(Plain {
        a: 3,
        b: 0.5,
        c: None,
        d: Some(-1),
        hidden: 0,
        e: vec![true],
        f: [0.5, -0.5],
        g: BTreeMap::from([("k".to_owned(), 1)]),
        r#type: 2,
        h: 7,
        inner: Inner::default(),
    })
    .unwrap();
    check(Plain::reflect(), &good).expect("fits");

    let broken = |edit: &dyn Fn(&mut Value)| {
        let mut v = good.clone();
        edit(&mut v);
        let problems = check(Plain::reflect(), &v).expect_err("problems");
        problems
            .into_iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        broken(&|v| v["a"] = json!(10)),
        ["at '/a': 10 is outside 1 to 9"]
    );
    assert_eq!(
        broken(&|v| v["a"] = json!(-1)),
        ["at '/a': -1 does not fit in u32"]
    );
    assert_eq!(
        broken(&|v| v["a"] = json!(1.5)),
        ["at '/a': expected an integer, found 1.5"]
    );
    assert_eq!(
        broken(&|v| v["d"] = json!(300)),
        ["at '/d': 300 does not fit in i8"]
    );
    assert_eq!(
        broken(&|v| v["f"][1] = json!(2.0)),
        ["at '/f/1': 2 is outside -1 to 1"]
    );
    // An f32 compares as an f32: 0.99 widened to f64 is 0.9900000095..., still in range.
    #[derive(Serialize, Reflect)]
    struct Narrow {
        #[reflect(min = -0.99, max = 0.99)]
        v: f32,
    }
    let widened = serde_json::to_value(Narrow { v: 0.99 }).unwrap();
    assert!(widened["v"].as_f64().unwrap() > 0.99);
    check(Narrow::reflect(), &widened).expect("in range as f32");
    assert!(check(Narrow::reflect(), &json!({"v": 0.991})).is_err());
    assert_eq!(
        broken(&|v| v["f"] = json!([0.0])),
        ["at '/f': expected 2 elements, found 1"]
    );
    assert_eq!(
        broken(&|v| {
            v.as_object_mut().unwrap().remove("E");
        }),
        ["at the root: missing 'E'"]
    );
    assert_eq!(
        broken(&|v| v["zzz"] = json!(1)),
        ["at the root: unknown field 'zzz'"]
    );
    assert_eq!(
        broken(&|v| v["inner"]["x"] = json!("no")),
        ["at '/inner/x': expected an integer, found a string"]
    );
    // An open struct ignores unknown fields; the strict check does not.
    let mut v = good.clone();
    v["inner"]["extra"] = json!(1);
    check(Plain::reflect(), &v).expect("serde ignores it");
    assert!(check_strict(Plain::reflect(), &v).is_err());

    let enum_problem = |ty: Type, v: Value| check(ty, &v).expect_err("problem")[0].to_string();
    assert_eq!(
        enum_problem(Slot::reflect(), json!("rough")),
        "at the root: 'rough' is not one of base_color, normal, spec"
    );
    assert_eq!(
        enum_problem(
            External::reflect(),
            json!({"Record": {"x": 1.0, "slots": {"bad": true}}})
        ),
        "at '/Record/slots/bad': 'bad' is not a Slot"
    );
    assert_eq!(
        enum_problem(Internal::reflect(), json!({"type": "point", "x": 1.0})),
        "at the root: missing 'y'"
    );
    assert_eq!(
        enum_problem(Untagged::reflect(), json!(true)),
        "at the root: matches no variant of Untagged"
    );
    check(Internal::reflect(), &json!({"type": "wrapped", "x": 1})).expect("newtype fields");
}

#[test]
fn hints_shape_minimal_values() {
    // `a` must be at least 1, `f`'s elements are in [-1, 1].
    let v = minimal(Plain::reflect());
    assert_eq!(v["a"], json!(1));
    assert_eq!(v["f"], json!([0.0, 0.0]));
    assert!(v.get("c").is_none() && v.get("b").is_none());
    let v = maximal(Plain::reflect());
    assert_eq!(v["c"], json!("x"));
    assert_eq!(v["h"], json!(1));
}

mod elsewhere {
    #[derive(fe_reflect::Reflect)]
    #[allow(dead_code, reason = "only described")]
    pub struct Inner {
        pub z: u8,
    }
}

#[derive(Reflect)]
#[allow(dead_code, reason = "only described")]
struct UsesBoth {
    a: Inner,
    b: elsewhere::Inner,
}

#[test]
fn a_registry_holds_each_type_once_by_name() {
    let mut r = Registry::new();
    r.add_root("test.plain", Plain::reflect()).unwrap();
    r.add(Tree::reflect()).unwrap();
    r.add(Plain::reflect()).unwrap();
    let names: Vec<_> = r.types().map(|n| n.name()).collect();
    assert_eq!(names, ["Inner", "Plain", "Tree"]);
    let e = r.add(UsesBoth::reflect()).expect_err("two Inners");
    assert!(e.contains("two types are named Inner"), "{e}");
}

#[test]
fn typescript_and_schema_follow_the_descriptions() {
    let mut r = Registry::new();
    r.add_root("test.plain", Plain::reflect()).unwrap();
    for ty in [
        External::reflect(),
        Internal::reflect(),
        Adjacent::reflect(),
        Untagged::reflect(),
    ] {
        r.add(ty).unwrap();
    }
    let ts = fe_reflect::typescript::generate(&r, "Generated for a test.");
    for line in [
        "// Generated for a test.",
        "export interface AssetFormats {\n  \"test.plain\": Plain;\n}",
        "/** A struct with every field form. */\nexport interface Plain {",
        "  /**\n   * Required.\n   *\n   * @minimum 1\n   * @maximum 9\n   * @unit m\n   */\n  a: number;",
        "  b?: number;",
        "  c?: string | null;",
        "  d?: number | null;",
        "  E: boolean[];",
        "  f: [number, number];",
        "  g: Record<string, number>;",
        "  type: number;",
        "  /**\n   * @format u64\n   * @default 7\n   */\n  h?: number;",
        "export type Slot = \"base_color\" | \"normal\" | \"spec\";",
        " * - `base_color`: The first.",
        "  | { Record: { x: number; slots: Partial<Record<Slot, boolean>> } };",
        "export type Internal =
  | { type: \"empty\" }
  | { type: \"point\"; x: number; y: number }
  | ({ type: \"wrapped\" } & Inner);",
        "export type Adjacent =
  | { t: \"None\" }
  | { t: \"Some\"; c: string }
  | { t: \"Pair\"; c: { a: number; b: number } };",
        "export type Untagged = number | { name: string };",
    ] {
        assert!(ts.contains(line), "missing:\n{line}\n\nin:\n{ts}");
    }
    assert!(!ts.contains("hidden"));

    let schema = fe_reflect::schema::to_json(&r);
    assert_eq!(schema["roots"]["test.plain"], "Plain");
    let a = &schema["types"]["Plain"]["fields"][0];
    assert_eq!(a["name"], "a");
    assert_eq!(a["hints"], json!({"min": 1.0, "max": 9.0, "unit": "m"}));
    assert_eq!(
        a["type"],
        json!({"kind": "int", "signed": false, "bits": 32})
    );
    assert_eq!(schema["types"]["Plain"]["fields"][2]["optional"], true);
    assert_eq!(
        schema["types"]["Slot"]["variants"][2],
        json!({"name": "spec", "doc": "", "kind": "unit"})
    );
    assert_eq!(
        schema["types"]["Internal"]["tagging"],
        json!({"kind": "internal", "tag": "type"})
    );
}

/// A message carrying any JSON (a document tree, a command's arguments).
#[derive(Reflect, Serialize, Deserialize, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
struct Carrier {
    name: String,
    value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extra: Option<Vec<Value>>,
}

#[test]
fn any_json_is_described_as_json() {
    agrees::<Carrier>();
    let any = [
        json!(null),
        json!(true),
        json!(-1.5),
        json!("x"),
        json!([1, {"a": []}]),
    ];
    for v in any {
        let carrier = json!({"name": "n", "value": v, "extra": [v]});
        assert_eq!(check_strict(Carrier::reflect(), &carrier), Ok(()));
    }
    assert!(check(Carrier::reflect(), &json!({"name": "n"})).is_err());

    let mut r = Registry::new();
    r.add(Carrier::reflect()).unwrap();
    let ts = fe_reflect::typescript::generate(&r, "Generated for a test.");
    for line in [
        "// Generated for a test.\n\n/** Any JSON value. */\nexport type JsonValue = null | boolean",
        "  value: JsonValue;",
        "  extra?: JsonValue[] | null;",
    ] {
        assert!(ts.contains(line), "missing:\n{line}\n\nin:\n{ts}");
    }
    let schema = fe_reflect::schema::to_json(&r);
    assert_eq!(
        schema["types"]["Carrier"]["fields"][1]["type"],
        json!({"kind": "json"})
    );

    // Types without any JSON do not declare it.
    let mut plain = Registry::new();
    plain.add(Plain::reflect()).unwrap();
    assert!(!fe_reflect::typescript::generate(&plain, "x").contains("JsonValue"));
}

fn half() -> f32 {
    0.5
}

/// Each way serde can fill in a missing field.
#[derive(Reflect, Serialize, Deserialize, Debug)]
struct FieldDefaults {
    required: u32,
    #[serde(default)]
    from_type: [f32; 3],
    #[serde(default = "half")]
    from_path: f32,
    #[serde(default)]
    unset: Option<u32>,
}

#[derive(Reflect, Serialize, Deserialize, Debug)]
#[serde(default)]
struct StructDefault {
    scale: f32,
    name: String,
}

impl Default for StructDefault {
    fn default() -> Self {
        StructDefault {
            scale: 1.0,
            name: "unnamed".into(),
        }
    }
}

/// What a description gives as each field's default.
fn defaults(ty: Type) -> BTreeMap<&'static str, Value> {
    let Type::Struct(info) = ty else {
        panic!("a struct")
    };
    info.fields
        .iter()
        .filter_map(|f| f.default_value.map(|d| (f.name, d())))
        .collect()
}

#[test]
fn defaults_are_what_serde_fills_in() {
    agrees::<FieldDefaults>();
    agrees::<StructDefault>();
    let filled = serde_json::to_value(
        serde_json::from_value::<FieldDefaults>(json!({"required": 1})).unwrap(),
    )
    .unwrap();
    let described = defaults(FieldDefaults::reflect());
    assert_eq!(
        described.keys().copied().collect::<Vec<_>>(),
        ["from_path", "from_type", "unset"]
    );
    for (name, value) in &described {
        assert_eq!(&filled[name], value, "{name}");
    }
    let filled =
        serde_json::to_value(serde_json::from_value::<StructDefault>(json!({})).unwrap()).unwrap();
    for (name, value) in defaults(StructDefault::reflect()) {
        assert_eq!(filled[name], value, "{name}");
    }
    // The schema carries them (an Option's None is implied, so it is left out).
    let mut r = Registry::new();
    r.add(FieldDefaults::reflect()).unwrap();
    let schema = fe_reflect::schema::to_json(&r);
    let fields = schema["types"]["FieldDefaults"]["fields"]
        .as_array()
        .unwrap();
    let by_name = |n: &str| fields.iter().find(|f| f["name"] == n).unwrap();
    assert_eq!(by_name("from_path")["default"], json!(0.5));
    assert_eq!(by_name("from_type")["default"], json!([0.0, 0.0, 0.0]));
    assert!(by_name("unset").get("default").is_none());
    assert!(by_name("required").get("default").is_none());
}
