use approx::assert_relative_eq;
use core::f64::consts::FRAC_PI_4;
use nox::array;

use super::*;

type M3 = Matrix3<f64>;

/// A deterministic splitmix64 stream of uniform samples in [-1, 1).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn unit(&mut self) -> V3 {
        loop {
            let v: V3 = array![self.next(), self.next(), self.next()];
            let n = v.norm();
            if n > 0.1 && n <= 1.0 {
                return v * (1.0 / n);
            }
        }
    }

    fn quat(&mut self) -> Quat {
        loop {
            let q: Vector<f64, 4> = array![self.next(), self.next(), self.next(), self.next()];
            let n = q.norm();
            if n > 0.1 && n <= 1.0 {
                return Quaternion(q * (1.0 / n));
            }
        }
    }
}

fn filter() -> State {
    State::new(
        array![0.01, 0.01, 0.01],
        array![0.01, 0.01, 0.01],
        1.0 / 120.0,
    )
}

fn obs(q: Quat, reference: V3, sigma: f64) -> VectorObs {
    VectorObs {
        body: q.inverse() * reference,
        reference,
        sigma,
    }
}

fn max_abs(m: M6) -> f64 {
    m.as_slice().iter().fold(0.0, |a, x| a.max(x.abs()))
}

fn theta_variance(p: &M6, axis: V3) -> f64 {
    let p_tt: M3 = p.fixed_slice(&[0, 0]);
    axis.dot(&p_tt.dot(&axis))
}

fn run_test_mekf_sequence(
    mut step: impl FnMut(State, [V3; 2], [V3; 2]) -> State,
    mut check: impl FnMut(&Quat, &State),
) {
    let ref_a = array![0.0, 1.0, 0.0];
    let ref_b = array![1.0, 0.0, 0.0];
    let mut q: Quat = Quaternion::from_axis_angle(Vector::z_axis(), FRAC_PI_4);
    let mut state = filter();
    for i in 0..300 {
        if i >= 180 {
            q = q.integrate_body(array![1.0 / 120.0, 0.0, 0.0]);
            state.omega = array![1.0, 0.0, 0.0];
        } else {
            state.omega = Default::default();
        }
        let body = [ref_a, ref_b].map(|r| (q.inverse() * r).normalize());
        state = step(state, body, [ref_a, ref_b]);
        check(&q, &state);
    }
}

#[test]
fn test_calculate_covariance() {
    #[rustfmt::skip]
    let expected_q = array![
        [8.33352623e-07, 0.00000000e+00, 0.00000000e+00, 3.47222222e-09, 0.00000000e+00, 0.00000000e+00,],
        [0.00000000e+00, 8.33352623e-07, 0.00000000e+00, 0.00000000e+00, 3.47222222e-09, 0.00000000e+00,],
        [0.00000000e+00, 0.00000000e+00, 8.33352623e-07, 0.00000000e+00, 0.00000000e+00, 3.47222222e-09,],
        [3.47222222e-09, 0.00000000e+00, 0.00000000e+00, 8.33333333e-07, 0.00000000e+00, 0.00000000e+00,],
        [0.00000000e+00, 3.47222222e-09, 0.00000000e+00, 0.00000000e+00, 8.33333333e-07, 0.00000000e+00,],
        [0.00000000e+00, 0.00000000e+00, 3.47222222e-09, 0.00000000e+00, 0.00000000e+00, 8.33333333e-07,],
    ];
    let q = calculate_covariance(
        array![0.01, 0.01, 0.01],
        array![0.01, 0.01, 0.01],
        1.0 / 120.0,
    );
    assert_relative_eq!(q, expected_q, epsilon = 1e-5);
}

