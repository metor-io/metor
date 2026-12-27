/// Computes row-major strides for `shape` using saturating arithmetic so it never panics on
/// overflowing dimensions. For all valid in-memory shapes, this is exact.
pub fn calculate_strides(shape: &[usize]) -> smallvec::SmallVec<[usize; 4]> {
    let mut strides: smallvec::SmallVec<[usize; 4]> = shape
        .iter()
        .rev()
        .scan(1usize, |acc, &x| {
            let res = *acc;
            *acc = acc.saturating_mul(x);
            Some(res)
        })
        .collect();
    strides.reverse();
    strides
}

/// Computes row-major strides for `shape`, returning `None` if any stride or total element count
/// overflows `usize`.
pub fn checked_calculate_strides(shape: &[usize]) -> Option<smallvec::SmallVec<[usize; 4]>> {
    let mut strides = smallvec::SmallVec::<[usize; 4]>::with_capacity(shape.len());
    let mut acc = 1usize;
    for &x in shape.iter().rev() {
        strides.push(acc);
        acc = acc.checked_mul(x)?;
    }
    strides.reverse();
    Some(strides)
}
