//! Values in a guest's memory: checks, and parameters to and from JSON.

use metor_lang::manifest::{Field, FieldType};
use serde_json::value::RawValue;
use serde_json::{Map, Number, Value, json};

use crate::coordinator::{ParamError, Params};
use crate::wasm::WasmError;

/// Maximum expanded leaves/elements permitted in a manifest type definition to
/// prevent untrusted manifests from triggering OOM or quadratic expansion.
const MAX_LEAVES: usize = 4096;

/// Bytes `ty` takes, once [`fits`] has accepted it.
pub(super) fn byte_len(ty: &FieldType) -> u32 {
    checked_len(ty).unwrap_or(0)
}

/// Bytes `ty` takes, or `None` if it is malformed.
fn checked_len(ty: &FieldType) -> Option<u32> {
    let mut budget = MAX_LEAVES;
    checked_len_budget(ty, &mut budget)
}

fn checked_len_budget(ty: &FieldType, budget: &mut usize) -> Option<u32> {
    if *budget == 0 {
        return None;
    }
    match ty {
        FieldType::Bool => {
            *budget -= 1;
            Some(1)
        }
        FieldType::Scalar(name) => {
            *budget -= 1;
            scalar_len(name)
        }
        FieldType::Text { len } => {
            *budget -= 1;
            (*len > 0).then_some(*len)
        }
        FieldType::Tensor { element, shape } => {
            *budget -= 1;
            if shape.is_empty() || shape.iter().any(|&n| n == 0) {
                return None;
            }
            shape
                .iter()
                .try_fold(scalar_len(element)?, |len, n| len.checked_mul(*n))
        }
        FieldType::Array { element, len } => {
            // Elements without bytes would make the length unbounded.
            let mut elem_budget = *budget;
            let elem_len = checked_len_budget(element, &mut elem_budget).filter(|len| *len > 0)?;
            let elem_cost = (*budget - elem_budget).max(1);
            let total_cost = usize::try_from(*len)
                .ok()
                .and_then(|n| n.checked_mul(elem_cost))?;
            *budget = budget.checked_sub(total_cost.max(1))?;
            elem_len.checked_mul(*len)
        }
        FieldType::Enum { size, members } => {
            *budget -= 1;
            if !matches!(size, 1 | 2 | 4 | 8) || members.is_empty() {
                return None;
            }
            let max = if *size == 8 {
                u64::MAX
            } else {
                (1_u64 << (*size * 8)) - 1
            };
            members
                .iter()
                .all(|(_, value)| *value <= max)
                .then_some(*size)
        }
        FieldType::Struct { size, fields } => {
            *budget -= 1;
            fits_budget(fields, *size, budget).then_some(*size)
        }
    }
}

fn scalar_len(name: &str) -> Option<u32> {
    match name {
        "i8" | "u8" => Some(1),
        "i16" | "u16" => Some(2),
        "i32" | "u32" | "usize" | "f32" => Some(4),
        "i64" | "u64" | "f64" | "Timestamp" => Some(8),
        _ => None,
    }
}

/// Returns `true` if every field is well formed and within `size` bytes.
pub(super) fn fits(fields: &[Field], size: u32) -> bool {
    let mut budget = MAX_LEAVES;
    fits_budget(fields, size, &mut budget)
}

fn fits_budget(fields: &[Field], size: u32, budget: &mut usize) -> bool {
    fields
        .iter()
        .all(|field| fits_at_budget(&field.ty, field.offset, size, budget))
}

/// Returns `true` if a well formed `ty` at `at` ends within `size` bytes.
pub(super) fn fits_at(ty: &FieldType, at: u32, size: u32) -> bool {
    let mut budget = MAX_LEAVES;
    fits_at_budget(ty, at, size, &mut budget)
}

fn fits_at_budget(ty: &FieldType, at: u32, size: u32, budget: &mut usize) -> bool {
    let end = checked_len_budget(ty, budget).and_then(|len| at.checked_add(len));
    end.is_some_and(|end| end <= size)
}

