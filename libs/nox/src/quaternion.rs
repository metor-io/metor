//! Quaternions for representing 3D orientations and rotations.
use core::ops::{Add, Mul};

use crate::{Const, Elem, MRP, Matrix3, RealField, Storage, Vector};

/// A unit quaternion stored in `[x, y, z, w]` layout.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::FromBytes,
)]
#[repr(transparent)]
pub struct Quaternion<T: Elem>(
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "Vector<T, 4>: serde::Deserialize<'de>",
            serialize = "Vector<T, 4>: serde::Serialize"
        ))
    )]
    pub Vector<T, 4>,
);

pub type Quat<T> = Quaternion<T>;

impl<T: RealField> Default for Quaternion<T> {
    #[inline]
    fn default() -> Self {
        Self::identity()
    }
}

impl<T: RealField> Quaternion<T> {
    /// Constructs a new quaternion from scalar components `(w, x, y, z)`.
    #[inline]
    pub const fn new(w: T, x: T, y: T, z: T) -> Self {
        Quaternion(Vector::from_buf([x, y, z, w]))
    }

    /// Constructs a quaternion from roll-pitch-yaw Euler angles.
    pub fn from_euler<S: Storage<T, Const<3>>>(angles: Vector<T, 3, S>) -> Self {
        let [roll, pitch, yaw] = angles.parts();
        let cr = (roll / T::TWO).cos();
        let sr = (roll / T::TWO).sin();
        let cp = (pitch / T::TWO).cos();
        let sp = (pitch / T::TWO).sin();
        let cy = (yaw / T::TWO).cos();
        let sy = (yaw / T::TWO).sin();
        let w = cr * cp * cy + sr * sp * sy;
        let x = sr * cp * cy - cr * sp * sy;
        let y = cr * sp * cy + sr * cp * sy;
        let z = cr * cp * sy - sr * sp * cy;
        Quaternion(Vector::from_buf([x, y, z, w]))
    }

    /// Creates the identity quaternion `[0, 0, 0, 1]`.
    #[inline]
    pub const fn identity() -> Self {
        Quaternion(Vector::from_buf([T::ZERO, T::ZERO, T::ZERO, T::ONE]))
    }

    /// Returns the components in `[x, y, z, w]` order.
    #[inline]
    pub fn parts(&self) -> [T; 4] {
        self.0.parts()
    }

    /// Returns the conjugate `[-x, -y, -z, w]`.
    #[inline]
    pub fn conjugate(&self) -> Self {
        let [i, j, k, w] = self.parts();
        Quaternion(Vector::from_buf([-i, -j, -k, w]))
    }

    /// Normalizes to a unit quaternion.
    #[inline]
    pub fn normalize(&self) -> Self {
        Quaternion(self.0 / self.0.norm())
    }

    /// Computes the inverse of the quaternion.
    #[inline]
    pub fn inverse(&self) -> Self {
        Quaternion(self.conjugate().0 / self.0.norm_squared())
    }

    /// Creates a quaternion from a rotation axis and angle (radians).
    pub fn from_axis_angle<S: Storage<T, Const<3>>>(axis: Vector<T, 3, S>, angle: T) -> Self {
        let [ax, ay, az] = axis.normalize().parts();
        let half_angle = angle / T::TWO;
        let sin = half_angle.sin();
        let cos = half_angle.cos();
        Quaternion(Vector::from_buf([ax * sin, ay * sin, az * sin, cos]))
    }

    #[inline]
    pub fn mrp(&self) -> MRP<T> {
        MRP::from(self)
    }

    pub fn integrate_body<S: Storage<T, Const<3>>>(&self, body_delta: Vector<T, 3, S>) -> Self {
        let [dx, dy, dz] = body_delta.parts();
        let half_omega = Quaternion(Vector::from_buf([
            dx / T::TWO,
            dy / T::TWO,
            dz / T::TWO,
            T::ZERO,
        ]));
        let q = *self + *self * half_omega;
        q.normalize()
    }

