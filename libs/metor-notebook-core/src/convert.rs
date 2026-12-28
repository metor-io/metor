//! Moves results between arrow, as SQL returns them, and the memory metor-lang reads.

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, FixedSizeListArray, Float32Array, Float64Array,
    RecordBatch, UInt64Array, make_array,
};
use arrow::buffer::Buffer;
use arrow::compute::{
    CastOptions, SortColumn, cast, cast_with_options, concat_batches, lexsort_to_indices, take,
};
use arrow::datatypes::{
    DataType, Field, Float32Type, Float64Type, Int64Type, Schema, SchemaRef, TimeUnit,
};
use metor_lang::manifest::{self, FieldType};
use metor_proto::types::Timestamp;

use crate::sql::Rows;

fn time_type() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, None)
}

/// The arrow type of the metor-lang number `name`.
fn number(name: &str) -> Option<DataType> {
    Some(match name {
        "Timestamp" => time_type(),
        "i8" => DataType::Int8,
        "i16" => DataType::Int16,
        "i32" => DataType::Int32,
        "i64" => DataType::Int64,
        "u8" => DataType::UInt8,
        "u16" => DataType::UInt16,
        "u32" => DataType::UInt32,
        "u64" => DataType::UInt64,
        "f32" => DataType::Float32,
        "f64" => DataType::Float64,
        _ => return None,
    })
}

/// How metor-lang writes one element of a column. The error says why it can't.
pub fn annotation(ty: &DataType) -> Result<String, String> {
    Ok(match ty {
        DataType::Timestamp(..) => "Timestamp".into(),
        DataType::Boolean => "bool".into(),
        DataType::FixedSizeList(element, len) => match element.data_type() {
            DataType::Float32 => format!("Tensor[f32, Literal[{len}]]"),
            DataType::Float64 => format!("Tensor[f64, Literal[{len}]]"),
            other => return Err(format!("lists of {other} can't be used in Python yet")),
        },
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => {
            return Err("text can't be used in Python yet".into());
        }
        ty => [
            "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "f32", "f64",
        ]
        .into_iter()
        .find(|name| number(name).as_ref() == Some(ty))
        .ok_or_else(|| format!("{ty} can't be used in Python yet"))?
        .into(),
    })
}

/// The column that says when: `time`, or else the first timestamp.
pub fn time_column(schema: &Schema) -> Option<usize> {
    let is_time = |ix: &usize| matches!(schema.field(*ix).data_type(), DataType::Timestamp(..));
    let named = schema.index_of("time").ok().filter(is_time);
    named.or_else(|| (0..schema.fields().len()).find(is_time))
}

/// One value of a type that is numbers all the way: what a number is, and how many there are.
fn flat(ty: &FieldType) -> Option<(DataType, usize)> {
    match ty {
        FieldType::Scalar(name) => Some((number(name)?, 1)),
        FieldType::Bool => Some((DataType::Boolean, 1)),
        FieldType::Tensor { element, shape } => {
            let len = shape.iter().map(|n| *n as usize).product();
            Some((number(element)?, len))
        }
        FieldType::Array { element, len } => match &**element {
            FieldType::Scalar(name) => Some((number(name)?, *len as usize)),
            _ => None,
        },
        FieldType::Enum { size, .. } => {
            let ty = match size {
                1 => DataType::UInt8,
                2 => DataType::UInt16,
                4 => DataType::UInt32,
                8 => DataType::UInt64,
                _ => return None,
            };
            Some((ty, 1))
        }
        FieldType::Struct { .. } | FieldType::Slice(_) => None,
    }
}

fn is_list(ty: &FieldType) -> bool {
    matches!(ty, FieldType::Tensor { .. } | FieldType::Array { .. })
}

/// Bytes of one value of `ty`, if it is numbers.
pub fn width(ty: &FieldType) -> Option<usize> {
    let (number, len) = flat(ty)?;
    Some(number.primitive_width().unwrap_or(1) * len)
}

/// Whether a column of `from` can fill a field of `to`. The error says why not.
pub fn fits(from: &DataType, to: &FieldType) -> Result<(), String> {
    let Some((number, len)) = flat(to) else {
        return Err("only numbers, and lists of them, can be filled from a result yet".into());
    };
    let (from, count) = match from {
        DataType::FixedSizeList(element, count) => (element.data_type(), Some(*count as usize)),
        other => (other, None),
    };
    let wanted = is_list(to).then_some(len);
    if count != wanted {
        let say = |count: Option<usize>| match count {
            Some(count) => format!("{count} numbers"),
            None => "one number".into(),
        };
        return Err(format!("it holds {}, not {}", say(count), say(wanted)));
    }
    let same = match number {
        DataType::Timestamp(..) => matches!(from, DataType::Timestamp(..)),
        DataType::Boolean => *from == DataType::Boolean,
        _ => from.is_numeric(),
    };
    same.then_some(())
        .ok_or_else(|| format!("{from} can't become {number}"))
}

