use metor_component::{AsVTable, Metadatatize};
use nox::{Const, Quaternion, Storage, Vector, array};
use zerocopy::{FromBytes, Immutable, IntoBytes};

/// Calculates the LQR control matrices for a yang LQR controller.
pub fn lqr_control_mats<S1, S2, S3, S4>(
    j: Vector<f64, 3, S1>,
    q_ang_vel: Vector<f64, 3, S2>,
    q_pos: Vector<f64, 3, S3>,
    r: Vector<f64, 3, S4>,
) -> (Vector<f64, 3>, Vector<f64, 3>)
where
    S1: Storage<f64, Const<3>>,
    S2: Storage<f64, Const<3>>,
    S3: Storage<f64, Const<3>>,
    S4: Storage<f64, Const<3>>,
{
    let k_diag = (q_pos / &r).sqrt();
    let d_diag = (q_ang_vel / r + j * &k_diag).sqrt();

    (d_diag, k_diag)
}

/// Computes control torque using the LQR controller.
pub fn control(
    att_est: Quaternion<f64>,
    ang_vel: Vector<f64, 3>,
    goal: Quaternion<f64>,
    d: Vector<f64, 3>,
    k: Vector<f64, 3>,
) -> Vector<f64, 3> {
    let error = (goal * att_est.inverse()).0;
    let [x, y, z, w] = error.into_buf();
    let sign = w.signum();
    let error: Vector<f64, 3> = array![x, y, z];

    let ang_vel_term = -1.0 * ang_vel * d;
    let error_term = sign * error * k;

    error_term + ang_vel_term
}

/// Yang LQR spacecraft attitude controller.
#[derive(Debug, Clone, Copy, AsVTable, IntoBytes, Immutable, Metadatatize, FromBytes)]
pub struct YangLQR {
    d: Vector<f64, 3>,
    k: Vector<f64, 3>,
}

impl YangLQR {
    pub fn new(
        j: Vector<f64, 3>,
        q_ang_vel: Vector<f64, 3>,
        q_pos: Vector<f64, 3>,
        r: Vector<f64, 3>,
    ) -> YangLQR {
        let (d, k) = lqr_control_mats(j, q_ang_vel, q_pos, r);
        YangLQR { d, k }
    }

    pub fn control(
        &self,
        att_est: Quaternion<f64>,
        ang_vel: Vector<f64, 3>,
        target: Quaternion<f64>,
    ) -> Vector<f64, 3> {
        control(att_est, ang_vel, target, self.d, self.k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx::assert_relative_eq;
    use nox::array;

    pub fn test_cubesat_gains() -> (Vector<f64, 3>, Vector<f64, 3>) {
        let j = array![15204079.70002, 14621352.61765, 6237758.3131] * 1e-9;
        let q = array![5.0, 5.0, 5.0];
        let r = array![8.0, 8.0, 8.0];

        lqr_control_mats(j, q, q, r)
    }

    #[test]
    fn test_lqr_control_mat() {
        let j = array![15204079.70002, 14621352.61765, 6237758.3131] * 1e-9;
        let q = array![5.0, 5.0, 5.0];
        let r = array![8.0, 8.0, 8.0];

        let (d, k) = lqr_control_mats(j, q, q, r);

        let expected_d = array![0.79813525, 0.7978466, 0.79368217];
        let expected_k = array![0.79056942, 0.79056942, 0.79056942];

        assert_relative_eq!(d, expected_d, epsilon = 1e-4);
        assert_relative_eq!(k, expected_k, epsilon = 1e-4);
    }

    #[test]
    fn test_control() {
        let att_est = Quaternion::identity();
        let ang_vel = array![0.1, -0.1, 0.3];
        let goal = Quaternion::from_axis_angle(array![0.0, 0.0, 1.0], 0.1);

        let (d, k) = test_cubesat_gains();

        let torque = control(att_est, ang_vel, goal, d, k);
        assert_relative_eq!(
            torque,
            array![
                -0.07981352519433647,
                0.15956931963081875,
                -0.19864202695933386
            ]
        )
    }
}
