//! Rigid body dynamics abstractions using Featherstone's spatial vector algebra.
use core::ops::{Add, Div, Mul};

use crate::{Const, Elem, MRP, Quaternion, RealField, Storage, Vector, VectorRef};

/// A spatial transform (7D vector: `[qx, qy, qz, qw, x, y, z]`) representing a rigid-body pose in 3D.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::FromBytes,
)]
#[repr(transparent)]
pub struct SpatialTransform<T: Elem> {
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "Vector<T, 7>: serde::Deserialize<'de>",
            serialize = "Vector<T, 7>: serde::Serialize"
        ))
    )]
    pub inner: Vector<T, 7>,
}

impl<T: RealField> SpatialTransform<T> {
    #[inline]
    pub fn new<S: Storage<T, Const<3>>>(
        angular: Quaternion<T>,
        linear: Vector<T, 3, S>,
    ) -> Self {
        let [qx, qy, qz, qw] = angular.parts();
        let [x, y, z] = linear.parts();
        Self {
            inner: Vector::from_buf([qx, qy, qz, qw, x, y, z]),
        }
    }

    #[inline]
    pub fn from_angular(angular: Quaternion<T>) -> Self {
        Self::new(angular, Vector::zeros())
    }

    #[inline]
    pub fn from_linear<S: Storage<T, Const<3>>>(linear: Vector<T, 3, S>) -> Self {
        Self::new(Quaternion::identity(), linear)
    }

    #[inline]
    pub fn from_axis_angle<S: Storage<T, Const<3>>>(axis: Vector<T, 3, S>, angle: T) -> Self {
        Self::from_angular(Quaternion::from_axis_angle(axis, angle))
    }

    #[inline]
    pub fn zero() -> Self {
        Self::from_linear(Vector::zeros())
    }

    #[inline]
    pub fn angular(&self) -> Quaternion<T> {
        let b = &self.inner.buf;
        Quaternion(Vector::from_buf([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    pub fn mrp(&self) -> MRP<T> {
        MRP::from(self.angular())
    }

    #[inline]
    pub fn linear(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[4], b[5], b[6]])
    }

    #[inline]
    pub fn linear_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[4..7].try_into().unwrap())
    }
}

impl<T: RealField> Mul for SpatialTransform<T> {
    type Output = SpatialTransform<T>;

    #[inline]
    fn mul(self, rhs: SpatialTransform<T>) -> Self::Output {
        let angular = self.angular() * rhs.angular();
        let linear = self.linear() + self.angular() * rhs.linear();
        SpatialTransform::new(angular, linear)
    }
}

/// A spatial force (6D vector: `[tx, ty, tz, fx, fy, fz]`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::FromBytes,
)]
#[repr(transparent)]
pub struct SpatialForce<T: Elem> {
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "Vector<T, 6>: serde::Deserialize<'de>",
            serialize = "Vector<T, 6>: serde::Serialize"
        ))
    )]
    pub inner: Vector<T, 6>,
}

impl<T: RealField> SpatialForce<T> {
    #[inline]
    pub fn new<S1: Storage<T, Const<3>>, S2: Storage<T, Const<3>>>(
        torque: Vector<T, 3, S1>,
        force: Vector<T, 3, S2>,
    ) -> Self {
        let [tx, ty, tz] = torque.parts();
        let [fx, fy, fz] = force.parts();
        SpatialForce {
            inner: Vector::from_buf([tx, ty, tz, fx, fy, fz]),
        }
    }

    #[inline]
    pub fn from_linear<S: Storage<T, Const<3>>>(force: Vector<T, 3, S>) -> Self {
        Self::new(Vector::zeros(), force)
    }

    #[inline]
    pub fn from_torque<S: Storage<T, Const<3>>>(torque: Vector<T, 3, S>) -> Self {
        Self::new(torque, Vector::zeros())
    }

    #[inline]
    pub fn torque(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[0], b[1], b[2]])
    }

    #[inline]
    pub fn torque_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[0..3].try_into().unwrap())
    }

    #[inline]
    pub fn force(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[3], b[4], b[5]])
    }

    #[inline]
    pub fn force_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[3..6].try_into().unwrap())
    }

    #[inline]
    pub fn zero() -> Self {
        SpatialForce {
            inner: Vector::zeros(),
        }
    }
}

impl<T: RealField> Add for SpatialForce<T> {
    type Output = SpatialForce<T>;

    #[inline]
    fn add(self, rhs: SpatialForce<T>) -> Self::Output {
        SpatialForce {
            inner: self.inner + rhs.inner,
        }
    }
}

/// Diagonalized spatial inertia (7D vector: `[Ixx, Iyy, Izz, px, py, pz, mass]`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::FromBytes,
)]
#[repr(transparent)]
pub struct SpatialInertia<T: Elem> {
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "Vector<T, 7>: serde::Deserialize<'de>",
            serialize = "Vector<T, 7>: serde::Serialize"
        ))
    )]
    pub inner: Vector<T, 7>,
}

