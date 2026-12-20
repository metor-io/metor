//! Fixed-size vector aliases and operations (working seamlessly on owned and borrowed storage).
use crate::{Array, ArrayMut, ArrayRef, Const, Field, Matrix, RealField, Storage};

/// A fixed-size 1D vector backed by storage `S` (owned `[T; N]` by default).
pub type Vector<T, const N: usize, S = [T; N]> = Array<T, Const<N>, S>;

pub type Vector3<T, S = [T; 3]> = Vector<T, 3, S>;
pub type Vec3<T, S = [T; 3]> = Vector3<T, S>;

pub type VectorRef<'a, T, const N: usize> = ArrayRef<'a, T, Const<N>>;
pub type VectorMut<'a, T, const N: usize> = ArrayMut<'a, T, Const<N>>;

impl<T: Field> Vector<T, 3> {
    #[inline]
    pub const fn new(x: T, y: T, z: T) -> Self {
        Self::from_buf([x, y, z])
    }

    #[inline]
    pub const fn x_axis() -> Self {
        Self::from_buf([T::ONE, T::ZERO, T::ZERO])
    }

    #[inline]
    pub const fn y_axis() -> Self {
        Self::from_buf([T::ZERO, T::ONE, T::ZERO])
    }

    #[inline]
    pub const fn z_axis() -> Self {
        Self::from_buf([T::ZERO, T::ZERO, T::ONE])
    }
}

impl<T: Field, const N: usize> Vector<T, N> {
    #[inline]
    pub const fn from_arr(arr: [T; N]) -> Self {
        Self::from_buf(arr)
    }
}

impl<T: Field, S: Storage<T, Const<3>>> Vector<T, 3, S> {
    #[inline]
    pub fn x(&self) -> T {
        self.as_slice()[0]
    }

    #[inline]
    pub fn y(&self) -> T {
        self.as_slice()[1]
    }

    #[inline]
    pub fn z(&self) -> T {
        self.as_slice()[2]
    }
}

impl<T: Field, const N: usize, S: Storage<T, Const<N>>> Vector<T, N, S> {
    /// Returns the components of the vector as a fixed-size array.
    #[inline]
    pub fn parts(&self) -> [T; N] {
        *self.buf.as_ref()
    }
}

impl<T: RealField, S: Storage<T, Const<3>>> Vector<T, 3, S> {
    /// Computes the cross product of two 3-dimensional vectors.
    #[inline]
    pub fn cross<S2: Storage<T, Const<3>>>(&self, other: &Vector<T, 3, S2>) -> Vector<T, 3> {
        let [ax, ay, az] = self.parts();
        let [bx, by, bz] = other.parts();
        Vector::from_buf([ay * bz - az * by, az * bx - ax * bz, ax * by - ay * bx])
    }

    /// Computes the skew-symmetric matrix representation of the vector.
    #[inline]
    pub fn skew(&self) -> Matrix<T, 3, 3> {
        let [x, y, z] = self.parts();
        Matrix::from_buf([
            [T::ZERO, -z, y],
            [z, T::ZERO, -x],
            [-y, x, T::ZERO],
        ])
    }
}

impl<T: RealField, const N: usize, S: Storage<T, Const<N>>> Vector<T, N, S> {
    /// Computes the squared Euclidean norm of the vector.
    #[inline]
    pub fn norm_squared(&self) -> T {
        self.dot(self)
    }

    /// Computes the Euclidean norm of the vector.
    #[inline]
    pub fn norm(&self) -> T {
        self.norm_squared().sqrt()
    }

    /// Normalizes the vector to unit length.
    #[inline]
    pub fn normalize(&self) -> Vector<T, N> {
        self / self.norm()
    }
}

#[cfg(test)]
mod tests {
    use core::f64::consts::FRAC_PI_4;

    use super::*;
    use crate::array;

    #[test]
    fn test_vector_from_arr() {
        let out = Vector::from_arr([1.0f32, 2.0, 3.0]);
        assert_eq!(out, array![1.0, 2.0, 3.0]);
    }

    #[test]
    fn test_vector_scalar_mult() {
        let vec = array![1.0f32, 2.0, 3.0];
        let out = 2.0 * vec;
        assert_eq!(out, array![2.0, 4.0, 6.0]);
    }

    #[test]
    fn test_vector_dot() {
        let a = array![1.0f32, 2.0, 3.0];
        let b = array![2.0, 3.0, 4.0];
        assert_eq!(a.dot(&b), 20.0);
        // Also via VectorRef
        assert_eq!(a.as_ref().dot(&b.as_ref()), 20.0);
    }

    #[test]
    fn test_norm_squared() {
        let a = array![1.0f32, 2.0, 3.0];
        assert_eq!(a.norm_squared(), 14.0);
    }

    #[test]
    fn test_norm() {
        let a = array![1.0f32, 2.0, 3.0];
        assert_eq!(a.norm(), 14.0f32.sqrt());
    }

    #[test]
    fn test_vector_mul() {
        let a = array![2.0f32];
        let b = array![2.0];
        assert_eq!(a * b, array![4.0f32]);
    }

    #[test]
    fn test_abs() {
        let a = array![-2.0f32, 1.0, -2.0];
        assert_eq!(a.abs(), array![2.0, 1.0, 2.0]);
    }

    #[test]
    fn test_atan2() {
        let x = array![3.0, -3.0];
        let y = array![-3.0, 3.0];
        assert_eq!(y.atan2(&x), array![-FRAC_PI_4, 3.0 * FRAC_PI_4]);
    }

    #[test]
    fn test_cross() {
        let a = array![1.0, 0.0, 0.0];
        let b = array![0.0, 1.0, 0.0];
        assert_eq!(a.cross(&b), array![0.0, 0.0, 1.0]);
        assert_eq!(a.as_ref().cross(&b.as_ref()), array![0.0, 0.0, 1.0]);
    }

    #[test]
    fn test_skew() {
        let a = array![1.0, 2.0, 3.0];
        assert_eq!(
            a.skew(),
            array![[0.0, -3.0, 2.0], [3.0, 0.0, -1.0], [-2.0, 1.0, 0.0]]
        );
    }

    #[test]
    fn test_outer() {
        let a = array![1.0, 2.0, 3.0];
        let b = array![1.0, 2.0, 3.0];
        assert_eq!(
            a.outer(&b),
            array![[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [3.0, 6.0, 9.0]]
        );

        let a = array![1.0, 0.0, 3.0];
        let b = array![2.0, 2.0, 0.0];
        assert_eq!(
            a.outer(&b),
            array![[2.0, 2.0, 0.0], [0.0, 0.0, 0.0], [6.0, 6.0, 0.0]]
        );

        let a = array![1.0, 2.0];
        let b = array![1.0, 2.0, 3.0, 4.0];
        assert_eq!(a.outer(&b), array![[1., 2., 3., 4.], [2., 4., 6., 8.]]);
    }
}