    /// Computes the angular distance (radians) between two quaternions: `2 * acos(|<q1, q2>|)`.
    #[inline]
    pub fn angular_distance(&self, other: &Self) -> T {
        let dot = self.0.dot(&other.0).abs();
        let clamped = if dot > T::ONE { T::ONE } else { dot };
        T::TWO * clamped.acos()
    }

    pub fn from_rot_mat<S: Storage<T, (Const<3>, Const<3>)>>(mat: Matrix3<T, S>) -> Self {
        let m00 = mat.get([0, 0]);
        let m01 = mat.get([0, 1]);
        let m02 = mat.get([0, 2]);

        let m10 = mat.get([1, 0]);
        let m11 = mat.get([1, 1]);
        let m12 = mat.get([1, 2]);

        let m20 = mat.get([2, 0]);
        let m21 = mat.get([2, 1]);
        let m22 = mat.get([2, 2]);

        let w = (T::ONE + m00 + m11 + m22).max(T::ZERO).sqrt() / T::TWO;
        let x = (T::ONE + m00 - m11 - m22).max(T::ZERO).sqrt() / T::TWO;
        let y = (T::ONE - m00 + m11 - m22).max(T::ZERO).sqrt() / T::TWO;
        let z = (T::ONE - m00 - m11 + m22).max(T::ZERO).sqrt() / T::TWO;
        Quaternion::new(
            w,
            x.copysign(m21 - m12),
            y.copysign(m02 - m20),
            z.copysign(m10 - m01),
        )
    }

    pub fn look_at_rh<S1: Storage<T, Const<3>>, S2: Storage<T, Const<3>>>(
        dir: Vector<T, 3, S1>,
        up: Vector<T, 3, S2>,
    ) -> Self {
        Self::from_rot_mat(Matrix3::look_at_rh(dir, up))
    }
}

impl<T: RealField> From<&MRP<T>> for Quaternion<T> {
    fn from(mrp: &MRP<T>) -> Self {
        let magsq = mrp.0.norm_squared();
        let [m1, m2, m3] = mrp.0.parts();
        let w = T::ONE - magsq;
        let denom = T::ONE + magsq;
        Quaternion(Vector::from_buf([
            (m1 * T::TWO) / denom,
            (m2 * T::TWO) / denom,
            (m3 * T::TWO) / denom,
            w / denom,
        ]))
    }
}

impl<T: RealField> Mul for Quaternion<T> {
    type Output = Self;

    #[inline]
    fn mul(self, rhs: Self) -> Self::Output {
        let [l_i, l_j, l_k, l_w] = self.parts();
        let [r_i, r_j, r_k, r_w] = rhs.parts();
        let i = l_w * r_i + l_i * r_w + l_j * r_k - l_k * r_j;
        let j = l_w * r_j - l_i * r_k + l_j * r_w + l_k * r_i;
        let k = l_w * r_k + l_i * r_j - l_j * r_i + l_k * r_w;
        let w = l_w * r_w - l_i * r_i - l_j * r_j - l_k * r_k;
        Quaternion(Vector::from_buf([i, j, k, w]))
    }
}

impl<T: RealField> Mul<&Quaternion<T>> for Quaternion<T> {
    type Output = Quaternion<T>;

    #[inline]
    fn mul(self, rhs: &Quaternion<T>) -> Self::Output {
        self * *rhs
    }
}

impl<T: RealField> Mul<Quaternion<T>> for &Quaternion<T> {
    type Output = Quaternion<T>;

    #[inline]
    fn mul(self, rhs: Quaternion<T>) -> Self::Output {
        *self * rhs
    }
}

impl<T: RealField> Mul<&Quaternion<T>> for &Quaternion<T> {
    type Output = Quaternion<T>;

    #[inline]
    fn mul(self, rhs: &Quaternion<T>) -> Self::Output {
        *self * *rhs
    }
}

impl<T: RealField, S: Storage<T, Const<3>>> Mul<Vector<T, 3, S>> for Quaternion<T> {
    type Output = Vector<T, 3>;

    #[inline]
    fn mul(self, rhs: Vector<T, 3, S>) -> Self::Output {
        let [vx, vy, vz] = rhs.parts();
        let v = Quaternion(Vector::from_buf([vx, vy, vz, T::ZERO]));
        let inv = self.inverse();
        let [x, y, z, _] = (self * v * inv).parts();
        Vector::from_buf([x, y, z])
    }
}

