use metor_lang::manifest::{Class, Field, Type};
use serde_json::{Value, json};

use super::value::{Check, encode_params, fits, schema};
use crate::coordinator::Params;

fn scalar(name: &str) -> Type {
    Type::Scalar(name.into())
}

fn field(offset: u32, ty: Type) -> Field {
    Field {
        name: "x".into(),
        offset,
        ty,
        required: false,
    }
}

fn array(element: Type, len: u32) -> Type {
    Type::Array {
        element: Box::new(element),
        len,
    }
}

fn class(size: u32, fields: Vec<Field>) -> Type {
    Type::Class(Class {
        name: "test.Point".into(),
        full_name: "test.Point".into(),
        args: Vec::new(),
        bases: Vec::new(),
        size,
        align: 8,
        fields,
    })
}

fn point() -> Type {
    class(8, vec![field(4, scalar("f32"))])
}

/// Encodes `value` as a field of type `ty`, and reads it back as a default.
fn round_trip(ty: Type, size: usize, value: Value) -> Result<Value, String> {
    let params = [field(0, ty)];
    let mut bytes = vec![0; size];
    let given = json!({ "x": value });
    encode_params(&params, Params(&given), &mut bytes).map_err(|e| e.to_string())?;
    let schema = schema(&[(&params, bytes)])
        .expect("fits")
        .expect("a schema");
    let schema: Value = serde_json::from_str(schema.get()).expect("JSON");
    Ok(schema["properties"]["x"]["default"].clone())
}

#[test]
fn test_every_scalar_round_trips_its_limits() {
    for (name, size, values) in [
        ("i8", 1, [json!(i8::MIN), json!(i8::MAX)]),
        ("u8", 1, [json!(0), json!(u8::MAX)]),
        ("i16", 2, [json!(i16::MIN), json!(i16::MAX)]),
        ("u16", 2, [json!(0), json!(u16::MAX)]),
        ("i32", 4, [json!(i32::MIN), json!(i32::MAX)]),
        ("u32", 4, [json!(0), json!(u32::MAX)]),
        ("usize", 4, [json!(0), json!(u32::MAX)]),
        ("i64", 8, [json!(i64::MIN), json!(i64::MAX)]),
        ("u64", 8, [json!(0), json!(u64::MAX)]),
        ("f32", 4, [json!(0.1), json!(-2.5)]),
        ("f64", 8, [json!(0.1), json!(f64::MAX)]),
    ] {
        for value in values {
            assert_eq!(
                round_trip(scalar(name), size, value.clone()),
                Ok(value),
                "{name}"
            );
        }
    }
}

#[test]
fn test_integers_out_of_range_are_refused() {
    for (name, size, value) in [
        ("i8", 1, json!(128)),
        ("u8", 1, json!(-1)),
        ("u32", 4, json!(1_u64 << 32)),
        ("i64", 8, json!(u64::MAX)),
        ("u64", 8, json!(-1)),
        ("u64", 8, json!(1.0)),
    ] {
        assert!(round_trip(scalar(name), size, value).is_err(), "{name}");
    }
}