/// The numbers in `column`, as `to` holds them, one row after another. A float that is null
/// becomes NaN, and nothing else can be null.
pub fn to_bytes(column: &dyn Array, to: &FieldType) -> Result<Vec<u8>, String> {
    fits(column.data_type(), to)?;
    let (number, _) = flat(to).ok_or("it is not a number")?;
    if column.null_count() > 0 && is_list(to) {
        return Err("a row has no value".into());
    }
    let values: ArrayRef = match column.as_fixed_size_list_opt() {
        // The values of a slice are only its own.
        Some(list) => list.values().clone(),
        None => column.slice(0, column.len()),
    };
    if let Some(flags) = values.as_boolean_opt() {
        let flags = flags.iter().map(|flag| flag.map(u8::from));
        return flags
            .collect::<Option<_>>()
            .ok_or_else(|| "a row has no value".into());
    }
    let strict = CastOptions {
        safe: false,
        ..CastOptions::default()
    };
    let mut values = cast_with_options(&values, &number, &strict).map_err(|err| err.to_string())?;
    if values.null_count() > 0 {
        values = match number {
            DataType::Float32 => {
                let values = values.as_primitive::<Float32Type>();
                let values = values.iter().map(|v| v.unwrap_or(f32::NAN));
                Arc::new(values.collect::<Float32Array>())
            }
            DataType::Float64 => {
                let values = values.as_primitive::<Float64Type>();
                let values = values.iter().map(|v| v.unwrap_or(f64::NAN));
                Arc::new(values.collect::<Float64Array>())
            }
            _ => return Err("a row has no value".into()),
        };
    }
    if let (FieldType::Enum { members, .. }, Ok(wide)) =
        (to, arrow::compute::cast(&values, &DataType::UInt64))
    {
        let wide = wide.as_primitive::<arrow::datatypes::UInt64Type>();
        let known = |value: &u64| members.iter().any(|(_, member)| member == value);
        if let Some(value) = wide.values().iter().find(|value| !known(value)) {
            return Err(format!("no member is {value}"));
        }
    }
    let data = values.to_data();
    let size = number.primitive_width().ok_or("it is not a number")?;
    let from = data.offset() * size;
    Ok(data.buffers()[0].as_slice()[from..from + data.len() * size].to_vec())
}

/// The metor-lang type of a column, as [`annotation`] writes it.
pub fn field_type(ty: &DataType) -> Result<FieldType, String> {
    let name = annotation(ty)?;
    Ok(match ty {
        DataType::Boolean => FieldType::Bool,
        DataType::FixedSizeList(_, len) => FieldType::Tensor {
            element: name[7..10].into(),
            shape: vec![len.unsigned_abs()],
        },
        _ => FieldType::Scalar(name),
    })
}

/// The column that holds values of `ty`; `None` if a column can't.
pub fn arrow_type(ty: &FieldType) -> Option<DataType> {
    let (number, len) = flat(ty)?;
    Some(match is_list(ty) {
        true => {
            let element = Arc::new(Field::new_list_field(number, false));
            DataType::FixedSizeList(element, i32::try_from(len).ok()?)
        }
        false => number,
    })
}

/// A column of the values in `bytes`; the reverse of [`to_bytes`].
pub fn from_bytes(bytes: &[u8], ty: &FieldType) -> Result<ArrayRef, String> {
    let (number, len) = flat(ty).ok_or("it is not a number")?;
    let values: ArrayRef = match number {
        DataType::Boolean => {
            let flags: Vec<bool> = bytes.iter().map(|byte| *byte != 0).collect();
            Arc::new(BooleanArray::from(flags))
        }
        _ => {
            let size = number.primitive_width().ok_or("it is not a number")?;
            let data = arrow::array::ArrayData::builder(number)
                .len(bytes.len() / size)
                .add_buffer(Buffer::from(bytes));
            make_array(data.build().map_err(|err| err.to_string())?)
        }
    };
    if !is_list(ty) {
        return Ok(values);
    }
    let element = Arc::new(Field::new_list_field(values.data_type().clone(), false));
    let len = i32::try_from(len).map_err(|err| err.to_string())?;
    FixedSizeListArray::try_new(element, len, values, None)
        .map(|list| Arc::new(list) as ArrayRef)
        .map_err(|err| err.to_string())
}

/// The columns a system's output becomes: when each step ran, and the fields that a column can
/// hold.
pub fn output_schema(frame: &manifest::Frame) -> SchemaRef {
    let mut fields = vec![Field::new("time", time_type(), false)];
    for field in output_fields(frame) {
        if let Some(ty) = arrow_type(&field.ty) {
            fields.push(Field::new(&field.name, ty, false));
        }
    }
    Arc::new(Schema::new(fields))
}

