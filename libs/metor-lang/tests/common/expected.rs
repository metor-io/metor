//! What WASM did, for the others to match.

use wasmi::Val;

/// What WASM did, to compare with.
pub struct Expected<'a> {
    pub args: &'a [Val],
    pub result: Result<Option<Val>, String>,
    /// The parts of its memory that must match.
    pub memory: Vec<Part<'a>>,
}

/// Part of WASM's memory after two calls. Where they differ, the program does
/// not decide what is there.
pub struct Part<'a> {
    pub at: usize,
    pub first: &'a [u8],
    pub second: &'a [u8],
}

/// A value as a register holds it. A WASM address becomes one of ours.
pub fn bits(value: &Val, base: u64, ty: &str) -> u64 {
    match value {
        Val::I32(0) => 0,
        Val::I32(x) if ty == "ptr" => base + u64::from(x.cast_unsigned()),
        Val::I32(x) => u64::from(x.cast_unsigned()),
        Val::I64(x) => x.cast_unsigned(),
        Val::F32(x) => u64::from(x.to_bits()),
        Val::F64(x) => x.to_bits(),
        value => panic!("{value:?} is not passed"),
    }
}

/// Whether 8 bytes are floats that match to within rounding.
pub fn near(ours: &[u8], theirs: &[u8]) -> bool {
    let (Ok(a), Ok(b)) = (ours.try_into(), theirs.try_into()) else {
        return false;
    };
    let (a, b) = (f64::from_le_bytes(a), f64::from_le_bytes(b));
    (a - b).abs() <= 1e-11 * b.abs().max(1.0)
}

/// Whether 8 bytes match, given that NaNs differ and so do addresses.
pub fn same_word(ours: &[u8], theirs: &[u8], base: u64) -> bool {
    if ours == theirs {
        return true;
    }
    let (Ok(a), Ok(b)) = (ours.try_into(), theirs.try_into()) else {
        return false;
    };
    let (a, b) = (u64::from_le_bytes(a), u64::from_le_bytes(b));
    let halves = [(a as u32, b as u32), ((a >> 32) as u32, (b >> 32) as u32)];
    let nan = |x| f32::from_bits(x).is_nan();
    a == base + (b & 0xffff_ffff)
        || f64::from_bits(a).is_nan() && f64::from_bits(b).is_nan()
        || halves.iter().all(|(a, b)| a == b || nan(*a) && nan(*b))
}