/// An enum or `bool` in a frame, which must hold one of `values`.
///
/// The compiler relies on this, so the host checks every sample.
pub(super) struct Check {
    at: usize,
    len: usize,
    values: Vec<u64>,
}

impl Check {
    /// Lists the checks a frame with `fields` needs.
    pub(super) fn all(fields: &[Field]) -> Vec<Check> {
        let mut checks = Vec::new();
        struct_checks(fields, 0, &mut checks);
        checks
    }

    pub(super) fn accepts(&self, bytes: &[u8]) -> bool {
        bytes
            .get(self.at..self.at + self.len)
            .is_some_and(|bytes| self.values.contains(&unsigned(bytes)))
    }
}

fn struct_checks(fields: &[Field], base: u32, checks: &mut Vec<Check>) {
    for field in fields {
        type_checks(&field.ty, base + field.offset, checks);
    }
}

fn type_checks(ty: &FieldType, at: u32, checks: &mut Vec<Check>) {
    let values = match ty {
        // What is not text ends it where the system reads it.
        FieldType::Scalar(_) | FieldType::Tensor { .. } | FieldType::Text { .. } => return,
        FieldType::Array { element, len } => {
            for i in 0..*len {
                type_checks(element, at + i * byte_len(element), checks);
            }
            return;
        }
        FieldType::Struct { fields, .. } => return struct_checks(fields, at, checks),
        FieldType::Bool => vec![0, 1],
        FieldType::Enum { members, .. } => members.iter().map(|(_, value)| *value).collect(),
    };
    checks.push(Check {
        at: at as usize,
        len: byte_len(ty) as usize,
        values,
    });
}

fn unsigned(bytes: &[u8]) -> u64 {
    let bytes = bytes.iter().rev();
    bytes.fold(0, |value, byte| (value << 8) | u64::from(*byte))
}

/// Builds the JSON Schema of `params`, whose defaults are in `defaults`.
///
/// Returns `None` if there are no parameters.
pub(super) fn schema(
    params: &[Field],
    defaults: &[u8],
) -> Result<Option<Box<RawValue>>, WasmError> {
    let size = u32::try_from(defaults.len()).unwrap_or(u32::MAX);
    if !fits(params, size) {
        return Err(WasmError::Manifest(
            "the parameters have a bad layout".into(),
        ));
    }
    if params.is_empty() {
        return Ok(None);
    }
    let mut schema = object_schema(params, false);
    for param in params.iter().filter(|param| !param.required) {
        let at = param.offset as usize;
        let default = decode(&param.ty, &defaults[at..at + byte_len(&param.ty) as usize]);
        if !contains_null(&default) {
            schema["properties"][&param.name]["default"] = default;
        }
    }
    serde_json::value::to_raw_value(&schema)
        .map(Some)
        .map_err(|e| WasmError::Manifest(e.to_string()))
}

fn contains_null(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.iter().any(contains_null),
        Value::Object(map) => map.values().any(contains_null),
        _ => false,
    }
}