impl<T: RealField> SpatialInertia<T> {
    #[inline]
    pub fn new<S1: Storage<T, Const<3>>, S2: Storage<T, Const<3>>>(
        inertia: Vector<T, 3, S1>,
        momentum: Vector<T, 3, S2>,
        mass: T,
    ) -> Self {
        let [ix, iy, iz] = inertia.parts();
        let [px, py, pz] = momentum.parts();
        SpatialInertia {
            inner: Vector::from_buf([ix, iy, iz, px, py, pz, mass]),
        }
    }

    #[inline]
    pub fn from_mass(mass: T) -> Self {
        Self::new(Vector::from_buf([mass, mass, mass]), Vector::zeros(), mass)
    }

    #[inline]
    pub fn inertia_diag(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[0], b[1], b[2]])
    }

    #[inline]
    pub fn inertia_diag_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[0..3].try_into().unwrap())
    }

    #[inline]
    pub fn momentum(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[3], b[4], b[5]])
    }

    #[inline]
    pub fn momentum_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[3..6].try_into().unwrap())
    }

    #[inline]
    pub fn mass(&self) -> T {
        self.inner.buf[6]
    }
}

/// The pure inertia map `(τ/I_diag, f/m)`, element-wise: valid only when the torque is
/// expressed along the same principal axes as `inertia_diag`, and it carries no gyroscopic
/// (`ω × I ω`) term — full rigid-body dynamics belong to `DU::from_body_force` (`six_dof.rs`),
/// which rotates into the body frame and applies the Euler coupling.
impl<T: RealField> Div<SpatialInertia<T>> for SpatialForce<T> {
    type Output = SpatialMotion<T>;

    #[inline]
    fn div(self, rhs: SpatialInertia<T>) -> Self::Output {
        let accel = self.force() / rhs.mass();
        let ang_accel = self.torque() / rhs.inertia_diag();
        SpatialMotion::new(ang_accel, accel)
    }
}

impl<T: RealField> Mul<SpatialMotion<T>> for SpatialInertia<T> {
    type Output = SpatialForce<T>;

    #[inline]
    fn mul(self, rhs: SpatialMotion<T>) -> Self::Output {
        let force = rhs.linear() * self.mass() - self.momentum().cross(&rhs.angular());
        let torque = self.inertia_diag() * rhs.angular() + self.momentum().cross(&rhs.linear());
        SpatialForce::new(torque, force)
    }
}

/// A spatial motion (6D vector: `[ωx, ωy, ωz, vx, vy, vz]`).
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    zerocopy::IntoBytes,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::FromBytes,
)]
#[repr(transparent)]
pub struct SpatialMotion<T: Elem> {
    #[cfg_attr(
        feature = "serde",
        serde(bound(
            deserialize = "Vector<T, 6>: serde::Deserialize<'de>",
            serialize = "Vector<T, 6>: serde::Serialize"
        ))
    )]
    pub inner: Vector<T, 6>,
}

impl<T: RealField> SpatialMotion<T> {
    #[inline]
    pub fn new<S1: Storage<T, Const<3>>, S2: Storage<T, Const<3>>>(
        angular: Vector<T, 3, S1>,
        linear: Vector<T, 3, S2>,
    ) -> Self {
        let [wx, wy, wz] = angular.parts();
        let [vx, vy, vz] = linear.parts();
        SpatialMotion {
            inner: Vector::from_buf([wx, wy, wz, vx, vy, vz]),
        }
    }

    #[inline]
    pub fn from_linear<S: Storage<T, Const<3>>>(linear: Vector<T, 3, S>) -> Self {
        Self::new(Vector::zeros(), linear)
    }

    #[inline]
    pub fn from_angular<S: Storage<T, Const<3>>>(angular: Vector<T, 3, S>) -> Self {
        Self::new(angular, Vector::zeros())
    }

    #[inline]
    pub fn angular(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[0], b[1], b[2]])
    }

    #[inline]
    pub fn angular_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[0..3].try_into().unwrap())
    }

    #[inline]
    pub fn linear(&self) -> Vector<T, 3> {
        let b = &self.inner.buf;
        Vector::from_buf([b[3], b[4], b[5]])
    }

    #[inline]
    pub fn linear_ref(&self) -> VectorRef<'_, T, 3> {
        VectorRef::from_buf(self.inner.buf[3..6].try_into().unwrap())
    }

    #[inline]
    pub fn offset(&self, pos: SpatialTransform<T>) -> Self {
        let ang_vel = pos.angular() * self.angular();
        let vel = pos.angular() * self.linear() + ang_vel.cross(&pos.linear());
        SpatialMotion::new(ang_vel, vel)
    }

    #[inline]
    pub fn cross(&self, other: &Self) -> Self {
        let ang_vel = self.angular().cross(&other.angular());
        let vel = self.angular().cross(&other.linear()) + self.linear().cross(&other.angular());
        SpatialMotion::new(ang_vel, vel)
    }

    #[inline]
    pub fn cross_dual(&self, other: &SpatialForce<T>) -> SpatialForce<T> {
        let force = self.angular().cross(&other.torque()) + self.linear().cross(&other.force());
        let torque = self.angular().cross(&other.force());
        SpatialForce::new(torque, force)
    }

    #[inline]
    pub fn zero() -> Self {
        SpatialMotion {
            inner: Vector::zeros(),
        }
    }
}

