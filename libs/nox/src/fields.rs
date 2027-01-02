//! Element and numeric field traits for array math.
use core::ops::{Add, Div, Mul, Neg, Sub};

use faer::{Accum, MatMut, MatRef, Par, linalg::matmul::matmul};

pub trait Elem: Copy + Default + 'static {}

impl<T> Elem for T where T: Copy + Default + 'static {}

/// Marker trait for scalar primitive element types (excludes nested arrays so `From` conversions
/// between `[T; N]`, `[[T; C]; R]`, and `[[[T; D3]; D2]; D1]` are unambiguous).
pub trait Primitive: Elem {}

macro_rules! impl_primitive {
    ($($t:ty),* $(,)?) => {
        $(impl Primitive for $t {})*
    };
}

impl_primitive!(
    bool, i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64
);

/// Numeric types supporting basic arithmetic and standard constants.
pub trait Field:
    Elem + Mul<Output = Self> + Add<Output = Self> + Sub<Output = Self> + Div<Output = Self>
{
    const ZERO: Self;
    const ONE: Self;
    const TWO: Self;
    const SIX: Self;
}

/// Numbers that vectors and matrices can multiply. Floats go through `faer`, which has no
/// integers. Integers use a plain loop, and wrap when the result does not fit.
pub trait DotElem: Field {
    /// The products of each pair of elements, added in order.
    fn dot(left: &[Self], right: &[Self]) -> Self;

    /// Writes `left * right` to `out`, where `left` is `rows x inner` and `right` is
    /// `inner x cols`. All are stored row by row.
    ///
    /// # Panics
    ///
    /// If the length of a slice does not match its shape.
    fn matmul(
        out: &mut [Self],
        left: &[Self],
        right: &[Self],
        rows: usize,
        inner: usize,
        cols: usize,
    );
}

macro_rules! impl_dot_float {
    ($($t:ty),*) => {$(
        impl DotElem for $t {
            #[inline]
            fn dot(left: &[Self], right: &[Self]) -> Self {
                left.iter().zip(right).fold(0.0, |sum, (a, b)| sum + a * b)
            }

            #[inline]
            fn matmul(
                out: &mut [Self],
                left: &[Self],
                right: &[Self],
                rows: usize,
                inner: usize,
                cols: usize,
            ) {
                let out = MatMut::from_row_major_slice_mut(out, rows, cols);
                let left = MatRef::from_row_major_slice(left, rows, inner);
                let right = MatRef::from_row_major_slice(right, inner, cols);
                matmul(out, Accum::Replace, left, right, 1.0, Par::Seq);
            }
        }
    )*};
}

macro_rules! impl_dot_integer {
    ($($t:ty),*) => {$(
        impl DotElem for $t {
            #[inline]
            fn dot(left: &[Self], right: &[Self]) -> Self {
                let pairs = left.iter().zip(right);
                pairs.fold(0, |sum, (a, b)| sum.wrapping_add(a.wrapping_mul(*b)))
            }

            fn matmul(
                out: &mut [Self],
                left: &[Self],
                right: &[Self],
                rows: usize,
                inner: usize,
                cols: usize,
            ) {
                let sizes = [(out.len(), rows, cols), (left.len(), rows, inner), (right.len(), inner, cols)];
                assert!(
                    sizes.iter().all(|(len, a, b)| a.checked_mul(*b) == Some(*len)),
                    "the slices do not match their shapes"
                );
                out.fill(0);
                // Going along the rows of `right` keeps the inner loop contiguous.
                for i in 0..rows {
                    let out = &mut out[i * cols..][..cols];
                    for k in 0..inner {
                        let a = left[i * inner + k];
                        for (out, b) in out.iter_mut().zip(&right[k * cols..][..cols]) {
                            *out = out.wrapping_add(a.wrapping_mul(*b));
                        }
                    }
                }
            }
        }
    )*};
}

impl_dot_float!(f32, f64);
impl_dot_integer!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