fn object_schema(fields: &[Field], all_required: bool) -> Value {
    let properties: Map<String, Value> = fields
        .iter()
        .map(|field| (field.name.clone(), type_schema(&field.ty)))
        .collect();
    let required: Vec<&str> = fields
        .iter()
        .filter(|field| all_required || field.required)
        .map(|field| field.name.as_str())
        .collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn type_schema(ty: &FieldType) -> Value {
    match ty {
        FieldType::Bool => json!({ "type": "boolean" }),
        FieldType::Scalar(name) => match int_range(name) {
            Some((min, max)) => json!({ "type": "integer", "minimum": min, "maximum": max }),
            None => json!({ "type": "number" }),
        },
        FieldType::Text { len } => json!({ "type": "string", "maxLength": len - 1 }),
        FieldType::Tensor { element, shape } => {
            let scalar = type_schema(&FieldType::Scalar(element.clone()));
            shape
                .iter()
                .rev()
                .fold(scalar, |items, len| array_schema(items, *len))
        }
        FieldType::Array { element, len } => array_schema(type_schema(element), *len),
        FieldType::Enum { members, .. } => {
            let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
            json!({ "type": "string", "enum": names })
        }
        FieldType::Struct { fields, .. } => object_schema(fields, true),
    }
}

fn array_schema(items: Value, len: u32) -> Value {
    json!({ "type": "array", "items": items, "minItems": len, "maxItems": len })
}

/// The values of integer `name`, or `None` if it is a float.
fn int_range(name: &str) -> Option<(i64, u64)> {
    Some(match name {
        "i8" => (i8::MIN.into(), i8::MAX as u64),
        "u8" => (0, u8::MAX.into()),
        "i16" => (i16::MIN.into(), i16::MAX as u64),
        "u16" => (0, u16::MAX.into()),
        "i32" => (i32::MIN.into(), i32::MAX as u64),
        "u32" | "usize" => (0, u32::MAX.into()),
        "i64" | "Timestamp" => (i64::MIN, i64::MAX as u64),
        "u64" => (0, u64::MAX),
        _ => return None,
    })
}

/// Reads the value of type `ty` that fills `bytes`.
fn decode(ty: &FieldType, bytes: &[u8]) -> Value {
    match ty {
        FieldType::Bool => Value::Bool(bytes != [0]),
        FieldType::Scalar(name) => decode_scalar(name, bytes),
        FieldType::Text { .. } => text(bytes).into(),
        FieldType::Tensor { element, shape } => decode_tensor(element, shape, bytes),
        FieldType::Array { element, .. } => bytes
            .chunks_exact(byte_len(element) as usize)
            .map(|bytes| decode(element, bytes))
            .collect(),
        FieldType::Enum { members, .. } => {
            let value = unsigned(bytes);
            let member = members.iter().find(|(_, member)| *member == value);
            member.map_or(Value::Null, |(name, _)| name.as_str().into())
        }
        FieldType::Struct { fields, .. } => {
            let fields = fields.iter().map(|field| {
                let at = field.offset as usize;
                let bytes = &bytes[at..at + byte_len(&field.ty) as usize];
                (field.name.clone(), decode(&field.ty, bytes))
            });
            Value::Object(fields.collect())
        }
    }
}

/// The text that a system reads from `bytes`: up to the first NUL, or the
/// first byte that is not UTF-8.
fn text(bytes: &[u8]) -> &str {
    let bytes = bytes.split(|byte| *byte == 0).next().unwrap_or_default();
    match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or_default(),
    }
}

fn decode_scalar(name: &str, bytes: &[u8]) -> Value {
    let bits = unsigned(bytes);
    let unused = 64 - 8 * bytes.len() as u32;
    match name {
        "f64" => f64::from_bits(bits).into(),
        // Goes through text, so that `0.1` does not become `0.10000000149`.
        "f32" => f32::from_bits(bits as u32)
            .to_string()
            .parse::<f64>()
            .map_or(Value::Null, Value::from),
        "u8" | "u16" | "u32" | "usize" | "u64" => bits.into(),
        _ => ((bits << unused).cast_signed() >> unused).into(),
    }
}

fn decode_tensor(element: &str, shape: &[u32], bytes: &[u8]) -> Value {
    match shape {
        [] => decode_scalar(element, bytes),
        [len, rest @ ..] => bytes
            .chunks_exact((bytes.len() / (*len).max(1) as usize).max(1))
            .map(|bytes| decode_tensor(element, rest, bytes))
            .collect(),
    }
}