impl Mul<SpatialMotion<f64>> for f64 {
    type Output = SpatialMotion<f64>;
    #[inline]
    fn mul(self, rhs: SpatialMotion<f64>) -> Self::Output {
        SpatialMotion {
            inner: self * rhs.inner,
        }
    }
}

impl Mul<SpatialMotion<f32>> for f32 {
    type Output = SpatialMotion<f32>;
    #[inline]
    fn mul(self, rhs: SpatialMotion<f32>) -> Self::Output {
        SpatialMotion {
            inner: self * rhs.inner,
        }
    }
}

impl<T: RealField> Mul<T> for SpatialMotion<T> {
    type Output = SpatialMotion<T>;
    #[inline]
    fn mul(self, rhs: T) -> Self::Output {
        SpatialMotion {
            inner: self.inner * rhs,
        }
    }
}

impl<T: RealField> Add<SpatialMotion<T>> for SpatialTransform<T> {
    type Output = SpatialTransform<T>;

    #[inline]
    fn add(self, rhs: SpatialMotion<T>) -> Self::Output {
        let [wx, wy, wz] = rhs.angular().parts();
        let half_omega = Quaternion(Vector::from_buf([
            wx / T::TWO,
            wy / T::TWO,
            wz / T::TWO,
            T::ZERO,
        ]));
        let q = self.angular();
        let angular = (q + half_omega * q).normalize();
        let linear = self.linear() + rhs.linear();
        SpatialTransform::new(angular, linear)
    }
}

impl<T: RealField> Add<SpatialMotion<T>> for SpatialMotion<T> {
    type Output = SpatialMotion<T>;

    #[inline]
    fn add(self, rhs: SpatialMotion<T>) -> Self::Output {
        SpatialMotion {
            inner: self.inner + rhs.inner,
        }
    }
}

impl<T: RealField> Add<SpatialTransform<T>> for SpatialTransform<T> {
    type Output = SpatialTransform<T>;

    #[inline]
    fn add(self, rhs: SpatialTransform<T>) -> Self::Output {
        SpatialTransform {
            inner: self.inner + rhs.inner,
        }
    }
}

impl<T: RealField> Mul<SpatialMotion<T>> for Quaternion<T> {
    type Output = SpatialMotion<T>;

    #[inline]
    fn mul(self, rhs: SpatialMotion<T>) -> Self::Output {
        SpatialMotion::new(self * rhs.angular(), self * rhs.linear())
    }
}

impl<T: RealField> Mul<SpatialTransform<T>> for Quaternion<T> {
    type Output = SpatialTransform<T>;

    #[inline]
    fn mul(self, rhs: SpatialTransform<T>) -> Self::Output {
        SpatialTransform::new(self * rhs.angular(), self * rhs.linear())
    }
}

impl<T: RealField> Mul<SpatialForce<T>> for Quaternion<T> {
    type Output = SpatialForce<T>;

    #[inline]
    fn mul(self, rhs: SpatialForce<T>) -> Self::Output {
        SpatialForce::new(self * rhs.torque(), self * rhs.force())
    }
}

#[cfg(test)]
mod tests {
    use crate::array;
    use approx::assert_relative_eq;

    use super::*;

    #[test]
    #[allow(clippy::approx_constant)]
    fn test_spatial_transform_mul() {
        let a = SpatialTransform::new(
            Quaternion::from_axis_angle(array![0.0, 0.0, 1.0], 45f64.to_radians()),
            array![1.0, 0.0, 0.0],
        );
        let b = SpatialTransform::new(
            Quaternion::from_axis_angle(array![0.0, 0.0, 1.0], -45f64.to_radians()),
            array![0.0, 2.0, 0.0],
        );
        assert_eq!(
            (a * b).inner,
            array![
                0.0,
                0.0,
                0.0,
                1.0,
                -0.41421356237309515,
                1.414213562373095,
                0.0
            ]
        )
    }

    #[test]
    fn test_spatial_transform_add() {
        let a = SpatialTransform::new(Quaternion::identity(), array![0.0, 0.0, 0.0]);
        let b = SpatialMotion::new(array![0.0, 0.0, 1.0], array![0.0, 0.0, 0.0]);

        assert_eq!(
            (a + b).inner,
            array![
                0.0,
                0.0,
                0.4472135954999579,
                0.8944271909999159,
                0.0,
                0.0,
                0.0
            ]
        )
    }

    #[test]
    fn test_spatial_transform_integrate() {
        let a = SpatialTransform::new(Quaternion::identity(), array![0.0, 0.0, 0.0]);
        let out = (0..20)
            .fold(a, |acc, _| {
                acc + SpatialMotion::new(array![0.0, 0.0, 0.25 / 20.0], array![0.0, 0.0, 0.0])
            })
            .inner;
        assert_relative_eq!(
            out,
            array![
                0.0,
                0.0,
                0.12467473338522769,
                0.992197667229329,
                0.0,
                0.0,
                0.0
            ],
            epsilon = 1e-5
        )
    }
}