#[test]
fn test_propagate_state_covariance() {
    let yqy = array![
        [8.33352623e-07, 0.0, 0.0, -3.4722e-09, 0.0, 0.0],
        [0.0, 8.33352623e-07, 0.0, 0.0, -3.4722e-09, 0.0],
        [0.0, 0.0, 8.33352623e-07, 0.0, 0.0, -3.4722e-09],
        [-3.4722e-09, 0.0, 0.0, 8.3333e-07, 0.0, 0.0],
        [0.0, -3.4722e-09, 0.0, 0.0, 8.3333e-07, 0.0],
        [0.0, 0.0, -3.4722e-09, 0.0, 0.0, 8.3333e-07]
    ];
    let out = propagate_state_covariance(Matrix::eye(), array![1.0, 0.0, 0.0], yqy, 1.0 / 120.0);
    #[rustfmt::skip]
    let expected = array![[ 1.00007028e+00,  0.00000000e+00,  0.00000000e+00,
        -8.33333681e-03,  0.00000000e+00,  0.00000000e+00],
    [ 0.00000000e+00,  1.00007028e+00,  5.55768107e-19,
        0.00000000e+00, -8.33324036e-03, -3.47220213e-05],
    [ 0.00000000e+00,  5.55768107e-19,  1.00007028e+00,
        0.00000000e+00,  3.47220213e-05, -8.33324036e-03],
    [-8.33333681e-03,  0.00000000e+00,  0.00000000e+00,
        1.00000083e+00,  0.00000000e+00,  0.00000000e+00],
    [ 0.00000000e+00, -8.33324036e-03,  3.47220213e-05,
        0.00000000e+00,  1.00000083e+00,  0.00000000e+00],
    [ 0.00000000e+00, -3.47220213e-05, -8.33324036e-03,
        0.00000000e+00,  0.00000000e+00,  1.00000083e+00]];
    assert_relative_eq!(out, expected, epsilon = 1e-6);
}

#[test]
fn test_propagate_quaternion() {
    let q = propagate_quaternion(Quaternion::identity(), array![1.0, 0.0, 0.0], 1.0 / 60.0);
    assert_relative_eq!(
        q.0,
        array![0.00833324, 0., 0., 0.99996528],
        epsilon = 1e-5
    );
}

#[test]
fn test_mekf() {
    #[rustfmt::skip]
    let expected_yqy = array![
        [8.33352623e-07, 0.0, 0.0, -3.4722e-09, 0.0, 0.0],
        [0.0, 8.33352623e-07, 0.0, 0.0, -3.4722e-09, 0.0],
        [0.0, 0.0, 8.33352623e-07, 0.0, 0.0, -3.4722e-09],
        [-3.4722e-09, 0.0, 0.0, 8.3333e-07, 0.0, 0.0],
        [0.0, -3.4722e-09, 0.0, 0.0, 8.3333e-07, 0.0],
        [0.0, 0.0, -3.4722e-09, 0.0, 0.0, 8.3333e-07]
    ];
    assert_relative_eq!(filter().yqy, expected_yqy, epsilon = 1e-4);
    let mut step = 0;
    run_test_mekf_sequence(
        |s, body, refs| s.estimate_attitude(body, refs, [0.03, 0.03]),
        |q, s| {
            step += 1;
            if step == 180 || step == 300 {
                assert_relative_eq!(s.q_hat.0, q.0, epsilon = 1e-3);
            }
            if step == 300 {
                assert_relative_eq!(s.b_hat, V3::zeros(), epsilon = 1e-2);
            }
        },
    );
}

#[test]
fn test_quaternion_convention() {
    let mut rng = Rng(7);
    for _ in 0..100 {
        let q = rng.quat();
        let r = rng.unit();
        let [x, y, z, w] = q.0.into_buf();
        let rot = [
            [
                1.0 - 2.0 * (y * y + z * z),
                2.0 * (x * y - z * w),
                2.0 * (x * z + y * w),
            ],
            [
                2.0 * (x * y + z * w),
                1.0 - 2.0 * (x * x + z * z),
                2.0 * (y * z - x * w),
            ],
            [
                2.0 * (x * z - y * w),
                2.0 * (y * z + x * w),
                1.0 - 2.0 * (x * x + y * y),
            ],
        ];
        let rv = r.into_buf();
        let rot_t_r: [f64; 3] = core::array::from_fn(|i| (0..3).map(|j| rot[j][i] * rv[j]).sum());
        assert_relative_eq!(
            (q.inverse() * r).as_slice(),
            rot_t_r.as_slice(),
            epsilon = 1e-14
        );

        let d_alpha: V3 = rng.unit() * 1e-4;
        let half: V3 = d_alpha * 0.5;
        let angle = half.norm();
        let [ex, ey, ez] = (half * (angle.sin() / angle)).parts();
        let exp = Quaternion::new(angle.cos(), ex, ey, ez);
        let q_next = q.integrate_body(d_alpha);
        let dq = (q_next.0 - (q * exp).0).norm();
        assert!(dq < 1e-7, "integrate_body is not q ⊗ exp(δα/2): {dq}");

        let b = q.inverse() * r;
        let b_next = q_next.inverse() * r;
        let predicted = b + b.skew().dot(&d_alpha);
        let err = (b_next - predicted).norm();
        assert!(err < 1e-7, "body vector moved off [b×]δα: {err}");
    }
}

