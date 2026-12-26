use metor_lang::manifest::{Field, FieldType};
use serde_json::{Value, json};

use super::value::{Check, encode_params, fits, schema};
use crate::coordinator::Params;

fn scalar(name: &str) -> FieldType {
    FieldType::Scalar(name.into())
}

fn field(offset: u32, ty: FieldType) -> Field {
    Field {
        name: "x".into(),
        offset,
        ty,
        required: false,
    }
}

fn array(element: FieldType, len: u32) -> FieldType {
    FieldType::Array {
        element: Box::new(element),
        len,
    }
}

fn point() -> FieldType {
    FieldType::Struct {
        size: 8,
        fields: vec![field(4, scalar("f32"))],
    }
}

/// Encodes `value` as a field of type `ty`, and reads it back as a default.
fn round_trip(ty: FieldType, size: usize, value: Value) -> Result<Value, String> {
    let params = [field(0, ty)];
    let mut bytes = vec![0; size];
    let given = json!({ "x": value });
    encode_params(&params, Params(&given), &mut bytes).map_err(|e| e.to_string())?;
    let schema = schema(&params, &bytes).expect("fits").expect("a schema");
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
    let matrix = FieldType::Tensor {
        element: "f64".into(),
        shape: vec![2, 3],
    };
    let rows = json!([[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
    assert_eq!(round_trip(matrix.clone(), 48, rows.clone()), Ok(rows));
    let error = round_trip(matrix, 48, json!([[1, 2, 3], [4, 5]])).expect_err("a short row");
    assert!(error.contains("`x.1` takes a list of 3"), "{error}");
    let grid = FieldType::Tensor {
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
    let empty = FieldType::Struct {
        size: 0,
        fields: Vec::new(),
    };
    let no_members = FieldType::Enum {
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
        (
            0,
            FieldType::Struct {
                size: 4,
                fields: vec![field(4, scalar("f32"))],
            },
        ),
    ] {
        assert!(!fits(&[field(offset, ty.clone())], 8), "{ty:?}");
    }
}

#[test]
fn test_checks_cover_nested_fields() {
    let phase = FieldType::Enum {
        size: 2,
        members: vec![("A".into(), 1), ("B".into(), 300)],
    };
    let fields = [field(0, array(FieldType::Bool, 2)), field(2, phase)];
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
            FieldType::Tensor {
                element: "f64".into(),
                shape: vec![0, 3],
            }
        )],
        64
    ));
    assert!(!fits(
        &[field(
            0,
            FieldType::Tensor {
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
            FieldType::Enum {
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
    let schema = schema(&params, &[0; 8]).expect("fits").expect("a schema");
    let schema: Value = serde_json::from_str(schema.get()).expect("JSON");
    assert_eq!(schema["properties"]["x"]["required"], json!(["x"]));
    // Recursive `format_value` formats NaN inside structs/arrays without turning into JSON `null`.
    let nan_bytes = f32::NAN.to_le_bytes();
    let mut struct_bytes = [0u8; 8];
    struct_bytes[4..8].copy_from_slice(&nan_bytes);
    let formatted = super::value::format_value(&point(), &struct_bytes);
    assert!(formatted.contains("NaN"), "{formatted}");
}
