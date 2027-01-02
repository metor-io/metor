//! Comprehensive linear algebra test suite for `nox`:
//! - Full battery of fixed, dynamic, and mixed dimensions (`f64` and `f32`)
//! - Owned (`Array`), borrowed (`ArrayRef`/`ArrayView`), and mutable (`ArrayMut`/`ArrayViewMut`) storage
//! - Differential testing against `nalgebra`
//! - Off-nominal floating-point inputs (`NaN`, `±Inf`, `-0.0`, zero vectors, pivoting, ill-conditioned)
//! - Error modes (`SingularMatrix`, `Cholesky`, `NonSquareMatrix`, `NonFinite`, `InvalidConcatDims`, shape mismatches)

use approx::{assert_abs_diff_eq, assert_relative_eq};
use nalgebra as na;
use nox::{
    Array, ArrayMut, ArrayRef, ArrayView, ArrayViewExt, ArrayViewMut, Const, Dyn, Error, MRP,
    Matrix, Matrix3, MatrixMut, MatrixRef, Quaternion, Vector, Vector3, VectorMut, VectorRef,
    array,
};
use smallvec::smallvec;

// ---------------------------------------------------------------------------
// Deterministic PRNG & nalgebra conversion helpers
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[-1.0, 1.0)`.
    fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn f32(&mut self) -> f32 {
        self.f64() as f32
    }

    fn vec_f64(&mut self, n: usize) -> Vec<f64> {
        (0..n).map(|_| self.f64()).collect()
    }

    fn vec_f32(&mut self, n: usize) -> Vec<f32> {
        (0..n).map(|_| self.f32()).collect()
    }

    /// Builds a well-conditioned symmetric positive definite `n × n` matrix `A^T A + n*I` (row-major).
    fn spd_f64(&mut self, n: usize) -> Vec<f64> {
        let a = na::DMatrix::from_row_slice(n, n, &self.vec_f64(n * n));
        let spd = a.transpose() * &a + na::DMatrix::<f64>::identity(n, n) * (n as f64);
        dmat_to_row_major(&spd)
    }

    fn spd_f32(&mut self, n: usize) -> Vec<f32> {
        let a = na::DMatrix::from_row_slice(n, n, &self.vec_f32(n * n));
        let spd = a.transpose() * &a + na::DMatrix::<f32>::identity(n, n) * (n as f32);
        dmat_to_row_major(&spd)
    }

    /// Builds a well-conditioned general invertible `n × n` matrix (diagonally shifted).
    fn invertible_f64(&mut self, n: usize) -> Vec<f64> {
        let mut data = self.vec_f64(n * n);
        for i in 0..n {
            data[i * n + i] += (n as f64) + 1.5;
        }
        data
    }

    fn invertible_f32(&mut self, n: usize) -> Vec<f32> {
        let mut data = self.vec_f32(n * n);
        for i in 0..n {
            data[i * n + i] += (n as f32) + 1.5;
        }
        data
    }

    fn unit_vec3(&mut self) -> [f64; 3] {
        loop {
            let v = [self.f64(), self.f64(), self.f64()];
            let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if n > 0.1 {
                return [v[0] / n, v[1] / n, v[2] / n];
            }
        }
    }
}

fn dmat_to_row_major<T: Copy + na::Scalar>(m: &na::DMatrix<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(m.nrows() * m.ncols());
    for r in 0..m.nrows() {
        for c in 0..m.ncols() {
            out.push(m[(r, c)]);
        }
    }
    out
}

fn dyn_mat_f64(rows: usize, cols: usize, data: Vec<f64>) -> Array<f64, (Dyn, Dyn)> {
    Array::from_shape_vec(smallvec![rows, cols], data)
        .unwrap()
        .cast_dyn()
}

fn dyn_mat_f32(rows: usize, cols: usize, data: Vec<f32>) -> Array<f32, (Dyn, Dyn)> {
    Array::from_shape_vec(smallvec![rows, cols], data)
        .unwrap()
        .cast_dyn()
}

fn dyn_vec_f64(data: Vec<f64>) -> Array<f64, Dyn> {
    let n = data.len();
    Array::from_shape_vec(smallvec![n], data).unwrap()
}

fn assert_slices_close_f64(actual: &[f64], expected: &[f64], eps: f64) {
    assert_eq!(actual.len(), expected.len());
    for (&a, &b) in actual.iter().zip(expected.iter()) {
        assert_relative_eq!(a, b, epsilon = eps, max_relative = eps);
    }
}

// ---------------------------------------------------------------------------
// 1. Vector operations vs nalgebra (fixed dims, Dyn, ArrayRef/ArrayMut, f64/f32)
// ---------------------------------------------------------------------------

macro_rules! test_fixed_vector_suite {
    ($fn_name:ident, $ty:ty, $rng_method:ident, $eps:expr, [$($n:literal),+]) => {
        #[test]
        fn $fn_name() {
            let mut rng = Rng(0x1234_5678);
            $(
                {
                    let a_raw: [$ty; $n] = core::array::from_fn(|_| rng.$rng_method());
                    let b_raw: [$ty; $n] = core::array::from_fn(|_| rng.$rng_method());
                    let s: $ty = rng.$rng_method();

                    let a = Vector::<$ty, $n>::from_buf(a_raw);
                    let b = Vector::<$ty, $n>::from_buf(b_raw);
                    let na_a = na::SVector::<$ty, $n>::from_column_slice(&a_raw);
                    let na_b = na::SVector::<$ty, $n>::from_column_slice(&b_raw);

                    // dot (owned, ref, mut)
                    let mut b_mut_buf = b_raw;
                    let b_mut = VectorMut::from(&mut b_mut_buf);
                    let expected_dot = na_a.dot(&na_b);
                    assert_relative_eq!(a.dot(&b), expected_dot, epsilon = $eps, max_relative = $eps);
                    assert_relative_eq!(a.as_ref().dot(&b.as_ref()), expected_dot, epsilon = $eps, max_relative = $eps);
                    assert_relative_eq!(a.as_ref().dot(&b_mut), expected_dot, epsilon = $eps, max_relative = $eps);

                    // norm_squared, norm, normalize
                    assert_relative_eq!(a.norm_squared(), na_a.norm_squared(), epsilon = $eps, max_relative = $eps);
                    assert_relative_eq!(a.norm(), na_a.norm(), epsilon = $eps, max_relative = $eps);
                    assert_relative_eq!(a.as_ref().norm(), na_a.norm(), epsilon = $eps, max_relative = $eps);
                    if na_a.norm() > 1e-4 as $ty {
                        let norm_a = a.normalize();
                        let na_norm_a = na_a.normalize();
                        for i in 0..$n {
                            assert_relative_eq!(norm_a[i], na_norm_a[i], epsilon = $eps, max_relative = $eps);
                        }
                    }

                    // elementwise add, sub, neg, scalar mul/div, in-place assign
                    let sum = a + b;
                    let diff = a.as_ref() - b.as_ref();
                    let scaled = s * a.as_ref();
                    let neg = -a.as_ref();
                    for i in 0..$n {
                        assert_relative_eq!(sum[i], (na_a + na_b)[i], epsilon = $eps);
                        assert_relative_eq!(diff[i], (na_a - na_b)[i], epsilon = $eps);
                        assert_relative_eq!(scaled[i], (s * na_a)[i], epsilon = $eps);
                        assert_relative_eq!(neg[i], (-na_a)[i], epsilon = $eps);
                    }

                    let mut acc_buf = a_raw;
                    let mut acc = VectorMut::from(&mut acc_buf);
                    acc += b.as_ref();
                    assert_eq!(acc, sum);
                    acc -= b;
                    for i in 0..$n {
                        assert_relative_eq!(acc[i], a[i], epsilon = $eps);
                    }
                    acc *= s;
                    for i in 0..$n {
                        assert_relative_eq!(acc[i], scaled[i], epsilon = $eps);
                    }
                }
            )+
        }
    };
}

test_fixed_vector_suite!(
    vector_ops_vs_nalgebra_f64,
    f64,
    f64,
    1e-12,
    [1, 2, 3, 4, 5, 7, 16, 32]
);
test_fixed_vector_suite!(
    vector_ops_vs_nalgebra_f32,
    f32,
    f32,
    1e-5,
    [1, 2, 3, 4, 5, 7, 16, 32]
);

#[test]
fn vector3_cross_and_skew_vs_nalgebra() {
    let mut rng = Rng(0x55aa);
    for _ in 0..50 {
        let a_raw = [rng.f64(), rng.f64(), rng.f64()];
        let b_raw = [rng.f64(), rng.f64(), rng.f64()];
        let a = Vector3::from_buf(a_raw);
        let b = Vector3::from_buf(b_raw);
        let na_a = na::Vector3::from(a_raw);
        let na_b = na::Vector3::from(b_raw);

        let cross = a.cross(&b);
        let cross_ref = a.as_ref().cross(&b.as_ref());
        let skew_dot = a.skew().dot(&b);
        let na_cross = na_a.cross(&na_b);

        assert_slices_close_f64(cross.as_slice(), na_cross.as_slice(), 1e-14);
        assert_eq!(cross, cross_ref);
        assert_slices_close_f64(skew_dot.as_slice(), na_cross.as_slice(), 1e-14);
        // Anti-symmetry & orthogonality
        assert_slices_close_f64(b.cross(&a).as_slice(), (-cross).as_slice(), 1e-14);
        assert_abs_diff_eq!(cross.dot(&a), 0.0, epsilon = 1e-14);
        assert_abs_diff_eq!(cross.dot(&b), 0.0, epsilon = 1e-14);
        // Skew matrix is skew-symmetric: S^T == -S
        assert_eq!(a.skew().transpose(), -a.skew());
    }
}

#[test]
fn outer_product_fixed_dyn_and_mixed_vs_nalgebra() {
    let mut rng = Rng(0x7777);

    // Fixed (3) x (5) -> (3, 5)
    let a_raw: [f64; 3] = core::array::from_fn(|_| rng.f64());
    let b_raw: [f64; 5] = core::array::from_fn(|_| rng.f64());
    let a = Vector::from_buf(a_raw);
    let b = Vector::from_buf(b_raw);
    let expected =
        na::DVector::from_column_slice(&a_raw) * na::DVector::from_column_slice(&b_raw).transpose();
    let expected_rm = dmat_to_row_major(&expected);

    assert_slices_close_f64(a.outer(&b).as_slice(), &expected_rm, 1e-14);
    assert_slices_close_f64(
        a.as_ref().outer(&b.as_ref()).as_slice(),
        &expected_rm,
        1e-14,
    );

    // Mixed: Const<3> x Dyn(5) -> (Const<3>, Dyn)
    let b_dyn = dyn_vec_f64(b_raw.to_vec());
    let mixed1: Array<f64, (Const<3>, Dyn)> = a.outer(&b_dyn);
    assert_eq!(mixed1.shape(), &[3, 5]);
    assert_slices_close_f64(mixed1.as_slice(), &expected_rm, 1e-14);

    // Mixed: Dyn(3) x Const<5> -> (Dyn, Const<5>)
    let a_dyn = dyn_vec_f64(a_raw.to_vec());
    let mixed2: Array<f64, (Dyn, Const<5>)> = a_dyn.outer(&b);
    assert_eq!(mixed2.shape(), &[3, 5]);
    assert_slices_close_f64(mixed2.as_slice(), &expected_rm, 1e-14);

    // Dynamic: Dyn(4) x Dyn(6) via ArrayView -> ArrayRef
    let u = rng.vec_f64(4);
    let v = rng.vec_f64(6);
    let u_ref = ArrayRef::from(ArrayView::from_buf_shape_unchecked(&u, &[4]));
    let v_ref = ArrayRef::from(ArrayView::from_buf_shape_unchecked(&v, &[6]));
    let dyn_out: Array<f64, (Dyn, Dyn)> = u_ref.outer(&v_ref);
    let na_outer =
        na::DVector::from_column_slice(&u) * na::DVector::from_column_slice(&v).transpose();
    assert_eq!(dyn_out.shape(), &[4, 6]);
    assert_slices_close_f64(dyn_out.as_slice(), &dmat_to_row_major(&na_outer), 1e-14);
}

// ---------------------------------------------------------------------------
// 2. Matrix multiplication (dot) across a full battery of dimensions
// ---------------------------------------------------------------------------

macro_rules! test_fixed_matmul_cases {
    ($fn_name:ident, $ty:ty, $rng_method:ident, $eps:expr, [$(($m:literal, $k:literal, $n:literal)),+ $(,)?]) => {
        #[test]
        fn $fn_name() {
            let mut rng = Rng(0xbeef_cafe);
            $(
                {
                    let a_buf: [[$ty; $k]; $m] =
                        core::array::from_fn(|_| core::array::from_fn(|_| rng.$rng_method()));
                    let b_buf: [[$ty; $n]; $k] =
                        core::array::from_fn(|_| core::array::from_fn(|_| rng.$rng_method()));
                    let a = Matrix::<$ty, $m, $k>::from_buf(a_buf);
                    let b = Matrix::<$ty, $k, $n>::from_buf(b_buf);

                    let na_a = na::DMatrix::from_row_slice($m, $k, a.as_slice());
                    let na_b = na::DMatrix::from_row_slice($k, $n, b.as_slice());
                    let na_c = &na_a * &na_b;
                    let expected = dmat_to_row_major(&na_c);

                    let c = a.dot(&b);
                    let c_ref = a.as_ref().dot(&b.as_ref());
                    assert_eq!(c.shape(), &[$m, $n]);
                    assert_eq!(c, c_ref);
                    for (&act, &exp) in c.as_slice().iter().zip(expected.iter()) {
                        assert_relative_eq!(act, exp, epsilon = $eps, max_relative = $eps);
                    }

                    // Also test Mat * Vec
                    let v_buf: [$ty; $k] = core::array::from_fn(|_| rng.$rng_method());
                    let v = Vector::<$ty, $k>::from_buf(v_buf);
                    let na_v = na::DVector::from_column_slice(&v_buf);
                    let mv = a.dot(&v);
                    let mv_ref = a.as_ref().dot(&v.as_ref());
                    let na_mv = &na_a * &na_v;
                    assert_eq!(mv, mv_ref);
                    for (&act, &exp) in mv.as_slice().iter().zip(na_mv.as_slice().iter()) {
                        assert_relative_eq!(act, exp, epsilon = $eps, max_relative = $eps);
                    }
                }
            )+
        }
    };
}

test_fixed_matmul_cases!(
    matmul_fixed_battery_f64,
    f64,
    f64,
    1e-12,
    [
        (1, 1, 1),
        (1, 4, 1),
        (4, 1, 4),
        (2, 2, 2),
        (2, 3, 4),
        (3, 2, 5),
        (3, 3, 3),
        (3, 6, 3),
        (6, 3, 6),
        (4, 4, 4),
        (4, 7, 2),
        (5, 5, 5),
        (6, 6, 6),
        (10, 10, 10),
        (16, 16, 16),
    ]
);

test_fixed_matmul_cases!(
    matmul_fixed_battery_f32,
    f32,
    f32,
    1e-4,
    [
        (1, 1, 1),
        (1, 4, 1),
        (2, 3, 4),
        (3, 3, 3),
        (4, 4, 4),
        (6, 3, 5),
        (8, 8, 8),
        (12, 12, 12),
    ]
);

/// nalgebra multiplies integers too, at a width where none overflow.
#[test]
fn matmul_integers_vs_nalgebra() {
    let mut rng = Rng(0x1234_5678);
    for (m, k, n) in [
        (1, 1, 1),
        (1, 5, 1),
        (5, 1, 5),
        (2, 3, 4),
        (8, 4, 9),
        (12, 12, 12),
    ] {
        let mut data =
            |len| -> Vec<i32> { (0..len).map(|_| rng.next_u64() as i8 as i32).collect() };
        let (a, b, v) = (data(m * k), data(k * n), data(k));
        let na_a = na::DMatrix::from_row_slice(m, k, &a);
        let na_v = na::DVector::from_column_slice(&v);
        let product = &na_a * na::DMatrix::from_row_slice(k, n, &b);
        let a = Array::<i32, Dyn>::from_shape_vec(smallvec![m, k], a).unwrap();
        let b = Array::<i32, Dyn>::from_shape_vec(smallvec![k, n], b).unwrap();
        let v = Array::<i32, Dyn>::from_shape_vec(smallvec![k], v).unwrap();
        // nalgebra stores columns, so its transpose has our order.
        assert_eq!(a.dot(&b).as_slice(), product.transpose().as_slice());
        assert_eq!(a.dot(&v).as_slice(), (&na_a * &na_v).as_slice());
        assert_eq!(v.dot(&v).as_slice(), [na_v.dot(&na_v)]);
    }
}

#[test]
fn dot_of_integers_wraps() {
    let (a, b) = (array![100_i8, 100], array![1_i8, 1]);
    assert_eq!(a.dot(&b), -56);
    let m = Matrix::<i8, 2, 2>::from([[100, 100], [-128, -1]]);
    assert_eq!(m.dot(&b).into_buf(), [-56, 127]);
    assert_eq!(m.dot(&m).into_buf(), [[16, -84], [-128, 1]]);
}

#[test]
fn matmul_dynamic_and_mixed_dims_vs_nalgebra() {
    let mut rng = Rng(0xcafe_babe);
    let shapes = [
        (1, 1, 1),
        (1, 5, 1),
        (5, 1, 5),
        (2, 3, 4),
        (3, 3, 3),
        (4, 7, 5),
        (8, 4, 9),
        (12, 12, 12),
    ];

    for (m, k, n) in shapes {
        let a_data = rng.vec_f64(m * k);
        let b_data = rng.vec_f64(k * n);
        let v_data = rng.vec_f64(k);

        let na_a = na::DMatrix::from_row_slice(m, k, &a_data);
        let na_b = na::DMatrix::from_row_slice(k, n, &b_data);
        let na_v = na::DVector::from_column_slice(&v_data);
        let expected_mm = dmat_to_row_major(&(&na_a * &na_b));
        let expected_mv = (&na_a * &na_v).as_slice().to_vec();

        // (Dyn, Dyn) * (Dyn, Dyn) and via ArrayRef
        let a = dyn_mat_f64(m, k, a_data.clone());
        let b = dyn_mat_f64(k, n, b_data.clone());
        let v = dyn_vec_f64(v_data.clone());
        assert_slices_close_f64(a.dot(&b).as_slice(), &expected_mm, 1e-12);
        assert_slices_close_f64(a.as_ref().dot(&b.as_ref()).as_slice(), &expected_mm, 1e-12);
        assert_slices_close_f64(a.dot(&v).as_slice(), &expected_mv, 1e-12);

        // Dyn * Dyn (2D*2D, 2D*1D, 1D*1D)
        let a_dyn: Array<f64, Dyn> = Array::from_shape_vec(smallvec![m, k], a_data).unwrap();
        let b_dyn: Array<f64, Dyn> = Array::from_shape_vec(smallvec![k, n], b_data).unwrap();
        let c_dyn = a_dyn.dot(&b_dyn);
        assert_eq!(c_dyn.shape(), &[m, n]);
        assert_slices_close_f64(c_dyn.as_slice(), &expected_mm, 1e-12);

        let mv_dyn = a_dyn.dot(&v);
        assert_eq!(mv_dyn.shape(), &[m]);
        assert_slices_close_f64(mv_dyn.as_slice(), &expected_mv, 1e-12);

        let u_data = rng.vec_f64(k);
        let u = dyn_vec_f64(u_data.clone());
        let vv_dyn = v.dot(&u);
        assert_eq!(vv_dyn.shape(), &[] as &[usize]);
        let na_u = na::DVector::from_column_slice(&u_data);
        assert_relative_eq!(vv_dyn.as_slice()[0], na_v.dot(&na_u), epsilon = 1e-12);
    }

    // Mixed static/dynamic: (Dyn, Const<3>) * (Const<3>, Dyn) -> (Dyn, Dyn)
    let a_raw = rng.vec_f64(5 * 3);
    let b_raw = rng.vec_f64(3 * 4);
    let a_mix: Array<f64, (Dyn, Const<3>)> = Array::from_shape_vec(smallvec![5, 3], a_raw.clone())
        .unwrap()
        .cast_dyn();
    let b_mix: Array<f64, (Const<3>, Dyn)> = Array::from_shape_vec(smallvec![3, 4], b_raw.clone())
        .unwrap()
        .cast_dyn();
    let c_mix: Array<f64, (Dyn, Dyn)> = a_mix.dot(&b_mix);
    let na_c =
        na::DMatrix::from_row_slice(5, 3, &a_raw) * na::DMatrix::from_row_slice(3, 4, &b_raw);
    assert_eq!(c_mix.shape(), &[5, 4]);
    assert_slices_close_f64(c_mix.as_slice(), &dmat_to_row_major(&na_c), 1e-12);

    // Mixed: (Dyn, Const<3>) * Const<3> -> Dyn
    let v3 = Vector3::from_buf([rng.f64(), rng.f64(), rng.f64()]);
    let mv_mix: Array<f64, Dyn> = a_mix.dot(&v3);
    let na_mv = na::DMatrix::from_row_slice(5, 3, &a_raw) * na::Vector3::from(v3.into_buf());
    assert_eq!(mv_mix.shape(), &[5]);
    assert_slices_close_f64(mv_mix.as_slice(), na_mv.as_slice(), 1e-12);

    // Mixed: (Const<4>, Dyn) * (Dyn, Const<2>) -> (Const<4>, Const<2>)
    let p_raw = rng.vec_f64(4 * 6);
    let q_raw = rng.vec_f64(6 * 2);
    let p_mix: Array<f64, (Const<4>, Dyn)> = Array::from_shape_vec(smallvec![4, 6], p_raw.clone())
        .unwrap()
        .cast_dyn();
    let q_mix: Array<f64, (Dyn, Const<2>)> = Array::from_shape_vec(smallvec![6, 2], q_raw.clone())
        .unwrap()
        .cast_dyn();
    let pq: Matrix<f64, 4, 2> = p_mix.dot(&q_mix);
    let na_pq =
        na::DMatrix::from_row_slice(4, 6, &p_raw) * na::DMatrix::from_row_slice(6, 2, &q_raw);
    assert_slices_close_f64(pq.as_slice(), &dmat_to_row_major(&na_pq), 1e-12);
}

#[test]
fn matmul_algebraic_identities() {
    let mut rng = Rng(0x9999);
    let a = Matrix::<f64, 4, 5>::from_buf(core::array::from_fn(|_| {
        core::array::from_fn(|_| rng.f64())
    }));
    let b = Matrix::<f64, 5, 3>::from_buf(core::array::from_fn(|_| {
        core::array::from_fn(|_| rng.f64())
    }));
    let c = Matrix::<f64, 3, 6>::from_buf(core::array::from_fn(|_| {
        core::array::from_fn(|_| rng.f64())
    }));
    let b2 = Matrix::<f64, 5, 3>::from_buf(core::array::from_fn(|_| {
        core::array::from_fn(|_| rng.f64())
    }));

    // Associativity: (A * B) * C == A * (B * C)
    assert_slices_close_f64(
        a.dot(&b).dot(&c).as_slice(),
        a.dot(&b.dot(&c)).as_slice(),
        1e-13,
    );
    // Distributivity: A * (B + B2) == A * B + A * B2
    assert_slices_close_f64(
        a.dot(&(b + b2)).as_slice(),
        (a.dot(&b) + a.dot(&b2)).as_slice(),
        1e-13,
    );
    // Transpose product: (A * B)^T == B^T * A^T
    assert_slices_close_f64(
        a.dot(&b).transpose().as_slice(),
        b.transpose().dot(&a.transpose()).as_slice(),
        1e-13,
    );
    // Identity
    let i4 = Matrix::<f64, 4, 4>::eye();
    let i5 = Matrix::<f64, 5, 5>::eye();
    assert_eq!(i4.dot(&a), a);
    assert_eq!(a.dot(&i5), a);
}

// ---------------------------------------------------------------------------
// 3. Transpose across fixed, dynamic, and mixed shapes
// ---------------------------------------------------------------------------

#[test]
fn transpose_battery_vs_nalgebra() {
    let mut rng = Rng(0xabcd);
    for (r, c) in [
        (1, 1),
        (1, 5),
        (5, 1),
        (2, 3),
        (3, 2),
        (3, 6),
        (6, 3),
        (7, 4),
        (8, 8),
    ] {
        let data = rng.vec_f64(r * c);
        let na_m = na::DMatrix::from_row_slice(r, c, &data);
        let expected = dmat_to_row_major(&na_m.transpose());

        let m = dyn_mat_f64(r, c, data.clone());
        let mt = m.transpose();
        assert_eq!(mt.shape(), &[c, r]);
        assert_eq!(mt.as_slice(), expected.as_slice());
        assert_eq!(mt.transpose(), m);
        // Via ArrayRef
        assert_eq!(m.as_ref().transpose(), mt);
    }

    // Mixed (Dyn, Const<3>) <-> (Const<3>, Dyn)
    let raw = rng.vec_f64(5 * 3);
    let m: Array<f64, (Dyn, Const<3>)> = Array::from_shape_vec(smallvec![5, 3], raw.clone())
        .unwrap()
        .cast_dyn();
    let mt: Array<f64, (Const<3>, Dyn)> = m.transpose();
    assert_eq!(mt.shape(), &[3, 5]);
    assert_eq!(mt.transpose(), m);
    let na_mt = na::DMatrix::from_row_slice(5, 3, &raw).transpose();
    assert_eq!(mt.as_slice(), dmat_to_row_major(&na_mt).as_slice());
}

// ---------------------------------------------------------------------------
// 4. Matrix Inversion (try_inverse, try_lu_inverse, try_lu_inverse_mut)
// ---------------------------------------------------------------------------

macro_rules! test_fixed_inverse_suite {
    ($fn_name:ident, $ty:ty, $inv_rng:ident, $eps:expr, [$($n:literal),+]) => {
        #[test]
        fn $fn_name() {
            let mut rng = Rng(0x2026_0001);
            $(
                {
                    let raw = rng.$inv_rng($n);
                    let m_buf: [[$ty; $n]; $n] =
                        core::array::from_fn(|r| core::array::from_fn(|c| raw[r * $n + c]));
                    let m = Matrix::<$ty, $n, $n>::from_buf(m_buf);
                    let eye = Matrix::<$ty, $n, $n>::eye();

                    let na_m = na::DMatrix::from_row_slice($n, $n, &raw);
                    let na_inv = na_m.try_inverse().expect("nalgebra inverse");
                    let expected = dmat_to_row_major(&na_inv);

                    // try_inverse (uses closed-form for 1,2,3 and LU for >= 4)
                    let inv = m.try_inverse().unwrap();
                    // try_lu_inverse (always uses faer LU, even for 1,2,3)
                    let lu_inv = m.try_lu_inverse().unwrap();
                    // try_inverse via MatrixRef
                    let ref_inv = m.as_ref().try_inverse().unwrap();
                    // in-place via MatrixMut
                    let mut mut_buf = m_buf;
                    let mut m_mut = MatrixMut::from(&mut mut_buf);
                    m_mut.try_lu_inverse_mut().unwrap();

                    for (&a, &e) in inv.as_slice().iter().zip(expected.iter()) {
                        assert_relative_eq!(a, e, epsilon = $eps, max_relative = $eps);
                    }
                    for (&a, &e) in lu_inv.as_slice().iter().zip(expected.iter()) {
                        assert_relative_eq!(a, e, epsilon = $eps, max_relative = $eps);
                    }
                    assert_eq!(inv, ref_inv);
                    assert_eq!(lu_inv, m_mut);

                    // A * A^-1 == I and A^-1 * A == I
                    for (&a, &e) in m.dot(&inv).as_slice().iter().zip(eye.as_slice().iter()) {
                        assert_abs_diff_eq!(a, e, epsilon = $eps);
                    }
                    for (&a, &e) in inv.dot(&m).as_slice().iter().zip(eye.as_slice().iter()) {
                        assert_abs_diff_eq!(a, e, epsilon = $eps);
                    }
                }
            )+
        }
    };
}

test_fixed_inverse_suite!(
    inverse_fixed_battery_f64,
    f64,
    invertible_f64,
    1e-11,
    [1, 2, 3, 4, 5, 6, 8, 10, 16]
);
test_fixed_inverse_suite!(
    inverse_fixed_battery_f32,
    f32,
    invertible_f32,
    1e-4,
    [1, 2, 3, 4, 5, 6, 8, 10]
);

#[test]
fn inverse_dynamic_and_special_matrices_vs_nalgebra() {
    let mut rng = Rng(0x2026_0002);

    // 0x0 empty matrix
    let empty = dyn_mat_f64(0, 0, vec![]);
    assert_eq!(empty.try_inverse().unwrap().shape(), &[0, 0]);
    assert_eq!(empty.try_lu_inverse().unwrap().shape(), &[0, 0]);

    for n in [1, 2, 3, 4, 5, 7, 10, 16] {
        let data = rng.invertible_f64(n);
        let na_m = na::DMatrix::from_row_slice(n, n, &data);
        let expected = dmat_to_row_major(&na_m.try_inverse().unwrap());

        let m = dyn_mat_f64(n, n, data.clone());
        let inv = m.try_inverse().unwrap();
        let lu_inv = m.try_lu_inverse().unwrap();
        assert_slices_close_f64(inv.as_slice(), &expected, 1e-11);
        assert_slices_close_f64(lu_inv.as_slice(), &expected, 1e-11);

        // Via Dyn + ArrayViewMut in-place
        let mut raw = data;
        let shape = [n, n];
        let mut view_mut =
            ArrayMut::<f64, Dyn>::from(ArrayViewMut::from_buf_shape_unchecked(&mut raw, &shape));
        view_mut.try_lu_inverse_mut().unwrap();
        assert_slices_close_f64(view_mut.as_slice(), &expected, 1e-11);
    }

    // Zero-diagonal permutation matrices (require row pivoting in LU)
    let perm3: Matrix3<f64> = array![[0.0, 0.0, 1.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
    assert_slices_close_f64(
        perm3.try_inverse().unwrap().as_slice(),
        perm3.transpose().as_slice(),
        1e-15,
    );
    assert_slices_close_f64(
        perm3.try_lu_inverse().unwrap().as_slice(),
        perm3.transpose().as_slice(),
        1e-15,
    );

    let perm4: Matrix<f64, 4, 4> = array![
        [0.0, 2.0, 0.0, 0.0],
        [0.0, 0.0, 0.0, 4.0],
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 0.0, 3.0, 0.0],
    ];
    let inv4 = perm4.try_inverse().unwrap();
    let eye4 = Matrix::<f64, 4, 4>::eye();
    assert_slices_close_f64(perm4.dot(&inv4).as_slice(), eye4.as_slice(), 1e-14);

    // Ill-conditioned 5x5 Hilbert matrix: H_{ij} = 1 / (i + j + 1), cond ~ 4.7e5
    let hilb: Matrix<f64, 5, 5> = Matrix::from_buf(core::array::from_fn(|i| {
        core::array::from_fn(|j| 1.0 / ((i + j + 1) as f64))
    }));
    let na_hilb = na::DMatrix::from_row_slice(5, 5, hilb.as_slice());
    let na_hilb_inv = na_hilb.try_inverse().unwrap();
    let hilb_inv = hilb.try_inverse().unwrap();
    assert_slices_close_f64(hilb_inv.as_slice(), &dmat_to_row_major(&na_hilb_inv), 1e-7);
    let prod = hilb.dot(&hilb_inv);
    let eye5 = Matrix::<f64, 5, 5>::eye();
    for (&a, &e) in prod.as_slice().iter().zip(eye5.as_slice().iter()) {
        assert_abs_diff_eq!(a, e, epsilon = 1e-9);
    }
}

// ---------------------------------------------------------------------------
// 5. Cholesky decomposition (try_cholesky, try_cholesky_mut) vs nalgebra
// ---------------------------------------------------------------------------

macro_rules! test_fixed_cholesky_suite {
    ($fn_name:ident, $ty:ty, $spd_rng:ident, $eps:expr, [$($n:literal),+]) => {
        #[test]
        fn $fn_name() {
            let mut rng = Rng(0x2026_0003);
            $(
                {
                    let raw = rng.$spd_rng($n);
                    let m_buf: [[$ty; $n]; $n] =
                        core::array::from_fn(|r| core::array::from_fn(|c| raw[r * $n + c]));
                    let m = Matrix::<$ty, $n, $n>::from_buf(m_buf);

                    let na_m = na::DMatrix::from_row_slice($n, $n, &raw);
                    let na_l = na_m.cholesky().expect("nalgebra cholesky").l();
                    let expected = dmat_to_row_major(&na_l);

                    let l = m.try_cholesky().unwrap();
                    let l_ref = m.as_ref().try_cholesky().unwrap();
                    let mut mut_buf = m_buf;
                    let mut m_mut = MatrixMut::from(&mut mut_buf);
                    m_mut.try_cholesky_mut().unwrap();

                    assert_eq!(l, l_ref);
                    assert_eq!(l, m_mut);

                    // Strictly lower triangular (upper entries are exact zero)
                    for r in 0..$n {
                        for c in (r + 1)..$n {
                            assert_eq!(l[[r, c]], 0.0 as $ty);
                        }
                    }

                    // Matches nalgebra L
                    for (&a, &e) in l.as_slice().iter().zip(expected.iter()) {
                        assert_relative_eq!(a, e, epsilon = $eps, max_relative = $eps);
                    }

                    // Reconstructs A = L * L^T
                    let recon = l.dot(&l.transpose());
                    for (&a, &e) in recon.as_slice().iter().zip(m.as_slice().iter()) {
                        assert_relative_eq!(a, e, epsilon = $eps, max_relative = $eps);
                    }
                }
            )+
        }
    };
}

test_fixed_cholesky_suite!(
    cholesky_fixed_battery_f64,
    f64,
    spd_f64,
    1e-12,
    [1, 2, 3, 4, 5, 6, 8, 10, 16]
);
test_fixed_cholesky_suite!(
    cholesky_fixed_battery_f32,
    f32,
    spd_f32,
    1e-4,
    [1, 2, 3, 4, 5, 6, 8, 10]
);

#[test]
fn cholesky_dynamic_vs_nalgebra() {
    let mut rng = Rng(0x2026_0004);

    // 0x0 empty matrix
    let empty = dyn_mat_f64(0, 0, vec![]);
    assert_eq!(empty.try_cholesky().unwrap().shape(), &[0, 0]);

    for n in [1, 2, 3, 4, 6, 10, 16] {
        let data = rng.spd_f64(n);
        let na_l = na::DMatrix::from_row_slice(n, n, &data)
            .cholesky()
            .unwrap()
            .l();
        let expected = dmat_to_row_major(&na_l);

        let m = dyn_mat_f64(n, n, data.clone());
        let l = m.try_cholesky().unwrap();
        assert_slices_close_f64(l.as_slice(), &expected, 1e-12);
        assert_slices_close_f64(l.dot(&l.transpose()).as_slice(), &data, 1e-11);

        // In-place via ArrayViewMut
        let mut raw = data;
        let shape = [n, n];
        let mut view_mut =
            ArrayMut::<f64, Dyn>::from(ArrayViewMut::from_buf_shape_unchecked(&mut raw, &shape));
        view_mut.try_cholesky_mut().unwrap();
        assert_slices_close_f64(view_mut.as_slice(), &expected, 1e-12);
    }
}

// ---------------------------------------------------------------------------
// 6. Quaternions, MRPs, and look_at_rh vs nalgebra
// ---------------------------------------------------------------------------

#[test]
fn quaternion_and_mrp_vs_nalgebra() {
    let mut rng = Rng(0x2026_0005);

    for _ in 0..50 {
        let axis_raw = rng.unit_vec3();
        let angle = rng.f64() * core::f64::consts::PI;
        let v_raw = [rng.f64(), rng.f64(), rng.f64()];

        let q = Quaternion::from_axis_angle(Vector3::from_buf(axis_raw), angle);
        let na_axis = na::Unit::new_normalize(na::Vector3::from(axis_raw));
        let na_q = na::UnitQuaternion::from_axis_angle(&na_axis, angle);

        // Vector rotation matches nalgebra
        let rotated = q * Vector3::from_buf(v_raw);
        let na_rot = na_q * na::Vector3::from(v_raw);
        assert_slices_close_f64(rotated.as_slice(), na_rot.as_slice(), 1e-13);

        // Quaternion composition matches nalgebra
        let axis2 = rng.unit_vec3();
        let angle2 = rng.f64() * core::f64::consts::PI;
        let q2 = Quaternion::from_axis_angle(Vector3::from_buf(axis2), angle2);
        let na_q2 = na::UnitQuaternion::from_axis_angle(
            &na::Unit::new_normalize(na::Vector3::from(axis2)),
            angle2,
        );
        let comp_rot = (q * q2) * Vector3::from_buf(v_raw);
        let na_comp_rot = (na_q * na_q2) * na::Vector3::from(v_raw);
        assert_slices_close_f64(comp_rot.as_slice(), na_comp_rot.as_slice(), 1e-13);

        // q * q.inverse() == identity
        let id = q * q.inverse();
        assert_slices_close_f64(id.0.as_slice(), Quaternion::identity().0.as_slice(), 1e-13);

        // Rotation matrix round-trip via nalgebra
        let na_mat = na_q.to_rotation_matrix();
        let m_row = dmat_to_row_major(&na::DMatrix::from_iterator(
            3,
            3,
            na_mat.matrix().iter().copied(),
        ));
        let nox_mat = Matrix3::from_buf([
            [m_row[0], m_row[1], m_row[2]],
            [m_row[3], m_row[4], m_row[5]],
            [m_row[6], m_row[7], m_row[8]],
        ]);
        let q_from_mat = Quaternion::from_rot_mat(nox_mat);
        assert_slices_close_f64(
            (q_from_mat * Vector3::from_buf(v_raw)).as_slice(),
            na_rot.as_slice(),
            1e-12,
        );

        // Angular distance matches nalgebra (and is invariant under sign flip q <-> -q)
        let d_nox = q.angular_distance(&q2);
        let d_na = na_q.angle_to(&na_q2);
        assert_abs_diff_eq!(d_nox, d_na, epsilon = 1e-12);
        let neg_q = Quaternion(-q.0);
        assert_abs_diff_eq!(q.angular_distance(&neg_q), 0.0, epsilon = 1e-7);

        // MRP round-trip (away from the 360-deg w = -1 singularity)
        if q.parts()[3] > -0.95 {
            let mrp = q.mrp();
            let q_back = Quaternion::from(mrp);
            assert_slices_close_f64(
                (q_back * Vector3::from_buf(v_raw)).as_slice(),
                na_rot.as_slice(),
                1e-12,
            );
        }
    }

    // Off-nominal rotations: 0 rad and pi rad
    let q0 = Quaternion::from_axis_angle(Vector3::x_axis(), 0.0);
    assert_slices_close_f64(q0.0.as_slice(), Quaternion::identity().0.as_slice(), 1e-15);

    let q_pi = Quaternion::from_axis_angle(Vector3::z_axis(), core::f64::consts::PI);
    let rot_pi = q_pi * array![1.0, 2.0, 3.0];
    assert_slices_close_f64(rot_pi.as_slice(), &[-1.0, -2.0, 3.0], 1e-14);

    // Euler angles match nalgebra from_euler_angles(roll, pitch, yaw)
    for (r, p, y) in [(0.0, 0.0, 0.0), (0.3, -0.4, 1.1), (-1.2, 0.7, -2.5)] {
        let q = Quaternion::from_euler(array![r, p, y]);
        let na_q = na::UnitQuaternion::from_euler_angles(r, p, y);
        let v = [1.0, -2.0, 0.5];
        assert_slices_close_f64(
            (q * Vector3::from_buf(v)).as_slice(),
            (na_q * na::Vector3::from(v)).as_slice(),
            1e-13,
        );
    }

    // MRP singularity at w = -1 produces inf/NaN without panicking
    let q_sing = Quaternion::<f64>::new(-1.0, 0.0, 0.0, 0.0);
    let mrp_sing = MRP::from(&q_sing);
    assert!(mrp_sing.0.as_slice().iter().all(|x| !x.is_finite()));
}

#[test]
fn look_at_rh_is_orthonormal_including_collinear_up() {
    let cases: [(Vector3<f64>, Vector3<f64>); 5] = [
        (array![1.0, 2.0, 3.0], Vector3::y_axis()),
        (array![0.0, 1.0, 0.0], Vector3::z_axis()),
        (array![0.0, 0.0, 1.0], Vector3::z_axis()), // up == dir
        (array![0.0, 0.0, -1.0], Vector3::z_axis()), // up == -dir
        (array![-3.0, 4.0, -1.0], array![0.0, 0.0, 1.0]),
    ];
    let eye = Matrix3::<f64>::eye();
    for (dir, up) in cases {
        let m = Matrix3::look_at_rh(dir, up);
        assert!(m.as_slice().iter().all(|x| x.is_finite()));
        assert_slices_close_f64(m.transpose().dot(&m).as_slice(), eye.as_slice(), 1e-13);
        let na_m = na::Matrix3::from_row_slice(m.as_slice());
        assert_abs_diff_eq!(na_m.determinant(), 1.0, epsilon = 1e-13);
    }
}

// ---------------------------------------------------------------------------
// 7. Off-nominal floating-point cases (NaN, ±Inf, -0.0, zero vectors, extremes)
// ---------------------------------------------------------------------------

#[test]
fn off_nominal_vector_nan_inf_and_zero() {
    let z = Vector3::<f64>::zeros();
    assert_eq!(z.norm_squared(), 0.0);
    assert_eq!(z.norm(), 0.0);
    assert!(z.normalize().as_slice().iter().all(|x| x.is_nan()));
    assert_eq!(z.cross(&array![1.0, 2.0, 3.0]), z);

    // Parallel vectors have zero cross product
    let v = array![1.0, -2.0, 3.0];
    assert_slices_close_f64(v.cross(&(v * -4.0)).as_slice(), &[0.0, 0.0, 0.0], 1e-14);

    // NaN propagation
    let v_nan = array![1.0, f64::NAN, 3.0];
    let v_ok = array![2.0, 4.0, 6.0];
    assert!(v_nan.dot(&v_ok).is_nan());
    assert!(v_nan.norm().is_nan());
    assert!(v_nan.norm_squared().is_nan());
    assert!((v_nan + v_ok)[1].is_nan());
    assert_eq!((v_nan + v_ok)[0], 3.0);
    assert!(v_nan.cross(&v_ok).as_slice().iter().any(|x| x.is_nan()));

    // Inf propagation
    let v_inf = array![f64::INFINITY, 1.0, 0.0];
    let v_neg_inf = array![f64::NEG_INFINITY, 1.0, 0.0];
    assert!(v_inf.norm().is_infinite());
    assert!((v_inf + v_neg_inf)[0].is_nan());
    assert!(v_inf.dot(&array![0.0, 1.0, 1.0]).is_nan()); // Inf * 0 == NaN
    assert!(v_inf.dot(&array![1.0, 0.0, 0.0]).is_infinite());

    // Signed zero preservation in negation & arithmetic
    let neg_zero = array![-0.0f64, 0.0, -0.0];
    assert_eq!(neg_zero.dot(&neg_zero), 0.0);
    assert!((-array![0.0f64, -0.0])[0].is_sign_negative());
    assert!((-array![0.0f64, -0.0])[1].is_sign_positive());

    // Subnormal & large-magnitude dot products
    let tiny = array![f64::MIN_POSITIVE, f64::MIN_POSITIVE];
    assert_eq!(tiny.dot(&tiny), 0.0); // underflows cleanly to 0
    let huge = array![1e200f64, 1e200];
    assert!(huge.norm_squared().is_infinite());
}

#[test]
fn off_nominal_matmul_nan_and_inf() {
    let a = array![[1.0f64, f64::NAN], [2.0, 3.0]];
    let b = Matrix::<f64, 2, 2>::eye();
    let c = a.dot(&b);
    assert!(c[[0, 1]].is_nan());
    assert_eq!(c[[1, 0]], 2.0);
    assert_eq!(c[[1, 1]], 3.0);

    let a_inf = array![[f64::INFINITY, 1.0], [0.0, 1.0]];
    let c_inf = a_inf.dot(&array![[0.0, 1.0], [1.0, 0.0]]);
    assert!(c_inf[[0, 0]].is_nan()); // Inf * 0 + 1 * 1 = NaN
    assert!(c_inf[[0, 1]].is_infinite());
}

#[test]
fn off_nominal_inverse_and_cholesky_reject_nan_and_inf() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        // 1x1
        let m1 = array![[bad]];
        assert!(matches!(m1.try_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m1.try_lu_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m1.try_cholesky(), Err(Error::NonFinite)));

        // 2x2 (diagonal and off-diagonal)
        for pos in [[0, 0], [0, 1], [1, 0], [1, 1]] {
            let mut m2 = array![[4.0, 1.0], [1.0, 4.0]];
            m2[pos] = bad;
            assert!(matches!(m2.try_inverse(), Err(Error::NonFinite)));
            assert!(matches!(m2.try_lu_inverse(), Err(Error::NonFinite)));
            assert!(matches!(m2.try_cholesky(), Err(Error::NonFinite)));

            // _mut leaves input untouched on NonFinite
            let mut copy = m2;
            assert!(matches!(copy.try_lu_inverse_mut(), Err(Error::NonFinite)));
            assert_eq!(copy[pos].to_bits(), bad.to_bits());
        }

        // 3x3
        let mut m3 = Matrix3::<f64>::eye();
        m3[[2, 1]] = bad;
        assert!(matches!(m3.try_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m3.try_lu_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m3.try_cholesky(), Err(Error::NonFinite)));

        // 4x4 (hits faer LU path in try_inverse)
        let mut m4 = Matrix::<f64, 4, 4>::eye();
        m4[[1, 3]] = bad;
        assert!(matches!(m4.try_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m4.try_lu_inverse(), Err(Error::NonFinite)));
        assert!(matches!(m4.try_cholesky(), Err(Error::NonFinite)));

        // (Dyn, Dyn)
        let mut md = dyn_mat_f64(3, 3, vec![4.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 4.0]);
        md[[1, 2]] = bad;
        assert!(matches!(md.try_inverse(), Err(Error::NonFinite)));
        assert!(matches!(md.try_lu_inverse(), Err(Error::NonFinite)));
        assert!(matches!(md.try_cholesky(), Err(Error::NonFinite)));
    }
}

// ---------------------------------------------------------------------------
// 8. Error modes: singular matrices, non-SPD Cholesky, non-square Dyn, invalid concat/views
// ---------------------------------------------------------------------------

#[test]
fn error_modes_singular_matrices() {
    // 1x1 zero & subnormal overflow
    let z1 = array![[0.0f64]];
    assert!(matches!(z1.try_inverse(), Err(Error::SingularMatrix)));
    assert!(matches!(z1.try_lu_inverse(), Err(Error::SingularMatrix)));

    let subnormal_1x1 = array![[f64::from_bits(1)]]; // 1 / 5e-324 -> Inf
    assert!(matches!(
        subnormal_1x1.try_inverse(),
        Err(Error::SingularMatrix)
    ));
    assert!(matches!(
        subnormal_1x1.try_lu_inverse(),
        Err(Error::SingularMatrix)
    ));

    // 2x2 zero and rank-1
    let z2 = Matrix::<f64, 2, 2>::zeros();
    let r1_2 = array![[1.0f64, 2.0], [2.0, 4.0]];
    for m in [z2, r1_2] {
        assert!(matches!(m.try_inverse(), Err(Error::SingularMatrix)));
        assert!(matches!(m.try_lu_inverse(), Err(Error::SingularMatrix)));
        // try_lu_inverse_mut leaves matrix unmodified when singular
        let mut copy = m;
        assert!(matches!(
            copy.try_lu_inverse_mut(),
            Err(Error::SingularMatrix)
        ));
        assert_eq!(copy, m);
    }

    // 3x3 zero, rank-1, and rank-2
    let z3 = Matrix3::<f64>::zeros();
    let r1_3 = array![[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [3.0, 6.0, 9.0]];
    let r2_3 = array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [5.0, 7.0, 9.0]];
    for m in [z3, r1_3, r2_3] {
        assert!(matches!(m.try_inverse(), Err(Error::SingularMatrix)));
        assert!(matches!(m.try_lu_inverse(), Err(Error::SingularMatrix)));
    }

    // 4x4 & 6x6 singular (linearly dependent row)
    let s4 = array![
        [1.0, 2.0, 3.0, 4.0],
        [5.0, 6.0, 7.0, 8.0],
        [9.0, 10.0, 11.0, 12.0],
        [6.0, 8.0, 10.0, 12.0], // row0 + row1
    ];
    assert!(matches!(s4.try_inverse(), Err(Error::SingularMatrix)));
    let mut s4_copy = s4;
    assert!(matches!(
        s4_copy.try_lu_inverse_mut(),
        Err(Error::SingularMatrix)
    ));
    assert_eq!(s4_copy, s4);

    // Dynamic (Dyn, Dyn) singular (n = 2, 3, 5)
    for n in [2, 3, 5] {
        let mut data = vec![0.0; n * n];
        for r in 0..n {
            for c in 0..n {
                data[r * n + c] = (r + 1) as f64 * (c + 1) as f64; // rank 1
            }
        }
        let m = dyn_mat_f64(n, n, data);
        assert!(matches!(m.try_inverse(), Err(Error::SingularMatrix)));
        assert!(matches!(m.try_lu_inverse(), Err(Error::SingularMatrix)));
    }
}

#[test]
fn error_modes_cholesky_non_positive_definite() {
    // 1x1 zero and negative
    assert!(matches!(
        array![[0.0f64]].try_cholesky(),
        Err(Error::Cholesky(_))
    ));
    assert!(matches!(
        array![[-1.0f64]].try_cholesky(),
        Err(Error::Cholesky(_))
    ));

    // 2x2: zero, negative definite, indefinite, rank-1 positive semi-definite
    let cases_2x2 = [
        Matrix::<f64, 2, 2>::zeros(),
        array![[-2.0, 0.0], [0.0, -3.0]],
        array![[1.0, 2.0], [2.0, 1.0]],
        array![[1.0, 1.0], [1.0, 1.0]], // PSD, zero eigenvalue
    ];
    for m in cases_2x2 {
        assert!(matches!(m.try_cholesky(), Err(Error::Cholesky(_))));
    }

    // 3x3: indefinite & PSD
    let psd3 = array![[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [3.0, 6.0, 9.0]];
    assert!(matches!(psd3.try_cholesky(), Err(Error::Cholesky(_))));
    let neg3 = -Matrix3::<f64>::eye();
    assert!(matches!(neg3.try_cholesky(), Err(Error::Cholesky(_))));

    // 4x4 & Dyn indefinite / PSD
    let mut indef4 = Matrix::<f64, 4, 4>::eye();
    indef4[[3, 3]] = -0.1;
    assert!(matches!(indef4.try_cholesky(), Err(Error::Cholesky(_))));

    let dyn_indef = dyn_mat_f64(
        4,
        4,
        vec![
            4.0, 1.0, 0.0, 0.0, 1.0, 4.0, 0.0, 0.0, 0.0, 0.0, 4.0, 5.0, 0.0, 0.0, 5.0, 4.0,
        ],
    );
    assert!(matches!(dyn_indef.try_cholesky(), Err(Error::Cholesky(_))));

    // f32 negative definite
    let neg_f32 = dyn_mat_f32(2, 2, vec![-1.0, 0.0, 0.0, -1.0]);
    assert!(matches!(neg_f32.try_cholesky(), Err(Error::Cholesky(_))));
}

#[test]
fn error_modes_non_square_dynamic_matrices() {
    for (r, c) in [(1, 2), (2, 1), (2, 3), (3, 2), (4, 1), (3, 5)] {
        let m = dyn_mat_f64(r, c, vec![1.0; r * c]);
        assert!(matches!(m.try_inverse(), Err(Error::NonSquareMatrix)));
        assert!(matches!(m.try_lu_inverse(), Err(Error::NonSquareMatrix)));
        assert!(matches!(m.try_cholesky(), Err(Error::NonSquareMatrix)));

        let mut m_mut = m.clone();
        assert!(matches!(
            m_mut.try_lu_inverse_mut(),
            Err(Error::NonSquareMatrix)
        ));
        assert!(matches!(
            m_mut.try_cholesky_mut(),
            Err(Error::NonSquareMatrix)
        ));
    }

    // 1D and 3D Dyn arrays passed to SquareDim ops
    let v1d = dyn_vec_f64(vec![1.0, 2.0, 3.0, 4.0]);
    assert!(matches!(v1d.try_lu_inverse(), Err(Error::NonSquareMatrix)));
    assert!(matches!(v1d.try_cholesky(), Err(Error::NonSquareMatrix)));

    let t3d = Array::<f64, Dyn>::from_shape_vec(smallvec![2, 2, 2], vec![1.0; 8]).unwrap();
    assert!(matches!(t3d.try_lu_inverse(), Err(Error::NonSquareMatrix)));
    assert!(matches!(t3d.try_cholesky(), Err(Error::NonSquareMatrix)));
}

#[test]
fn error_modes_concat_and_view_construction() {
    // Empty concat_many
    let empty: [Vector<f64, 3>; 0] = [];
    assert!(matches!(
        Array::<f64, (Dyn, Const<3>)>::concat_many(empty, 0),
        Err(Error::InvalidConcatDims)
    ));

    // Scalar concat_many along dim != 0
    let scalars = [nox::Scalar::from(1.0f64), nox::Scalar::from(2.0)];
    assert!(matches!(
        Array::<f64, Const<2>>::concat_many(scalars, 1),
        Err(Error::InvalidConcatDims)
    ));

    // View / slice / shape_vec shape mismatches return None
    assert!(Array::<f64, Dyn>::from_shape_vec(smallvec![2, 3], vec![0.0; 5]).is_none());
    assert!(Array::<f64, Dyn>::from_shape_vec(smallvec![2, 3], vec![0.0; 7]).is_none());

    let buf = [1.0f64, 2.0, 3.0, 4.0, 5.0];
    assert!(VectorRef::<f64, 3>::try_from_slice(&buf).is_none());
    assert!(MatrixRef::<f64, 2, 3>::try_from_slice(&buf).is_none());

    let view = ArrayView::from_buf_shape_unchecked(&buf[..4], &[2, 2]);
    assert!(MatrixRef::<f64, 2, 2>::try_from_view(view).is_some());
    assert!(MatrixRef::<f64, 4, 1>::try_from_view(view).is_none());
    assert!(view.try_as_ref::<(Const<2>, Const<2>)>().is_some());
    assert!(view.try_as_ref::<(Dyn, Const<2>)>().is_some());
    assert!(view.try_as_ref::<(Dyn, Const<3>)>().is_none());
    assert!(view.try_to_owned::<(Const<2>, Const<3>)>().is_none());
    assert_eq!(view.get(&[1, 0]), 3.0);
    assert_eq!(view.get(&[1, 1]), 4.0);

    let mut mbuf = [1.0f64, 2.0, 3.0, 4.0];
    assert!(MatrixMut::<f64, 2, 3>::try_from_slice_mut(&mut mbuf).is_none());
    let mut mref = MatrixMut::<f64, 2, 2>::try_from_slice_mut(&mut mbuf).unwrap();
    mref[[1, 0]] = 99.0;
    assert_eq!(mbuf, [1.0, 2.0, 99.0, 4.0]);
}

#[test]
fn three_d_strides_and_broadcasting() {
    // Non-cubic 3D shape (2, 3, 4) catches stride bugs like [D3*D2, D2, 1] vs [D2*D3, D3, 1]
    let a: Array<f64, (Const<2>, Const<3>, Const<4>)> =
        Array::from_buf(core::array::from_fn(|i| {
            core::array::from_fn(|j| core::array::from_fn(|k| (i * 100 + j * 10 + k) as f64))
        }));
    assert_eq!(a[[1, 2, 3]], 123.0);
    assert_eq!(a.get_nd(&[1, 2, 3]), 123.0);

    let b: Array<f64, (Const<1>, Const<3>, Const<1>)> = array![[[10.0], [20.0], [30.0]]];
    let c: Array<f64, (Const<2>, Const<3>, Const<4>)> = a + b;
    for i in 0..2 {
        for j in 0..3 {
            for k in 0..4 {
                assert_eq!(c[[i, j, k]], a[[i, j, k]] + ((j + 1) * 10) as f64);
            }
        }
    }

    // Reverse operand order (larger rank on LHS with broadcast)
    let m2: Matrix<f64, 3, 2> = array![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]];
    let v2: Vector<f64, 2> = array![10.0, 20.0];
    assert_eq!(m2 + v2, array![[11.0, 22.0], [13.0, 24.0], [15.0, 26.0]]);
    assert_eq!(v2 + m2, array![[11.0, 22.0], [13.0, 24.0], [15.0, 26.0]]);

    // Real reshape (2, 3) -> (3, 2) and (6,)
    let m23: Matrix<f64, 2, 3> = array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let m32: Matrix<f64, 3, 2> = m23.reshape();
    assert_eq!(m32, array![[1.0, 2.0], [3.0, 4.0], [5.0, 6.0]]);
    let v6: Vector<f64, 6> = m23.reshape();
    assert_eq!(v6, array![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
}

#[test]
#[should_panic(expected = "incompatible matmul dims")]
fn panic_on_incompatible_dyn_matmul() {
    let a = dyn_mat_f64(2, 3, vec![1.0; 6]);
    let b = dyn_mat_f64(4, 2, vec![1.0; 8]);
    let _ = a.dot(&b);
}

#[test]
#[should_panic(expected = "unbroadcastable shapes")]
fn panic_on_unbroadcastable_dyn_add() {
    let a = dyn_vec_f64(vec![1.0, 2.0, 3.0]);
    let b = dyn_vec_f64(vec![1.0, 2.0]);
    let _ = a + b;
}

#[test]
#[should_panic(expected = "cannot reshape")]
fn panic_on_mismatched_reshape() {
    let a: Vector<f64, 5> = array![1.0, 2.0, 3.0, 4.0, 5.0];
    let _: Matrix<f64, 2, 3> = a.reshape();
}

#[test]
#[should_panic(expected = "out of bounds")]
fn panic_on_row_out_of_bounds() {
    let m: Matrix<f64, 2, 3> = array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let _ = m.row(2);
}

#[test]
#[should_panic(expected = "slice out of bounds")]
fn panic_on_fixed_slice_out_of_bounds() {
    let m: Matrix<f64, 2, 3> = array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let _ = m.fixed_slice::<(Const<2>, Const<2>)>(&[0, 2]);
}