#[test]
fn test_nested_values_round_trip() {
    let points = json!([{ "x": 1.5 }, { "x": -2.0 }]);
    assert_eq!(
        round_trip(array(point(), 2), 16, points.clone()),
        Ok(points)
    );
    let matrix = Type::Tensor {
        element: "f64".into(),
        shape: vec![2, 3],
    };
    let rows = json!([[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
    assert_eq!(round_trip(matrix.clone(), 48, rows.clone()), Ok(rows));
    let error = round_trip(matrix, 48, json!([[1, 2, 3], [4, 5]])).expect_err("a short row");
    assert!(error.contains("`x.1` takes a list of 3"), "{error}");
    let grid = Type::Tensor {
        element: "i16".into(),
        shape: vec![2, 1, 2],
    };
    let cells = json!([[[1, -2]], [[300, -32768]]]);
    assert_eq!(round_trip(grid.clone(), 8, cells.clone()), Ok(cells));
    let large = json!([[[1, 2]], [[3, 32768]]]);
    assert!(round_trip(grid, 8, large).is_err(), "too large for an i16");
    let error = round_trip(point(), 8, json!({})).expect_err("a missing field");
    assert!(error.contains("missing field `x.x`"), "{error}");
}

#[test]
fn test_bad_layouts_do_not_fit() {
    assert!(fits(&[field(0, scalar("f64"))], 8));
    let empty = class(0, Vec::new());
    let no_members = Type::Enum {
        size: 1,
        members: Vec::new(),
    };
    for (offset, ty) in [
        (1, scalar("f64")),
        (u32::MAX, scalar("f64")),
        (0, scalar("f16")),
        (0, array(scalar("u8"), 9)),
        (0, array(scalar("f64"), u32::MAX)),
        (0, array(empty, u32::MAX)),
        (0, no_members),
        (0, class(4, vec![field(4, scalar("f32"))])),
    ] {
        assert!(!fits(&[field(offset, ty.clone())], 8), "{ty:?}");
    }
}

#[test]
fn test_checks_cover_nested_fields() {
    let phase = Type::Enum {
        size: 2,
        members: vec![("A".into(), 1), ("B".into(), 300)],
    };
    let fields = [field(0, array(Type::Bool, 2)), field(2, phase)];
    let checks = Check::all(&fields);
    let accepts = |bytes: [u8; 4]| checks.iter().all(|check| check.accepts(&bytes));
    assert!(accepts([0, 1, 1, 0]) && accepts([1, 0, 44, 1]));
    assert!(!accepts([0, 2, 1, 0]) && !accepts([0, 1, 0, 0]) && !accepts([0, 1, 44, 0]));
}

#[test]
fn test_untrusted_manifest_types_and_limits() {
    // Zero-dimension and empty-shape tensors must be rejected.
    assert!(!fits(
        &[field(
            0,
            Type::Tensor {
                element: "f64".into(),
                shape: vec![0, 3],
            }
        )],
        64
    ));
    assert!(!fits(
        &[field(
            0,
            Type::Tensor {
                element: "f64".into(),
                shape: vec![],
            }
        )],
        64
    ));
    // Enum discriminant exceeding byte width must be rejected.
    assert!(!fits(
        &[field(
            0,
            Type::Enum {
                size: 1,
                members: vec![("TooBig".into(), 256)],
            }
        )],
        8
    ));
    // Array exceeding leaf budget must be rejected.
    assert!(!fits(&[field(0, array(scalar("u8"), 10_000))], 10_000));
    // f32 overflow to infinity must be rejected when encoding params.
    assert!(round_trip(scalar("f32"), 4, json!(1e40)).is_err());
    // Nested struct schema requires all fields.
    let params = [field(0, point())];
    let schema = schema(&[(&params, vec![0; 8])])
        .expect("fits")
        .expect("a schema");
    let schema: Value = serde_json::from_str(schema.get()).expect("JSON");
    assert_eq!(schema["properties"]["x"]["required"], json!(["x"]));
    // Recursive `format_value` formats NaN inside structs/arrays without turning into JSON `null`.
    let nan_bytes = f32::NAN.to_le_bytes();
    let mut struct_bytes = [0u8; 8];
    struct_bytes[4..8].copy_from_slice(&nan_bytes);
    let formatted = super::value::format_value(&point(), &struct_bytes);
    assert!(formatted.contains("NaN"), "{formatted}");
}

/// Each rule that metor has for systems, and where it says one is broken.
#[cfg(feature = "lang")]
#[test]
fn test_bad_systems_are_refused() {
    let refusal = |source: &str| {
        let mut compiler = metor_lang::Compiler::default();
        compiler.set_file("metor.fsw", include_str!("fsw.py"));
        compiler.set_file("test", source);
        let module = compiler.compile("test");
        let module = module.unwrap_or_else(|errors| panic!("{source}\n{errors:?}"));
        super::system::systems(module.manifest).map_err(|refusal| refusal.to_string())
    };
    let head = "from typing import Literal\nfrom metor.fsw import Frame, Input, Output, State, system\n\
        class In(Frame):\n    n: i32\nclass S(State):\n    n: i32 = 0\n\
        class Needy(State):\n    n: i32\n    def __init__(self, x: i32) -> None:\n        self.n = x\n\
        class Log(Frame):\n    n: i32\n\
        class Of[T](Frame):\n    n: T\n\
        class Sized(Frame):\n    n: usize\nclass Maybe(Frame):\n    n: i32 | None\n\
        class Bare(State):\n    n: i32\n\
        class Holds:\n    s: str\n    def __init__(self, s: str) -> None:\n        self.s = s\n\
        class Texts(Frame):\n    all: Array[str, Literal[2]]\n";
    let line = head.lines().count() + 2;
    for (params, returns, column, want) in [
        ("x: f64", "None", 7, "follow a `*`"),
        (
            "a: Timestamp, b: Timestamp",
            "None",
            21,
            "takes the time once",
        ),
        ("a: mut[S], b: mut[S]", "None", 18, "has one state"),
        ("*, a: mut[S]", "None", 10, "before the `*`"),
        ("a: Output[In]", "None", 7, "is a `mut[Output[..]]`"),
        ("*, a: mut[Output[In]]", "None", 10, "come before the `*`"),
        ("log: mut[Output[In]]", "None", 7, "adds a port named `log`"),
        (
            "status: mut[Output[In]]",
            "None",
            7,
            "adds a port named `status`",
        ),
        ("a: mut[Output[In]]", "In", 5, "returns nothing"),
        ("", "i32", 5, "returns a `Frame`"),
        ("", "tuple[In, In]", 5, "take `mut[Output[..]]`"),
        ("", "Log", 5, "a frame named `Log`"),
        ("", "Of[i32]", 5, "`Of` is generic"),
        ("", "Sized", 5, "`Sized.n`: `usize` has no fixed size"),
        (
            "*, a: Maybe",
            "None",
            10,
            "`Maybe.n`: only an input can be optional",
        ),
        ("a: mut[Bare]", "None", 7, "or a default for each field"),
        ("*, a: Log", "None", 10, "a frame named `Log`"),
        ("*, a: Input[In]", "None", 10, "is a `mut[Input[..]]`"),
        ("*, a: mut[In]", "None", 10, "inputs are read-only"),
        ("*, a: mut[Vec3]", "None", 10, "parameters are read-only"),
        (
            "*, a: f64 | None",
            "None",
            10,
            "only an input can be optional",
        ),
        ("*, a: usize", "None", 10, "no fixed size"),
        ("*, a: Slice[u8]", "None", 10, "of this type yet"),
        (
            "*, a: Array[str, Literal[2]]",
            "None",
            10,
            "of this type yet",
        ),
        ("*, a: Holds", "None", 10, "of this type yet"),
        (
            "",
            "Texts",
            5,
            "`Texts.all`: a parameter or a frame's field",
        ),
        (
            "a: mut[Needy], *, x: f64",
            "None",
            25,
            "already has a parameter `x`",
        ),
    ] {
        let source = format!(
            "{head}@system\ndef f({params}) -> {returns}:\n    raise_()\ndef raise_() -> None:\n    pass\n"
        );
        let source = match returns {
            "None" => source.replace("raise_()\ndef", "pass\ndef"),
            _ => source.replace("raise_()\ndef", "return f(PASSED)\ndef"),
        };
        let names = params.split(", ").filter_map(|param| param.split_once(':'));
        let names: Vec<_> = names.map(|(name, _)| name).collect();
        let source = source.replace("PASSED", &names.join(", "));
        let error = refusal(&source).expect_err(params);
        let place = format!("test.py:{line}:{column}: ");
        assert!(
            error.starts_with(&place) && error.contains(want),
            "{params}: {error}"
        );
    }
    let many = |n: usize| {
        let outputs: Vec<_> = (0..n).map(|i| format!("o{i}: mut[Output[In]]")).collect();
        let outputs = outputs.join(", ");
        refusal(&format!(
            "{head}@system\ndef f({outputs}) -> None:\n    pass\n"
        ))
    };
    assert_eq!(
        many(16).expect("the most there can be")[0].outputs.len(),
        16
    );
    assert!(many(17).expect_err("one more").contains("at most 16"));
    // Every kind of argument, in any order that Python allows.
    let all = "now: Timestamp, a: mut[Output[In]], s: mut[Needy], *, x_: f64, i: In | None, \
        q: mut[Input[In]], y: Vec3 = vec3(1.0, 2.0, 3.0)";
    let all = refusal(&format!("{head}@system\ndef f({all}) -> None:\n    pass\n"));
    let all = &all.expect("a system")[0];
    let state = all.state.as_ref().expect("a state");
    assert_eq!((all.args.len(), all.inputs.len()), (7, 2));
    assert_eq!((all.params.fields.len(), state.params.fields.len()), (2, 1));
    // Functions that metor does not know are left alone.
    let other = "task = export(\"task\")\n@task\ndef f(x: f64) -> f64:\n    return x\n@export\ndef g() -> None:\n    pass\n";
    assert!(refusal(other).expect("no systems").is_empty());
}