impl<T: RealField, S: Storage<T, Const<3>>> Mul<Vector<T, 3, S>> for &Quaternion<T> {
    type Output = Vector<T, 3>;

    #[inline]
    fn mul(self, rhs: Vector<T, 3, S>) -> Self::Output {
        *self * rhs
    }
}

impl<T: RealField> Add for Quaternion<T> {
    type Output = Self;

    #[inline]
    fn add(self, rhs: Self) -> Self::Output {
        Quaternion(self.0 + rhs.0)
    }
}

impl<T: RealField> Add<Quaternion<T>> for &Quaternion<T> {
    type Output = Quaternion<T>;

    #[inline]
    fn add(self, rhs: Quaternion<T>) -> Self::Output {
        Quaternion(self.0 + rhs.0)
    }
}

impl<T: RealField> Add<&Quaternion<T>> for Quaternion<T> {
    type Output = Quaternion<T>;

    #[inline]
    fn add(self, rhs: &Quaternion<T>) -> Self::Output {
        Quaternion(self.0 + rhs.0)
    }
}

#[cfg(test)]
mod tests {
    use approx::assert_relative_eq;
    use core::f64::consts;

    use crate::{Vector3, array};

    use super::*;

    #[test]
    fn test_angular_distance() {
        let q1 = Quaternion::from_axis_angle(Vector3::z_axis(), 0.0);
        let q2 = Quaternion::from_axis_angle(Vector3::z_axis(), consts::PI / 2.0);
        let distance = q1.angular_distance(&q2);
        assert_relative_eq!(distance, consts::PI / 2.0, epsilon = 1e-6);
    }

    #[test]
    fn test_quat_mult() {
        let out = Quaternion::from_axis_angle(Vector3::x_axis(), 3.0)
            * Quaternion::from_axis_angle(Vector3::x_axis(), 1.0);

        assert_eq!(
            out.0,
            array![0.9092974268256817, 0.0, 0.0, -0.4161468365471424]
        )
    }

    #[test]
    fn test_quat_inverse() {
        let out = Quaternion::from_axis_angle(Vector3::x_axis(), 3.0).inverse();
        assert_eq!(
            out.0,
            array![-0.9974949866040544, -0.0, -0.0, 0.0707372016677029]
        )
    }

    #[test]
    fn test_quat_vec_mult() {
        let out = Quaternion::from_axis_angle(Vector3::x_axis(), 3.0) * array![1.0, 2.0, 3.0];

        approx::assert_relative_eq!(
            out,
            array![1.0, -2.4033450173804924, -2.6877374736816018],
            epsilon = 1.0e-6
        );
    }

    #[test]
    fn test_quat_convention() {
        let out = Quaternion::new(0.0, 1.0, 0.0, 0.0) * Quaternion::new(0.0, 0.0, 1.0, 0.0);
        assert_eq!(Quaternion::new(0.0, 0.0, 0.0, 1.0).0, out.0);
    }

    #[test]
    fn test_quat_mrp_conversion() {
        let input = Quaternion::from_axis_angle(Vector3::z_axis(), 3.1);
        let q = Quaternion::from(&input.mrp());
        approx::assert_relative_eq!(input.0, q.0, epsilon = 1.0e-6);
    }

    #[test]
    fn test_quat_mat_conv() {
        let mat = array![
            [0.34202014332566877, 0.9396926207859083, 0.0],
            [-0.9396926207859083, 0.34202014332566877, 0.0],
            [0.0, 0.0, 0.9999999999999999],
        ]
        .transpose();
        let quat = Quaternion::from_rot_mat(mat);
        assert_relative_eq!(
            quat.0,
            array![0.0, 0.0, 0.573576436351046, 0.8191520442889918],
            epsilon = 1e-8,
        );

        assert_relative_eq!(
            mat.dot(&array![1., 2., 3.]),
            quat * array![1., 2., 3.],
            epsilon = 1e-6,
        );
    }
}