#[test]
fn empty_update_is_a_no_op() {
    let mut s = filter();
    s.q_hat = Rng(3).quat();
    let before = s.clone();
    assert_eq!(s.update_vectors(&[], 13.8), UpdateCounts::default());
    assert_eq!(s.q_hat.0, before.q_hat.0);
    assert_eq!(s.p, before.p);
}

#[test]
fn many_tight_vectors_keep_p_symmetric_positive_definite() {
    let mut rng = Rng(11);
    let truth = rng.quat();
    let boresight: V3 = array![0.0, 0.0, 1.0];
    let stars: [VectorObs; 32] = core::array::from_fn(|_| {
        let b = (boresight + rng.unit() * 0.17).normalize();
        VectorObs {
            body: b,
            reference: truth * b,
            sigma: 3e-5,
        }
    });
    let mut s = filter();
    s.q_hat = truth * Quaternion::from_axis_angle(rng.unit(), 1f64.to_radians());
    for step in 0..313 {
        s.omega = V3::zeros();
        s.propagate();
        let u = s.update_vectors(&stars, f64::INFINITY);
        assert_eq!(u.used, 32, "step {step}");
        let asym = max_abs(s.p - s.p.transpose());
        assert!(
            asym <= 1e-15 * max_abs(s.p),
            "step {step}: asymmetry {asym}"
        );
        assert!(
            s.p.try_cholesky().is_ok(),
            "step {step}: P not positive definite"
        );
    }
    let err = s.q_hat.angular_distance(&truth);
    assert!(err < 1e-6, "attitude error {err}");
}

#[test]
fn one_vector_leaves_its_own_axis_at_prior() {
    let mut rng = Rng(5);
    let truth = rng.quat();
    let mut s = filter();
    s.q_hat = truth;
    let b = rng.unit();
    let u = s.update_vectors(&[obs(truth, truth * b, 3e-5)], f64::INFINITY);
    assert_eq!(u, UpdateCounts { used: 1, gated: 0 });
    assert_relative_eq!(theta_variance(&s.p, b), 1.0, epsilon = 1e-9);
    let across = b.cross(&rng.unit()).normalize();
    assert!(theta_variance(&s.p, across) < 1e-8);
}

fn converged() -> (State, Quat, [V3; 2]) {
    let mut rng = Rng(9);
    let truth = rng.quat();
    let refs = [rng.unit(), rng.unit()];
    let mut s = filter();
    s.q_hat = truth;
    for _ in 0..50 {
        s.omega = V3::zeros();
        s.propagate();
        s.update_vectors(&refs.map(|r| obs(truth, r, 1e-3)), 13.8);
    }
    (s, truth, refs)
}

#[test]
fn gate_rejects_outlier_and_keeps_inlier() {
    let (mut s, truth, refs) = converged();
    let good = obs(truth, refs[0], 1e-3);
    let off_axis = good.body.cross(&refs[1]).normalize();
    let five_deg = Quaternion::from_axis_angle(off_axis, 5f64.to_radians());
    let outlier = VectorObs {
        body: five_deg * good.body,
        ..good
    };
    let before = s.clone();
    assert_eq!(
        s.update_vectors(&[outlier], 13.8),
        UpdateCounts { used: 0, gated: 1 }
    );
    assert_eq!(s.q_hat.0, before.q_hat.0);
    assert_eq!(s.p, before.p);

    let mut pair = s.clone();
    assert_eq!(
        pair.update_vectors(&[outlier, good], 13.8),
        UpdateCounts { used: 1, gated: 1 }
    );
    let other = obs(truth, refs[1], 1e-3);
    assert_eq!(
        s.update_vectors(&[outlier, good, other], 13.8),
        UpdateCounts { used: 2, gated: 1 }
    );
    let err = s.q_hat.angular_distance(&truth);
    assert!(err < 1e-3, "attitude error {err}");
}