/// The fields of [`output_schema`] after the time.
pub fn output_fields(frame: &manifest::Frame) -> impl Iterator<Item = &manifest::Field> {
    // Every frame starts with its timestamp.
    let fields = frame.fields.iter().skip(1);
    fields.filter(|field| field.name != "time" && arrow_type(&field.ty).is_some())
}

/// A result of `columns`, each with as many values.
pub fn rows(schema: SchemaRef, columns: Vec<ArrayRef>, truncated: bool) -> Result<Rows, String> {
    let batch = RecordBatch::try_new(schema, columns).map_err(|err| err.to_string())?;
    let count = batch.num_rows();
    Ok(Rows {
        batches: if count > 0 { vec![batch] } else { Vec::new() },
        count,
        truncated,
    })
}

/// The result ordered by its time column, with rows that have no time left out.
pub fn by_time(rows: &Rows) -> Result<(Vec<Timestamp>, RecordBatch, usize), String> {
    let schema = rows.schema().ok_or("There are no rows to plot.")?;
    let batch = concat_batches(&schema, &rows.batches).map_err(|err| err.to_string())?;
    let time = schema
        .fields()
        .iter()
        .position(|field| matches!(field.data_type(), DataType::Timestamp(..)))
        .ok_or("A plot needs a timestamp column, such as `time`.")?;
    let order = lexsort_to_indices(
        &[SortColumn {
            values: batch.column(time).clone(),
            options: None,
        }],
        None,
    )
    .map_err(|err| err.to_string())?;
    let valid: UInt64Array = order
        .values()
        .iter()
        .filter(|ix| batch.column(time).is_valid(**ix as usize))
        .map(|ix| u64::from(*ix))
        .collect();
    let columns = batch
        .columns()
        .iter()
        .map(|column| take(column, &valid, None))
        .collect::<Result<_, _>>()
        .and_then(|columns| RecordBatch::try_new(schema, columns))
        .map_err(|err| err.to_string())?;
    let micros = cast(
        columns.column(time),
        &DataType::Timestamp(TimeUnit::Microsecond, None),
    )
    .and_then(|times| cast(&times, &DataType::Int64))
    .map_err(|err| err.to_string())?;
    let times = micros
        .as_primitive::<Int64Type>()
        .values()
        .iter()
        .map(|t| Timestamp(*t))
        .collect();
    Ok((times, columns, time))
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{Int64Array, StringArray};

    fn scalar(name: &str) -> FieldType {
        FieldType::Scalar(name.into())
    }

    fn vec3() -> FieldType {
        FieldType::Tensor {
            element: "f64".into(),
            shape: vec![3],
        }
    }

    #[test]
    fn a_column_survives_the_trip() {
        let bytes: Vec<u8> = (0..6).flat_map(|n| f64::from(n).to_le_bytes()).collect();
        let column = from_bytes(&bytes, &vec3()).unwrap();
        assert_eq!(column.len(), 2);
        assert_eq!(to_bytes(&column, &vec3()).unwrap(), bytes);
        assert_eq!(to_bytes(&column.slice(1, 1), &vec3()).unwrap(), bytes[24..]);
        assert_eq!(field_type(column.data_type()), Ok(vec3()));
        let flags = from_bytes(&[1, 0], &FieldType::Bool).unwrap();
        assert_eq!(to_bytes(&flags, &FieldType::Bool).unwrap(), [1, 0]);
    }

    #[test]
    fn numbers_convert_only_when_nothing_is_lost_silently() {
        let numbers = Int64Array::from(vec![Some(300), None]);
        let floats = to_bytes(&numbers, &scalar("f32")).unwrap();
        assert_eq!(floats[..4], 300f32.to_le_bytes());
        assert!(f32::from_le_bytes(floats[4..].try_into().unwrap()).is_nan());
        assert!(to_bytes(&numbers, &scalar("i64")).is_err(), "it has a null");
        assert!(
            to_bytes(&numbers.slice(0, 1), &scalar("u8")).is_err(),
            "300"
        );
        assert!(
            to_bytes(&numbers, &vec3())
                .unwrap_err()
                .contains("one number")
        );
        assert!(to_bytes(&StringArray::from(vec!["a"]), &scalar("f64")).is_err());
        let state = FieldType::Enum {
            size: 1,
            members: vec![("IDLE".into(), 0)],
        };
        assert!(to_bytes(&Int64Array::from(vec![1]), &state).is_err());
        assert_eq!(to_bytes(&Int64Array::from(vec![0]), &state), Ok(vec![0]));
    }
}