/// Formats the value of type `ty` at the start of `bytes`, matching `{:?}`.
pub(super) fn format_value(ty: &FieldType, bytes: &[u8]) -> String {
    let bytes = &bytes[..byte_len(ty) as usize];
    match ty {
        // JSON has no infinities or NaN.
        FieldType::Scalar(name) if name == "f64" => {
            format!("{:?}", f64::from_bits(unsigned(bytes)))
        }
        FieldType::Scalar(name) if name == "f32" => {
            format!("{:?}", f32::from_bits(unsigned(bytes) as u32))
        }
        FieldType::Text { .. } => text(bytes).into(),
        FieldType::Tensor { element, shape } => tensor_text(element, shape, bytes),
        FieldType::Array { element, .. } => {
            let stride = byte_len(element) as usize;
            let items: Vec<String> = bytes
                .chunks_exact(stride)
                .map(|chunk| format_value(element, chunk))
                .collect();
            format!("[{}]", items.join(", "))
        }
        FieldType::Struct { fields, .. } => {
            let parts: Vec<String> = fields
                .iter()
                .map(|field| {
                    let at = field.offset as usize;
                    let end = at + byte_len(&field.ty) as usize;
                    format!(
                        "{}: {}",
                        field.name,
                        format_value(&field.ty, &bytes[at..end])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
        FieldType::Enum { .. } => match decode(ty, bytes) {
            Value::String(name) => name,
            _ => unsigned(bytes).to_string(),
        },
        _ => decode(ty, bytes).to_string(),
    }
}

fn tensor_text(element: &str, shape: &[u32], bytes: &[u8]) -> String {
    let [len, rest @ ..] = shape else {
        return format_value(&FieldType::Scalar(element.into()), bytes);
    };
    let stride = (bytes.len() / (*len).max(1) as usize).max(1);
    let items: Vec<String> = bytes
        .chunks_exact(stride)
        .map(|bytes| tensor_text(element, rest, bytes))
        .collect();
    format!("[{}]", items.join(", "))
}

/// Writes `given` over the defaults in `bytes`.
///
/// Treats JSON `null` as an empty object, as [`Params::decode`] does.
pub(super) fn encode_params(
    params: &[Field],
    given: Params<'_>,
    bytes: &mut [u8],
) -> Result<(), ParamError> {
    let empty = Map::new();
    let given = match given.0 {
        Value::Null => &empty,
        Value::Object(given) => given,
        other => return Err(expected("", "an object", other)),
    };
    encode_fields(params, given, "", bytes)
}

fn encode_fields(
    fields: &[Field],
    given: &Map<String, Value>,
    path: &str,
    bytes: &mut [u8],
) -> Result<(), ParamError> {
    let join = |name: &str| {
        if path.is_empty() {
            name.to_string()
        } else {
            format!("{path}.{name}")
        }
    };
    if let Some(name) = given
        .keys()
        .find(|name| fields.iter().all(|f| f.name != **name))
    {
        return Err(ParamError::UnknownKey(join(name)));
    }
    for field in fields {
        let path = join(&field.name);
        let at = field.offset as usize;
        match given.get(&field.name) {
            Some(value) => {
                let end = at + byte_len(&field.ty) as usize;
                encode(&field.ty, value, &path, &mut bytes[at..end])?;
            }
            None if field.required => {
                return Err(ParamError::Decode(format!("missing field `{path}`")));
            }
            None => {}
        }
    }
    Ok(())
}

fn encode(ty: &FieldType, value: &Value, path: &str, bytes: &mut [u8]) -> Result<(), ParamError> {
    match ty {
        FieldType::Bool => {
            let value = value
                .as_bool()
                .ok_or_else(|| expected(path, "a boolean", value))?;
            bytes[0] = value.into();
        }
        FieldType::Scalar(name) => encode_scalar(name, value, path, bytes)?,
        FieldType::Text { len } => {
            let most = *len as usize - 1;
            let text = value.as_str();
            let text = text.filter(|text| text.len() <= most && !text.contains('\0'));
            let text = text.ok_or_else(|| {
                let what = format!("text of at most {most} bytes");
                expected(path, &what, value)
            })?;
            bytes.fill(0);
            bytes[..text.len()].copy_from_slice(text.as_bytes());
        }
        FieldType::Tensor { element, shape } => encode_tensor(element, shape, value, path, bytes)?,
        FieldType::Array { element, len } => {
            for (i, (value, bytes)) in items(value, *len, path, bytes)?.enumerate() {
                encode(element, value, &format!("{path}.{i}"), bytes)?;
            }
        }
        FieldType::Enum { members, .. } => {
            let member = members.iter().find(|(name, _)| value == name.as_str());
            let (_, member) = member.ok_or_else(|| {
                let names: Vec<&str> = members.iter().map(|(name, _)| name.as_str()).collect();
                expected(path, &format!("one of {}", names.join(", ")), value)
            })?;
            write_low(*member, bytes);
        }
        FieldType::Struct { fields, .. } => {
            let given = value
                .as_object()
                .ok_or_else(|| expected(path, "an object", value))?;
            // Nothing says what a missing field would default to.
            if let Some(field) = fields.iter().find(|f| !given.contains_key(&f.name)) {
                let message = format!("missing field `{path}.{}`", field.name);
                return Err(ParamError::Decode(message));
            }
            encode_fields(fields, given, path, bytes)?;
        }
    }
    Ok(())
}

fn encode_tensor(
    element: &str,
    shape: &[u32],
    value: &Value,
    path: &str,
    bytes: &mut [u8],
) -> Result<(), ParamError> {
    let [len, rest @ ..] = shape else {
        return encode_scalar(element, value, path, bytes);
    };
    for (i, (value, bytes)) in items(value, *len, path, bytes)?.enumerate() {
        encode_tensor(element, rest, value, &format!("{path}.{i}"), bytes)?;
    }
    Ok(())
}

/// Pairs each of the `len` items of `value` with its part of `bytes`.
fn items<'a>(
    value: &'a Value,
    len: u32,
    path: &str,
    bytes: &'a mut [u8],
) -> Result<impl Iterator<Item = (&'a Value, &'a mut [u8])>, ParamError> {
    let items = value.as_array().filter(|items| items.len() == len as usize);
    let items = items.ok_or_else(|| expected(path, &format!("a list of {len}"), value))?;
    let stride = (bytes.len() / items.len().max(1)).max(1);
    Ok(items.iter().zip(bytes.chunks_exact_mut(stride)))
}

fn encode_scalar(
    name: &str,
    value: &Value,
    path: &str,
    bytes: &mut [u8],
) -> Result<(), ParamError> {
    let Some((min, max)) = int_range(name) else {
        let value = value
            .as_f64()
            .ok_or_else(|| expected(path, "a number", value))?;
        if !value.is_finite() {
            return Err(ParamError::Decode(format!(
                "`{path}` must be a finite number"
            )));
        }
        match name {
            "f32" => {
                let narrowed = value as f32;
                if !narrowed.is_finite() {
                    return Err(ParamError::Decode(format!(
                        "`{path}` is out of range for `f32`"
                    )));
                }
                bytes.copy_from_slice(&narrowed.to_le_bytes());
            }
            _ => bytes.copy_from_slice(&value.to_le_bytes()),
        }
        return Ok(());
    };
    let int = value.as_number().and_then(Number::as_i128);
    let int = int
        .filter(|int| (i128::from(min)..=i128::from(max)).contains(int))
        .ok_or_else(|| expected(path, &format!("an integer from {min} to {max}"), value))?;
    write_low(int as u64, bytes);
    Ok(())
}

fn write_low(value: u64, bytes: &mut [u8]) {
    let len = bytes.len();
    bytes.copy_from_slice(&value.to_le_bytes()[..len]);
}

fn expected(path: &str, what: &str, found: &Value) -> ParamError {
    let path = if path.is_empty() { "params" } else { path };
    ParamError::Decode(format!("`{path}` takes {what}, not {found}"))
}