#[test]
fn half_frame_floor_rounds_up() {
    let mut rng = Rng(41);
    let truth: Quat = Quaternion::from_axis_angle(rng.unit(), 1.0);
    let mut s = filter();
    s.q_hat = truth;
    s.update_vectors(&noisy_star_field(&mut rng, truth, 3e-5), 13.8);
    let frame = |outliers: usize, rng: &mut Rng| {
        let mut stars = noisy_star_field(rng, truth, 3e-5);
        for st in stars.iter_mut().take(outliers) {
            st.body = Quaternion::from_axis_angle(V3::x_axis(), 0.01) * st.body;
        }
        stars
    };
    let mut two = s.clone();
    let counts = two.update_vectors(&frame(2, &mut rng)[..5], 13.8);
    assert_eq!(counts, UpdateCounts { used: 3, gated: 2 });
    let mut three = s.clone();
    let counts = three.update_vectors(&frame(3, &mut rng)[..5], 13.8);
    assert_eq!(counts, UpdateCounts { used: 0, gated: 5 });
}

#[test]
fn ungated_outlier_is_fused() {
    let (mut s, truth, refs) = converged();
    let mut outlier = obs(truth, refs[0], 1e-3);
    outlier.body = (outlier.body + array![0.1, 0.0, 0.0]).normalize();
    let u = s.update_vectors(&[outlier], f64::INFINITY);
    assert_eq!(u, UpdateCounts { used: 1, gated: 0 });
}

#[test]
fn invalid_observations_are_gated_not_fused() {
    let (mut s, truth, refs) = converged();
    let good = obs(truth, refs[0], 1e-3);
    let nan: V3 = array![f64::NAN, 0.0, 0.0];
    let bad = [
        VectorObs { body: nan, ..good },
        VectorObs {
            reference: nan,
            ..good
        },
        VectorObs {
            sigma: f64::NAN,
            ..good
        },
        VectorObs { sigma: 0.0, ..good },
        VectorObs {
            sigma: -1e-3,
            ..good
        },
    ];
    let before = s.clone();
    let u = s.update_vectors(&bad, f64::INFINITY);
    assert_eq!(u, UpdateCounts { used: 0, gated: 5 });
    assert!(!s.is_non_finite());
    assert_eq!(s.q_hat.0, before.q_hat.0);
    assert_eq!(s.p, before.p);
}

#[test]
fn gate_ignores_radial_error() {
    let (mut s, truth, refs) = converged();
    let mut long = obs(truth, refs[0], 1e-3);
    long.body = long.body * 1.5;
    assert_eq!(
        s.update_vectors(&[long], 13.8),
        UpdateCounts { used: 1, gated: 0 }
    );
}

fn star_field(rng: &mut Rng, truth: Quat) -> [VectorObs; 32] {
    core::array::from_fn(|_| {
        let b = (array![0.0, 0.0, 1.0] + rng.unit() * 0.17).normalize();
        VectorObs {
            body: b,
            reference: truth * b,
            sigma: 3e-5,
        }
    })
}

fn noisy_star_field(rng: &mut Rng, truth: Quat, sigma: f64) -> [VectorObs; 32] {
    let mut stars = star_field(rng, truth);
    for s in &mut stars {
        let n = rng.unit() * sigma;
        s.body = (s.body + n - s.body * s.body.dot(&n)).normalize();
        s.sigma = sigma;
    }
    stars
}

#[test]
fn prior_four_sigma_off_still_fuses() {
    let mut rng = Rng(31);
    let truth: Quat = Quaternion::from_axis_angle(rng.unit(), 1.0);
    let mut s = filter();
    s.q_hat = truth;
    s.update_vectors(&noisy_star_field(&mut rng, truth, 3e-5), 13.8);
    s.omega = V3::zeros();
    s.propagate();
    let axis = V3::x_axis();
    let sigma_x = s.p.into_buf()[0][0].sqrt();
    s.q_hat = s.q_hat * Quaternion::from_axis_angle(axis, 4.0 * sigma_x);
    let counts = s.update_vectors(&noisy_star_field(&mut rng, truth, 3e-5), 13.8);
    assert_eq!(counts, UpdateCounts { used: 32, gated: 0 });
}

#[test]
fn one_outlier_in_a_frame_is_dropped() {
    let mut rng = Rng(37);
    let truth: Quat = Quaternion::from_axis_angle(rng.unit(), 1.0);
    let mut s = filter();
    s.q_hat = truth;
    s.update_vectors(&noisy_star_field(&mut rng, truth, 3e-5), 13.8);
    let mut stars = noisy_star_field(&mut rng, truth, 3e-5);
    stars[9].body = Quaternion::from_axis_angle(V3::y_axis(), 0.01) * stars[9].body;
    let counts = s.update_vectors(&stars, 13.8);
    assert_eq!(counts, UpdateCounts { used: 31, gated: 1 });
    let err = s.q_hat.angular_distance(&truth);
    assert!(err < 1e-4, "{err}");
}
