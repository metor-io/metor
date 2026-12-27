use core::ops::{Add, Mul};

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use crate::{SpatialForce, SpatialInertia, SpatialMotion, SpatialTransform, rk4};

#[derive(Debug, Clone, Copy, IntoBytes, FromBytes, Immutable, KnownLayout)]
#[repr(C)]
pub struct Body {
    pub pos: SpatialTransform<f64>,
    pub vel: SpatialMotion<f64>,
    pub accel: SpatialMotion<f64>,
    pub inertia: SpatialInertia<f64>,
    pub force: SpatialForce<f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct DU {
    vel: SpatialMotion<f64>,
    accel: SpatialMotion<f64>,
    force: SpatialForce<f64>,
}

impl DU {
    /// The state derivative of `body` under a **world-frame** `force` (both the linear force
    /// and the torque), for a body whose `inertia_diag` is expressed along its principal axes.
    ///
    /// The rotational dynamics are the full Euler equations: the torque and the world-frame
    /// angular velocity are brought into the body frame, the gyroscopic term is subtracted
    /// (`I ω̇_b = τ_b − ω_b × I ω_b`), and the resulting acceleration is rotated back into the
    /// world frame (`ω_w = R ω_b ⇒ ω̇_w = R ω̇_b`, since `Ṙ ω_b = ω_w × ω_w = 0`).
    pub fn from_body_force(body: &Body, force: SpatialForce<f64>) -> Self {
        let q = body.pos.angular();
        let q_inv = q.inverse();
        let inertia = body.inertia.inertia_diag();
        let omega_b = q_inv * body.vel.angular();
        let torque_b = q_inv * force.torque();
        let ang_accel_b = (torque_b - omega_b.cross(&(inertia * omega_b))) / inertia;
        let accel = SpatialMotion::new(q * ang_accel_b, force.force() / body.inertia.mass());
        DU {
            vel: body.vel,
            accel,
            force,
        }
    }
}

impl Add<DU> for &'_ Body {
    type Output = Body;

    fn add(self, du: DU) -> Body {
        Body {
            pos: self.pos + du.vel,
            vel: self.vel + du.accel,
            accel: du.accel,
            inertia: self.inertia,
            force: du.force,
        }
    }
}

impl Add<DU> for DU {
    type Output = DU;

    fn add(self, du: DU) -> DU {
        DU {
            vel: self.vel + du.vel,
            accel: self.accel + du.accel,
            force: self.force,
        }
    }
}

impl Mul<&'_ DU> for f64 {
    type Output = DU;

    fn mul(self, du: &DU) -> DU {
        DU {
            vel: du.vel * self,
            accel: du.accel * self,
            force: du.force,
        }
    }
}

pub fn six_dof_rk4(dt: f64, body: Body, effector: impl Fn(&Body) -> SpatialForce<f64>) -> Body {
    rk4::<f64, Body, DU, _>(dt, &body, |body: &Body| -> DU {
        let force = effector(body);
        DU::from_body_force(body, force)
    })
}

#[cfg(test)]
mod tests {
    use crate::{Quaternion, SpatialForce, array};

    use super::*;

    #[test]
    fn test_hookes_law() {
        let mut body = Body {
            pos: SpatialTransform::new(Quaternion::identity(), array![1.0, 0.0, 0.0]),
            vel: SpatialMotion::zero(),
            accel: SpatialMotion::zero(),
            inertia: SpatialInertia::from_mass(1.0),
            force: SpatialForce::zero(),
        };
        let k = 1.0;
        for _ in 0..10 {
            body = six_dof_rk4(0.1, body, |body| {
                let force = body.pos.linear() * -k;
                SpatialForce::from_linear(force)
            });
        }
        assert_eq!(body.pos.linear(), array![0.540302967116884, 0.0, 0.0]);
    }

    #[test]
    fn torque_free_tumble_conserves_momentum_and_energy() {
        let inertia = array![3.0, 2.0, 1.0];
        let mut body = Body {
            pos: SpatialTransform::new(Quaternion::identity(), array![0.0, 0.0, 0.0]),
            vel: SpatialMotion::new(array![0.3, 0.2, 0.5], array![0.0, 0.0, 0.0]),
            accel: SpatialMotion::zero(),
            inertia: SpatialInertia::new(inertia, array![0.0, 0.0, 0.0], 1.0),
            force: SpatialForce::zero(),
        };
        let invariants = |body: &Body| {
            let q = body.pos.angular();
            let omega_b = q.inverse() * body.vel.angular();
            let l_b = body.inertia.inertia_diag() * omega_b;
            let ke = omega_b.dot(&l_b) * 0.5;
            let l_w = q * l_b;
            (l_w, ke)
        };
        let (l0, ke0) = invariants(&body);
        let mut omega_w_max_delta = 0.0f64;
        for _ in 0..2000 {
            body = six_dof_rk4(0.01, body, |_| SpatialForce::zero());
            let d = (body.vel.angular() - array![0.3, 0.2, 0.5]).norm();
            omega_w_max_delta = omega_w_max_delta.max(d);
        }
        let (l, ke) = invariants(&body);
        let l_err = (l - l0).norm();
        let l_mag = l0.norm();
        assert!(l_err / l_mag < 1e-5, "L_w drifted: {}", l_err / l_mag);
        assert!(
            (ke - ke0).abs() / ke0 < 1e-5,
            "KE drifted: {}",
            (ke - ke0).abs() / ke0
        );
        assert!(
            omega_w_max_delta > 0.05,
            "no precession: {omega_w_max_delta}"
        );
    }

    #[test]
    fn test_gravity() {
        let mut body = Body {
            pos: SpatialTransform::new(Quaternion::identity(), array![0.0, 0.0, 0.0]),
            vel: SpatialMotion::zero(),
            accel: SpatialMotion::zero(),
            inertia: SpatialInertia::from_mass(1.0),
            force: SpatialForce::zero(),
        };
        let g = 9.81;
        for _ in 0..20 {
            body = six_dof_rk4(0.1, body, |_| {
                let force = array![0.0, 0.0, -g];
                SpatialForce::from_linear(force)
            });
        }
        assert_eq!(body.pos.linear(), array![0.0, 0.0, -19.62]);
    }
}
