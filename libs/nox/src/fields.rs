//! Element and numeric field traits for array math.
use core::ops::{Add, Div, Mul, Neg, Sub};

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

/// Floating-point numeric types supporting transcendental math and `faer` decompositions.
pub trait RealField:
    Field + PartialOrd + Neg<Output = Self> + faer::traits::ComplexField<Real = Self>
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

impl_field!(i16, 0, 1, 2, 6);
impl_field!(i32, 0, 1, 2, 6);
impl_field!(i64, 0, 1, 2, 6);
impl_field!(u16, 0, 1, 2, 6);
impl_field!(u32, 0, 1, 2, 6);
impl_field!(u64, 0, 1, 2, 6);