/// Floating-point numeric types supporting transcendental math and `faer` decompositions.
pub trait RealField:
    DotElem + PartialOrd + Neg<Output = Self> + faer::traits::ComplexField<Real = Self>
{
    const NEG_ONE: Self;
    const EPSILON: Self;

    fn from_usize(n: usize) -> Self;
    fn sqrt(self) -> Self;
    fn cos(self) -> Self;
    fn sin(self) -> Self;
    fn abs(self) -> Self;
    fn atan2(self, other: Self) -> Self;
    fn max(self, other: Self) -> Self;
    fn copysign(self, sign: Self) -> Self;
    fn acos(self) -> Self;
    fn asin(self) -> Self;
    fn is_finite(self) -> bool;
}

#[cfg(feature = "std")]
macro_rules! impl_real_field {
    ($t:ty) => {
        impl RealField for $t {
            const NEG_ONE: Self = -1.0;
            const EPSILON: Self = <$t>::EPSILON;

            fn from_usize(n: usize) -> Self {
                n as $t
            }

            fn sqrt(self) -> Self {
                self.sqrt()
            }

            fn cos(self) -> Self {
                self.cos()
            }

            fn sin(self) -> Self {
                self.sin()
            }

            fn abs(self) -> Self {
                self.abs()
            }

            fn atan2(self, other: Self) -> Self {
                self.atan2(other)
            }

            fn max(self, other: Self) -> Self {
                self.max(other)
            }

            fn copysign(self, sign: Self) -> Self {
                self.copysign(sign)
            }

            fn acos(self) -> Self {
                self.acos()
            }

            fn asin(self) -> Self {
                self.asin()
            }

            fn is_finite(self) -> bool {
                self.is_finite()
            }
        }
    };
}

#[cfg(not(feature = "std"))]
macro_rules! impl_real_field {
    ($t:ty) => {
        impl RealField for $t {
            const NEG_ONE: Self = -1.0;
            const EPSILON: Self = <$t>::EPSILON;

            fn from_usize(n: usize) -> Self {
                n as $t
            }

            fn sqrt(self) -> Self {
                libm::Libm::<$t>::sqrt(self)
            }

            fn cos(self) -> Self {
                libm::Libm::<$t>::cos(self)
            }

            fn sin(self) -> Self {
                libm::Libm::<$t>::sin(self)
            }

            fn abs(self) -> Self {
                libm::Libm::<$t>::fabs(self)
            }

            fn atan2(self, other: Self) -> Self {
                libm::Libm::<$t>::atan2(self, other)
            }

            fn max(self, other: Self) -> Self {
                libm::Libm::<$t>::fmax(self, other)
            }

            fn copysign(self, sign: Self) -> Self {
                libm::Libm::<$t>::copysign(self, sign)
            }

            fn acos(self) -> Self {
                libm::Libm::<$t>::acos(self)
            }

            fn asin(self) -> Self {
                libm::Libm::<$t>::asin(self)
            }

            fn is_finite(self) -> bool {
                <$t>::is_finite(self)
            }
        }
    };
}

impl_real_field!(f32);
impl_real_field!(f64);

macro_rules! impl_field {
    ($t:ty, $zero:expr, $one:expr, $two:expr, $six:expr) => {
        impl Field for $t {
            const ZERO: Self = $zero;
            const ONE: Self = $one;
            const TWO: Self = $two;
            const SIX: Self = $six;
        }
    };
}

impl_field!(f32, 0.0, 1.0, 2.0, 6.0);
impl_field!(f64, 0.0, 1.0, 2.0, 6.0);

impl_field!(i8, 0, 1, 2, 6);
impl_field!(i16, 0, 1, 2, 6);
impl_field!(i32, 0, 1, 2, 6);
impl_field!(i64, 0, 1, 2, 6);
impl_field!(isize, 0, 1, 2, 6);
impl_field!(u8, 0, 1, 2, 6);
impl_field!(u16, 0, 1, 2, 6);
impl_field!(u32, 0, 1, 2, 6);
impl_field!(u64, 0, 1, 2, 6);
impl_field!(usize, 0, 1, 2, 6);
