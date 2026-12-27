//! Modified Rodrigues Parameters (MRP).
use core::ops::Add;

use crate::{Const, Elem, Field, Matrix3, Quaternion, RealField, Storage, Vector};

/// Modified Rodrigues Parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(transparent)]
pub struct MRP<T: Elem>(pub Vector<T, 3>);

impl<T: Field> Default for MRP<T> {
    fn default() -> Self {
        MRP(Vector::zeros())
    }
}

impl<T: Field> From<&Quaternion<T>> for MRP<T> {
    fn from(quat: &Quaternion<T>) -> Self {
        let [x, y, z, w] = quat.0.parts();
        let denom = w + T::ONE;
        MRP(Vector::from_buf([x / denom, y / denom, z / denom]))
    }
}

impl<T: Field> From<Quaternion<T>> for MRP<T> {
    fn from(quat: Quaternion<T>) -> Self {
        MRP::from(&quat)
    }
}

impl<T: RealField> From<MRP<T>> for Quaternion<T> {
    fn from(mrp: MRP<T>) -> Self {
        Quaternion::from(&mrp)
    }
}

impl<T: RealField> MRP<T> {
    #[inline]
    pub const fn new(x: T, y: T, z: T) -> Self {
        MRP(Vector::from_buf([x, y, z]))
    }

    #[inline]
    pub fn parts(&self) -> [T; 3] {
        self.0.parts()
    }

    pub fn from_rot_matrix<S: Storage<T, (Const<3>, Const<3>)>>(mat: Matrix3<T, S>) -> Self {
        // Source: Analytical Mechanics of Space Systems, 4th Ed., Schaub & Junkins, eq (3.154)
        let trace = mat.get([0, 0]) + mat.get([1, 1]) + mat.get([2, 2]);
        let zeta = (T::ONE + trace).sqrt();
        let vec = Vector::from_buf([
            mat.get([1, 2]) - mat.get([2, 1]),
            mat.get([2, 0]) - mat.get([0, 2]),
            mat.get([0, 1]) - mat.get([1, 0]),
        ]);
        let inner = -vec / (zeta * (zeta + T::TWO));
        MRP(inner)
    }
}

impl<T: RealField> Add for MRP<T> {
    type Output = Self;

    fn add(self, rhs: Self) -> Self::Output {
        MRP(self.0 + rhs.0)
    }
}

impl<T: RealField> Add<MRP<T>> for &MRP<T> {
    type Output = MRP<T>;

    fn add(self, rhs: MRP<T>) -> Self::Output {
        MRP(self.0 + rhs.0)
    }
}

impl<T: RealField> Add<&MRP<T>> for MRP<T> {
    type Output = MRP<T>;

    fn add(self, rhs: &MRP<T>) -> Self::Output {
        MRP(self.0 + rhs.0)
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;

    use crate::{Vector3, array};

    use super::*;

    #[test]
    fn test_mrp_from_rot() {
        let rot = array![
            [-0.3061, 0.4898, 0.8163],
            [0.8163, -0.3061, 0.4898],
            [0.4898, 0.8163, -0.3061]
        ];
        let mrp = MRP::from_rot_matrix(rot);
        assert_relative_eq!(mrp.0, array![0.5, 0.5, 0.5], epsilon = 1e-3);

        let rot = array![
            [1.0, 0.0, 0.0],
            [0.0, -0.7041, 0.7101],
            [0.0, -0.7101, -0.7041],
        ];
        let mrp = MRP::from_rot_matrix(rot);
        assert_relative_eq!(mrp.0, array![-0.6666, 0.0, 0.0], epsilon = 1e-4);
    }

    #[test]
    fn mrp_from_quat() {
        let q = Quaternion::from_axis_angle(Vector3::x_axis(), 90.0f64.to_radians());
        let mrp = q.mrp();
        let back_again = Quaternion::from(mrp);
        assert_relative_eq!(q.0, back_again.0)
    }
}
