//! Kani bounded model-checking proofs for `nox`.
//!
//! These harnesses verify panic-freedom (no out-of-bounds indexing, integer
//! overflow, unwrap failures, or UB in unsafe layout casts), NaN-freedom on
//! finite bounded inputs, and algebraic correctness across arrays, vectors,
//! matrices, quaternions, MRPs, spatial algebra, and 6-DoF integrators.
//!
//! Run with:
//! ```sh
//! cargo kani -p nox-array
//! cargo kani -p nox --features std -Z unstable-options --ignore-global-asm -Z stubbing
//! ```
use alloc::vec;
use smallvec::SmallVec;

use crate::{
    Array, ArrayMut, ArrayRef, ArrayView, ArrayViewExt, ArrayViewMut, Body, Const, DU, DimGet, Dyn,
    DynBuf, Error, MRP, Matrix, Matrix3, Quaternion, RealField, Scalar, ScalarDim, SpatialForce,
    SpatialInertia, SpatialMotion, SpatialTransform, Vector, Vector3,
    array::{can_broadcast, cobroadcast_dims},
    rk4,
    utils::{calculate_strides, checked_calculate_strides},
};

/// Stub for `faer`'s LU backend when verifying `nox`'s own validation and small-matrix
/// `try_inverse` paths (avoids Kani 0.68's ICE on `pulp` SIMD intrinsics).
#[allow(dead_code)]
fn stub_lu_inverse_faer<T: RealField>(
    _lu_buf: &mut [T],
    _inv_buf: &mut [T],
    _perm: &mut [u32],
    _perm_inv: &mut [u32],
    _n: usize,
) -> Result<(), Error> {
    if kani::any() {
        Ok(())
    } else {
        Err(Error::SingularMatrix)
    }
}

/// Stub for `faer`'s Cholesky backend when verifying `nox`'s own validation paths.
#[allow(dead_code)]
fn stub_cholesky_faer<T: RealField>(_buf: &mut [T], _n: usize) -> Result<(), Error> {
    Ok(())
}

fn any_bounded_f64(bound: f64) -> f64 {
    let x: f64 = kani::any();
    kani::assume(x.is_finite() && x.abs() <= bound);
    x
}

fn any_nonzero_bounded_f64(min: f64, max: f64) -> f64 {
    let x: f64 = kani::any();
    kani::assume(x.is_finite() && x.abs() >= min && x.abs() <= max);
    x
}

fn any_bounded_f32(bound: f32) -> f32 {
    let x: f32 = kani::any();
    kani::assume(x.is_finite() && x.abs() <= bound);
    x
}

// ---------------------------------------------------------------------------
// 1. Shapes, strides, broadcasting, and views (panic-freedom & correctness)
// ---------------------------------------------------------------------------

#[kani::proof]
#[kani::unwind(8)]
fn calculate_strides_no_panic_and_correct() {
    // Unconstrained 2D shape: proves saturating strides never overflow/panic
    let d0: usize = kani::any();
    let d1: usize = kani::any();
    let s2 = calculate_strides(&[d0, d1]);
    assert_eq!(s2.len(), 2);
    assert_eq!(s2[0], d1);
    assert_eq!(s2[1], 1);

    // Bounded 3D shape: proves exact row-major strides and checked_calculate_strides agreement
    let b0: usize = kani::any();
    let b1: usize = kani::any();
    let b2: usize = kani::any();
    kani::assume(b0 <= 1024 && b1 <= 1024 && b2 <= 1024);
    let s3 = calculate_strides(&[b0, b1, b2]);
    let c3 = checked_calculate_strides(&[b0, b1, b2]).expect("bounded 3D must not overflow");
    assert_eq!(s3.len(), 3);
    assert_eq!(c3.len(), 3);
    assert_eq!(s3[0], b1 * b2);
    assert_eq!(s3[1], b2);
    assert_eq!(s3[2], 1);
    assert_eq!(c3[0], s3[0]);
    assert_eq!(c3[1], s3[1]);
    assert_eq!(c3[2], s3[2]);

    // Overflowing 3D shape with leading zero must return None from checked_calculate_strides
    assert!(checked_calculate_strides(&[0, 1usize << 40, 1usize << 40]).is_none());
    let sat = calculate_strides(&[0, 1usize << 40, 1usize << 40]);
    assert_eq!(sat.len(), 3);
}

#[kani::proof]
#[kani::unwind(10)]
fn dyn_buf_from_shape_vec_no_panic_and_correct() {
    // 2D unconstrained dimensions (exercises product overflow!)
    let d0: usize = kani::any();
    let d1: usize = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 8);

    let shape = SmallVec::from_slice(&[d0, d1]);
    let data = vec![0u32; len];
    if let Some(buf) = DynBuf::from_shape_vec(shape, data) {
        assert_eq!(buf.shape().len(), 2);
        assert_eq!(buf.shape()[0], d0);
        assert_eq!(buf.shape()[1], d1);
        assert_eq!(buf.strides()[0], d1);
        assert_eq!(buf.strides()[1], 1);
        assert_eq!(buf.as_storage().len(), len);
        assert_eq!(d0.checked_mul(d1), Some(len));
    }

    // Explicit leading-zero overflowing 3D shape must return None, not panic
    assert!(
        DynBuf::<u32>::from_shape_vec(
            SmallVec::from_slice(&[0, 1usize << 40, 1usize << 40]),
            vec![],
        )
        .is_none()
    );
}

#[kani::proof]
#[kani::unwind(28)]
fn array_ref_mut_try_from_parts_sound_and_correct() {
    let mut data: [u32; 8] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= data.len());

    let d0: usize = kani::any();
    let d1: usize = kani::any();
    let d2: usize = kani::any();
    kani::assume(d0 <= 8 && d1 <= 8 && d2 <= 8);
    let dims = [d0, d1, d2];
    let rank: usize = kani::any();
    kani::assume(rank <= 3);
    let shape = &dims[..rank];

    // ScalarDim
    let view = ArrayView::from_buf_shape_unchecked(&data[..len], shape);
    if let Some(r) = ArrayRef::<u32, ScalarDim>::try_from_view(view) {
        assert!(shape.is_empty() && len == 1);
        assert_eq!(r.as_slice()[0], data[0]);
    } else {
        assert!(!(shape.is_empty() && len == 1));
    }

    // 1D Const<3>
    if let Some(r) = ArrayRef::<u32, Const<3>>::try_from_view(view) {
        assert!(rank == 1 && d0 == 3 && len == 3);
        assert_eq!(r.as_slice()[0], data[0]);
        assert_eq!(r.as_slice()[2], data[2]);
    }

    // 2D (Const<2>, Const<3>) — exercises unsafe layout cast to &[[T; 3]; 2]
    if let Some(r) = ArrayRef::<u32, (Const<2>, Const<3>)>::try_from_view(view) {
        assert!(rank == 2 && d0 == 2 && d1 == 3 && len == 6);
        assert_eq!(r.get([0, 0]), data[0]);
        assert_eq!(r.get([0, 2]), data[2]);
        assert_eq!(r.get([1, 0]), data[3]);
        assert_eq!(r.get([1, 2]), data[5]);
    }

    // 3D (Const<2>, Const<2>, Const<2>) — exercises unsafe layout cast to &[[[T; 2]; 2]; 2]
    if let Some(r) = ArrayRef::<u32, (Const<2>, Const<2>, Const<2>)>::try_from_view(view) {
        assert!(rank == 3 && d0 == 2 && d1 == 2 && d2 == 2 && len == 8);
        assert_eq!(r.get([0, 0, 0]), data[0]);
        assert_eq!(r.get([1, 1, 1]), data[7]);
    }

    // Dyn and mixed dims
    let _ = ArrayRef::<u32, Dyn>::try_from_view(view);
    let _ = ArrayRef::<u32, (Dyn, Dyn)>::try_from_view(view);
    let _ = ArrayRef::<u32, (Dyn, Const<3>)>::try_from_view(view);
    let _ = ArrayRef::<u32, (Const<2>, Dyn)>::try_from_view(view);

    // Mutable layout cast round-trip for (Const<2>, Const<3>)
    let view_mut = ArrayViewMut::from_buf_shape_unchecked(&mut data[..len], shape);
    if let Some(mut m) = ArrayMut::<u32, (Const<2>, Const<3>)>::try_from_view_mut(view_mut) {
        assert!(rank == 2 && d0 == 2 && d1 == 3 && len == 6);
        let v: u32 = kani::any();
        *m.get_mut([1, 2]) = v;
        assert_eq!(m.as_slice()[5], v);
    }
}

#[kani::proof]
#[kani::unwind(20)]
fn array_view_ext_try_to_owned_no_panic() {
    let data: [u32; 8] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= data.len());
    let shape = [2usize, 2usize];

    let view = ArrayView::from_buf_shape_unchecked(&data[..len], &shape);
    if let Some(arr) = view.try_to_owned::<(Const<2>, Const<2>)>() {
        assert_eq!(len, 4);
        assert_eq!(arr.as_slice()[0], data[0]);
        assert_eq!(arr.as_slice()[3], data[3]);
    } else {
        assert_ne!(len, 4);
    }
}

#[kani::proof]
#[kani::unwind(8)]
fn can_broadcast_and_cobroadcast_consistent() {
    let a: [usize; 3] = [kani::any(), kani::any(), kani::any()];
    let b: [usize; 3] = [kani::any(), kani::any(), kani::any()];
    let ra: usize = kani::any();
    let rb: usize = kani::any();
    kani::assume(ra <= 3 && rb <= 3);
    kani::assume(a[0] <= 4 && a[1] <= 4 && a[2] <= 4);
    kani::assume(b[0] <= 4 && b[1] <= 4 && b[2] <= 4);

    let sa = &a[..ra];
    let sb = &b[..rb];

    let ab = can_broadcast(sa, sb);
    let ba = can_broadcast(sb, sa);
    assert_eq!(ab, ba);

    let (mut out_buf, out_len, other) = if ra >= rb { (a, ra, sb) } else { (b, rb, sa) };
    let ok = cobroadcast_dims(&mut out_buf[..out_len], other);
    assert_eq!(ok, ab);
}

#[kani::proof]
#[kani::unwind(12)]
fn concat_many_fixed_and_scalar_no_panic() {
    let a = Array::<u32, Const<2>>::from_buf(kani::any());
    let b = Array::<u32, Const<2>>::from_buf(kani::any());
    let dim: usize = kani::any();

    // Fixed target Const<4>
    let res: Result<Array<u32, Const<4>>, Error> = Array::concat_many([a, b], dim);
    if dim == 0 {
        let out = res.expect("valid concat along axis 0");
        assert_eq!(out.buf[0], a.buf[0]);
        assert_eq!(out.buf[1], a.buf[1]);
        assert_eq!(out.buf[2], b.buf[0]);
        assert_eq!(out.buf[3], b.buf[1]);
    } else {
        assert!(matches!(res, Err(Error::InvalidConcatDims)));
    }

    // Mismatched fixed target Const<3> must return Err, not panic or corrupt
    let bad_fixed: Result<Array<u32, Const<3>>, Error> = Array::concat_many([a, b], dim);
    assert!(matches!(bad_fixed, Err(Error::InvalidConcatDims)));

    // Scalar concat_many with arbitrary dim
    let s1 = Scalar::from(1u32);
    let s2 = Scalar::from(2u32);
    let s_res: Result<Array<u32, Const<2>>, Error> = Array::concat_many([s1, s2], dim);
    if dim == 0 {
        let out = s_res.unwrap();
        assert_eq!(out.buf[0], 1);
        assert_eq!(out.buf[1], 2);
    } else {
        assert!(matches!(s_res, Err(Error::InvalidConcatDims)));
    }
    let bad_scalar: Result<Array<u32, Const<3>>, Error> = Array::concat_many([s1, s2], dim);
    assert!(matches!(bad_scalar, Err(Error::InvalidConcatDims)));
}

#[kani::proof]
#[kani::unwind(10)]
fn concat_many_dyn_error_modes_no_panic() {
    let dim: usize = kani::any();

    // Empty iterator must return Err for any dim, never panic
    let empty: [Array<u32, Const<2>>; 0] = [];
    let empty_res: Result<Array<u32, Const<4>>, Error> = Array::concat_many(empty, dim);
    assert!(matches!(empty_res, Err(Error::InvalidConcatDims)));

    // Borrowed dynamic arrays with mismatched shapes or OOB dim must return Err, never panic
    let buf1 = [1u32, 2];
    let buf2 = [3u32, 4, 5];
    let shape1 = [2usize];
    let shape2 = [3usize];
    let d1 = ArrayRef::<u32, Dyn>::from(ArrayView::from_buf_shape_unchecked(&buf1, &shape1));
    let d2 = ArrayRef::<u32, Dyn>::from(ArrayView::from_buf_shape_unchecked(&buf2, &shape2));
    assert!(matches!(
        Array::<u32, Const<4>>::concat_many([d1, d2], dim),
        Err(Error::InvalidConcatDims)
    ));
}

#[kani::proof]
#[kani::unwind(10)]
fn stride_iterator_terminates_and_matches_slice() {
    let mut mat = Matrix::<u32, 2, 3>::from_buf(kani::any());
    let copy = mat;

    // offset_iter over full matrix must terminate after exactly 6 elements
    let mut count = 0usize;
    for (idx, &val) in mat.offset_iter(&[0, 0]).enumerate() {
        assert!(idx < 6);
        assert_eq!(val, copy.as_slice()[idx]);
        count += 1;
    }
    assert_eq!(count, 6);

    // offset_iter_mut must terminate after 6 elements and visit distinct slots
    let mut mut_count = 0usize;
    for slot in mat.offset_iter_mut(&[0, 0]) {
        assert!(mut_count < 6);
        *slot = mut_count as u32;
        mut_count += 1;
    }
    assert_eq!(mut_count, 6);
    for i in 0..6 {
        assert_eq!(mat.as_slice()[i], i as u32);
    }
}

#[kani::proof]
#[kani::unwind(10)]
fn dim_get_row_and_fixed_slice_correct() {
    let mat = Matrix::<u32, 3, 4>::from_buf(kani::any());
    let r: usize = kani::any();
    let c: usize = kani::any();
    kani::assume(r < 3 && c < 4);

    assert_eq!(mat.get([r, c]), mat.buf[r][c]);
    assert_eq!(mat[[r, c]], mat.buf[r][c]);
    assert_eq!(mat.row(r).get(c), mat.buf[r][c]);

    // linear_index is injective and strictly within bounds
    let r2: usize = kani::any();
    let c2: usize = kani::any();
    kani::assume(r2 < 3 && c2 < 4);
    let i1 = <(Const<3>, Const<4>) as DimGet>::linear_index([r, c], &[3, 4]);
    let i2 = <(Const<3>, Const<4>) as DimGet>::linear_index([r2, c2], &[3, 4]);
    assert!(i1 < 12 && i2 < 12);
    if (r, c) != (r2, c2) {
        assert_ne!(i1, i2);
    }

    // Valid fixed_slice extracts the exact 2x2 submatrix
    let or: usize = kani::any();
    let oc: usize = kani::any();
    kani::assume(or <= 1 && oc <= 2);
    let sub: Matrix<u32, 2, 2> = mat.fixed_slice(&[or, oc]);
    assert_eq!(sub.buf[0][0], mat.buf[or][oc]);
    assert_eq!(sub.buf[0][1], mat.buf[or][oc + 1]);
    assert_eq!(sub.buf[1][0], mat.buf[or + 1][oc]);
    assert_eq!(sub.buf[1][1], mat.buf[or + 1][oc + 1]);
}

// ---------------------------------------------------------------------------
// 2. Vector and matrix operations (panic-freedom & algebraic correctness)
// ---------------------------------------------------------------------------

#[kani::proof]
#[kani::unwind(12)]
fn vector_ops_f64_no_panic_no_nan() {
    let a = Vector3::<f64>::new(
        any_bounded_f64(1e6),
        any_bounded_f64(1e6),
        any_bounded_f64(1e6),
    );
    let b = Vector3::<f64>::new(
        any_nonzero_bounded_f64(1e-6, 1e6),
        any_nonzero_bounded_f64(1e-6, 1e6),
        any_nonzero_bounded_f64(1e-6, 1e6),
    );
    let s = any_nonzero_bounded_f64(1e-6, 1e6);

    let _ = a + b;
    let _ = a - b;
    let _ = a * b;
    let _ = a / b;
    let _ = -a;
    let _ = a * s;
    let _ = s * a;
    let _ = a / s;
    let _ = a.dot(&b);
    let _ = a.cross(&b);
    let _ = a.skew();
    let _ = a.outer(&b);
    let _ = a.norm_squared();
    let _ = a.abs();

    let mut m = a;
    m += b;
    m -= b;
    m *= s;
    m /= s;

    // Borrowed ArrayRef / ArrayMut operations
    let a_ref = a.as_ref();
    let mut b_mut = b;
    let mut bm = b_mut.as_mut();
    let _ = a_ref.dot(&bm);
    let _ = a_ref.cross(&bm);
    bm += a_ref;
}

#[kani::proof]
#[kani::unwind(12)]
fn vector_cross_identities() {
    let ax: i8 = kani::any();
    let ay: i8 = kani::any();
    let az: i8 = kani::any();
    let bx: i8 = kani::any();
    let by: i8 = kani::any();
    let bz: i8 = kani::any();
    kani::assume((-4..=4).contains(&ax) && (-4..=4).contains(&ay) && (-4..=4).contains(&az));
    kani::assume((-4..=4).contains(&bx) && (-4..=4).contains(&by) && (-4..=4).contains(&bz));

    let a = Vector3::<f32>::new(ax as f32, ay as f32, az as f32);
    let b = Vector3::<f32>::new(bx as f32, by as f32, bz as f32);

    let ab = a.cross(&b);
    let ba = b.cross(&a);
    let neg_ba = -ba;
    for i in 0..3 {
        assert_eq!(ab.get(i), neg_ba.get(i));
    }
    assert_eq!(ab.dot(&a), 0.0);
    assert_eq!(ab.dot(&b), 0.0);
}

#[kani::proof]
#[kani::unwind(12)]
fn vector_skew_identities() {
    let ax: i8 = kani::any();
    let ay: i8 = kani::any();
    let az: i8 = kani::any();
    let bx: i8 = kani::any();
    let by: i8 = kani::any();
    let bz: i8 = kani::any();
    kani::assume((-16..=16).contains(&ax) && (-16..=16).contains(&ay) && (-16..=16).contains(&az));
    kani::assume((-16..=16).contains(&bx) && (-16..=16).contains(&by) && (-16..=16).contains(&bz));

    let a = Vector3::<f32>::new(ax as f32, ay as f32, az as f32);
    let b = Vector3::<f32>::new(bx as f32, by as f32, bz as f32);

    let sk = a.skew();
    let sk_t = sk.transpose();
    let neg_sk = -sk;
    let i: usize = kani::any();
    let j: usize = kani::any();
    kani::assume(i < 3 && j < 3);
    assert_eq!(sk_t.get([i, j]), neg_sk.get([i, j]));

    let ab = a.cross(&b);
    let sk_b_0 = sk.get([0, 0]) * b.x() + sk.get([0, 1]) * b.y() + sk.get([0, 2]) * b.z();
    let sk_b_1 = sk.get([1, 0]) * b.x() + sk.get([1, 1]) * b.y() + sk.get([1, 2]) * b.z();
    let sk_b_2 = sk.get([2, 0]) * b.x() + sk.get([2, 1]) * b.y() + sk.get([2, 2]) * b.z();
    assert_eq!(sk_b_0, ab.x());
    assert_eq!(sk_b_1, ab.y());
    assert_eq!(sk_b_2, ab.z());
}

#[kani::proof]
#[kani::unwind(10)]
fn vector_outer_product_correct() {
    let a = Vector3::<i32>::from_buf([
        kani::any::<i8>() as i32,
        kani::any::<i8>() as i32,
        kani::any::<i8>() as i32,
    ]);
    let b = Vector3::<i32>::from_buf([
        kani::any::<i8>() as i32,
        kani::any::<i8>() as i32,
        kani::any::<i8>() as i32,
    ]);
    let out = a.outer(&b);
    let i: usize = kani::any();
    let j: usize = kani::any();
    kani::assume(i < 3 && j < 3);
    assert_eq!(out.get([i, j]), a.get(i) * b.get(j));
}

#[kani::proof]
#[kani::unwind(12)]
fn matrix_transpose_eye_and_diag_correct() {
    let m = Matrix::<u32, 2, 3>::from_buf(kani::any());
    let mt = m.transpose();
    let mtt = mt.transpose();
    let r: usize = kani::any();
    let c: usize = kani::any();
    kani::assume(r < 2 && c < 3);
    assert_eq!(mt.get([c, r]), m.get([r, c]));
    assert_eq!(mtt.get([r, c]), m.get([r, c]));

    let eye = Matrix::<f64, 3, 3>::eye();
    let i: usize = kani::any();
    let j: usize = kani::any();
    kani::assume(i < 3 && j < 3);
    assert_eq!(eye.get([i, j]), if i == j { 1.0 } else { 0.0 });

    let v = Vector3::<f64>::from_buf(kani::any());
    let d = Matrix::<f64, 3, 3>::from_diag(v);
    if i == j {
        assert_eq!(d.get([i, j]).to_bits(), v.get(i).to_bits());
    } else {
        assert_eq!(d.get([i, j]), 0.0);
    }
}

#[kani::proof]
#[kani::unwind(12)]
#[kani::stub(crate::array::lu_inverse_faer, stub_lu_inverse_faer)]
fn matrix_try_inverse_1x1_and_2x2_no_panic() {
    // 1x1 bounded finite + explicit non-finite checks
    let m1 = Matrix::<f64, 1, 1>::from_buf([[any_bounded_f64(1e100)]]);
    match m1.try_inverse() {
        Ok(inv) => {
            assert!(inv.as_slice()[0].is_finite());
        }
        Err(Error::SingularMatrix) => {}
        Err(_) => unreachable!("finite 1x1 must return Ok or SingularMatrix"),
    }
    assert!(matches!(
        Matrix::<f64, 1, 1>::from_buf([[f64::NAN]]).try_inverse(),
        Err(Error::NonFinite)
    ));
    assert!(matches!(
        Matrix::<f64, 1, 1>::from_buf([[f64::INFINITY]]).try_inverse(),
        Err(Error::NonFinite)
    ));

    // 2x2 bounded finite (entries <= 1e100 so det never overflows to Inf - Inf) + non-finite check
    let m2 = Matrix::<f64, 2, 2>::from_buf([
        [any_bounded_f64(1e100), any_bounded_f64(1e100)],
        [any_bounded_f64(1e100), any_bounded_f64(1e100)],
    ]);
    match m2.try_inverse() {
        Ok(inv) => {
            assert!(inv.as_slice().iter().all(|x| x.is_finite()));
        }
        Err(Error::SingularMatrix) => {}
        Err(_) => unreachable!("finite 2x2 must return Ok or SingularMatrix"),
    }
    assert!(matches!(
        Matrix::<f64, 2, 2>::from_buf([[1.0, f64::NAN], [0.0, 1.0]]).try_inverse(),
        Err(Error::NonFinite)
    ));
}

#[kani::proof]
#[kani::unwind(12)]
#[kani::stub(crate::array::lu_inverse_faer, stub_lu_inverse_faer)]
fn matrix_try_inverse_3x3_no_panic() {
    // 3x3 bounded finite f32 (entries <= 1e6 so det <= 6e18 never overflows f32) + non-finite check
    let m3 = Matrix::<f32, 3, 3>::from_buf([
        [
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
        ],
        [
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
        ],
        [
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
            any_bounded_f32(1e6),
        ],
    ]);
    match m3.try_inverse() {
        Ok(inv) => {
            assert!(inv.as_slice().iter().all(|x| x.is_finite()));
        }
        Err(Error::SingularMatrix) => {}
        Err(_) => unreachable!("finite 3x3 must return Ok or SingularMatrix"),
    }
    assert!(matches!(
        Matrix::<f32, 3, 3>::from_buf([
            [1.0, 0.0, 0.0],
            [0.0, f32::INFINITY, 0.0],
            [0.0, 0.0, 1.0],
        ])
        .try_inverse(),
        Err(Error::NonFinite)
    ));
}

#[kani::proof]
#[kani::unwind(8)]
#[kani::stub(crate::array::lu_inverse_faer, stub_lu_inverse_faer)]
fn matrix_try_inverse_2x2_correct() {
    // Integer-valued 2x2 f32 matrix with small entries so determinant is exact
    let a: i8 = kani::any();
    let b: i8 = kani::any();
    let c: i8 = kani::any();
    let d: i8 = kani::any();
    kani::assume((-8..=8).contains(&a) && (-8..=8).contains(&b));
    kani::assume((-8..=8).contains(&c) && (-8..=8).contains(&d));
    let det = (a as i32) * (d as i32) - (b as i32) * (c as i32);

    let m = Matrix::<f32, 2, 2>::from_buf([[a as f32, b as f32], [c as f32, d as f32]]);
    match m.try_inverse() {
        Ok(inv) => {
            assert_ne!(det, 0);
            let p00 = m.buf[0][0] * inv.buf[0][0] + m.buf[0][1] * inv.buf[1][0];
            let p01 = m.buf[0][0] * inv.buf[0][1] + m.buf[0][1] * inv.buf[1][1];
            let p10 = m.buf[1][0] * inv.buf[0][0] + m.buf[1][1] * inv.buf[1][0];
            let p11 = m.buf[1][0] * inv.buf[0][1] + m.buf[1][1] * inv.buf[1][1];
            assert!((p00 - 1.0).abs() < 1e-5);
            assert!(p01.abs() < 1e-5);
            assert!(p10.abs() < 1e-5);
            assert!((p11 - 1.0).abs() < 1e-5);
        }
        Err(Error::SingularMatrix) => {
            assert_eq!(det, 0);
        }
        Err(_) => unreachable!("finite 2x2 matrix must return Ok or SingularMatrix"),
    }
}

#[kani::proof]
#[kani::unwind(12)]
#[kani::stub(crate::array::lu_inverse_faer, stub_lu_inverse_faer)]
#[kani::stub(crate::array::cholesky_faer, stub_cholesky_faer)]
fn dyn_matrix_error_modes_no_panic() {
    // Non-square (2, 3) returns NonSquareMatrix without panicking
    let rect: Array<f64, (Dyn, Dyn)> = Array::zeroed(&[2, 3]);
    assert!(matches!(rect.try_inverse(), Err(Error::NonSquareMatrix)));
    assert!(matches!(rect.try_lu_inverse(), Err(Error::NonSquareMatrix)));
    assert!(matches!(rect.try_cholesky(), Err(Error::NonSquareMatrix)));

    // 0x0 succeeds without panicking
    let empty: Array<f64, (Dyn, Dyn)> = Array::zeroed(&[0, 0]);
    assert!(empty.try_inverse().is_ok());
    assert!(empty.try_lu_inverse().is_ok());
    assert!(empty.try_cholesky().is_ok());

    // Mismatched ArrayViewMut (corrupted shape vs buffer len) must return Err, not panic
    let mut raw = [1.0f64, 2.0];
    let shape = [2usize, 2usize];
    let view_mut = ArrayViewMut::from_buf_shape_unchecked(&mut raw, &shape);
    let mut bad_mat = ArrayMut::<f64, (Dyn, Dyn)>::from_buf(view_mut);
    assert!(matches!(
        bad_mat.try_lu_inverse_mut(),
        Err(Error::NonSquareMatrix)
    ));
    assert!(matches!(
        bad_mat.try_cholesky_mut(),
        Err(Error::NonSquareMatrix)
    ));

    // Non-finite entry must return Err(Error::NonFinite)
    let mut nan_raw = [1.0f64, f64::NAN, 0.0, 1.0];
    let nan_view = ArrayViewMut::from_buf_shape_unchecked(&mut nan_raw, &shape);
    let mut nan_mat = ArrayMut::<f64, (Dyn, Dyn)>::from_buf(nan_view);
    assert!(matches!(
        nan_mat.try_lu_inverse_mut(),
        Err(Error::NonFinite)
    ));
    assert!(matches!(nan_mat.try_cholesky_mut(), Err(Error::NonFinite)));
}

#[kani::proof]
#[kani::unwind(14)]
fn look_at_rh_collinear_axes_finite() {
    // Check all 6 cardinal axes (including ±y_axis with up = ±y_axis) and non-unit dir
    let axes = [
        Vector3::<f64>::new(2.0, 0.0, 0.0),
        Vector3::<f64>::new(-1.0, 0.0, 0.0),
        Vector3::<f64>::new(0.0, 3.0, 0.0),
        Vector3::<f64>::new(0.0, -1.0, 0.0),
        Vector3::<f64>::new(0.0, 0.0, 1.0),
        Vector3::<f64>::new(0.0, 0.0, -1.0),
    ];
    let i: usize = kani::any();
    let j: usize = kani::any();
    kani::assume(i < 6 && j < 6);
    let m = Matrix3::look_at_rh(axes[i], axes[j]);
    assert!(m.as_slice().iter().all(|x| x.is_finite()));
}

// ---------------------------------------------------------------------------
// 3. Quaternions, MRPs, Spatial Algebra, and 6-DoF (panic-freedom & correctness)
// ---------------------------------------------------------------------------

fn any_nonzero_bounded_f32(min: f32, max: f32) -> f32 {
    let x: f32 = kani::any();
    kani::assume(x.is_finite() && x.abs() >= min && x.abs() <= max);
    x
}

#[kani::proof]
#[kani::unwind(12)]
fn quaternion_and_mrp_ops_no_panic_no_nan() {
    let q1 = Quaternion::<f32>::new(
        any_nonzero_bounded_f32(0.1, 10.0),
        any_bounded_f32(10.0),
        any_bounded_f32(10.0),
        any_bounded_f32(10.0),
    );
    let q2 = Quaternion::<f32>::new(
        any_nonzero_bounded_f32(0.1, 10.0),
        any_bounded_f32(10.0),
        any_bounded_f32(10.0),
        any_bounded_f32(10.0),
    );
    let v = Vector3::<f32>::new(
        any_bounded_f32(1e3),
        any_bounded_f32(1e3),
        any_bounded_f32(1e3),
    );

    let _ = q1.parts();
    let _ = q1.conjugate();
    let _ = q1.inverse();
    let _ = q1 * q2;
    let _ = q1 + q2;
    let _ = q1 * v;
    if q1.parts()[3] > -0.5 {
        let _ = q1.mrp();
    }

    let m = MRP::<f32>(v);
    let _ = Quaternion::from(&m);
    let _ = m + m;
}

#[kani::proof]
#[kani::unwind(12)]
fn quaternion_algebra_identities() {
    let q = Quaternion::<f64>(Vector::from_buf(kani::any()));
    kani::assume(q.0.as_slice().iter().all(|x| x.is_finite()));

    // Double conjugate is exact identity
    let cc = q.conjugate().conjugate();
    for i in 0..4 {
        assert_eq!(cc.0.get(i), q.0.get(i));
    }

    // Identity quaternion is exact left & right multiplicative identity
    let id = Quaternion::<f64>::identity();
    let lq = id * q;
    let qr = q * id;
    for i in 0..4 {
        assert_eq!(lq.0.get(i), q.0.get(i));
        assert_eq!(qr.0.get(i), q.0.get(i));
    }
}

#[kani::proof]
#[kani::unwind(12)]
fn spatial_refs_match_owned_and_no_panic() {
    let st = SpatialTransform::<f64> {
        inner: Vector::from_buf(kani::any()),
    };
    let sm = SpatialMotion::<f64> {
        inner: Vector::from_buf(kani::any()),
    };
    let sf = SpatialForce::<f64> {
        inner: Vector::from_buf(kani::any()),
    };
    let si = SpatialInertia::<f64> {
        inner: Vector::from_buf(kani::any()),
    };

    // Every `*_ref()` accessor is panic-free and bit-identical to its owned counterpart
    for i in 0..3 {
        assert_eq!(
            st.linear_ref().as_slice()[i].to_bits(),
            st.linear().as_slice()[i].to_bits()
        );
        assert_eq!(
            sf.torque_ref().as_slice()[i].to_bits(),
            sf.torque().as_slice()[i].to_bits()
        );
        assert_eq!(
            sf.force_ref().as_slice()[i].to_bits(),
            sf.force().as_slice()[i].to_bits()
        );
        assert_eq!(
            si.inertia_diag_ref().as_slice()[i].to_bits(),
            si.inertia_diag().as_slice()[i].to_bits()
        );
        assert_eq!(
            si.momentum_ref().as_slice()[i].to_bits(),
            si.momentum().as_slice()[i].to_bits()
        );
        assert_eq!(
            sm.angular_ref().as_slice()[i].to_bits(),
            sm.angular().as_slice()[i].to_bits()
        );
        assert_eq!(
            sm.linear_ref().as_slice()[i].to_bits(),
            sm.linear().as_slice()[i].to_bits()
        );
    }
}

#[kani::proof]
#[kani::unwind(12)]
fn spatial_motion_and_force_ops_no_panic_no_nan() {
    let v1 = Vector3::new(
        any_bounded_f64(1e3),
        any_bounded_f64(1e3),
        any_bounded_f64(1e3),
    );
    let v2 = Vector3::new(
        any_bounded_f64(1e3),
        any_bounded_f64(1e3),
        any_bounded_f64(1e3),
    );
    let sm1 = SpatialMotion::new(v1, v2);
    let sm2 = SpatialMotion::new(v2, v1);
    let sf1 = SpatialForce::new(v1, v2);
    let sf2 = SpatialForce::new(v2, v1);
    let inertia_diag = Vector3::new(
        any_nonzero_bounded_f64(0.1, 1e3),
        any_nonzero_bounded_f64(0.1, 1e3),
        any_nonzero_bounded_f64(0.1, 1e3),
    );
    let si = SpatialInertia::new(inertia_diag, v1, any_nonzero_bounded_f64(0.1, 1e3));

    let _ = sf1 + sf2;
    let _ = sf1 / si;
    let _ = si * sm1;
    let _ = sm1.cross(&sm2);
    let _ = sm1.cross_dual(&sf1);
    let _ = sm1 + sm2;
    let _ = sm1 * 0.5;
    let _ = 0.5 * sm1;
}

#[kani::proof]
#[kani::unwind(12)]
fn spatial_transform_ops_no_panic_no_nan() {
    // Non-trivial unit quaternion (all 4 components non-zero) + symbolic translations/velocities
    let q1 = Quaternion::<f32>::new(0.5, 0.5, 0.5, 0.5);
    let q2 = Quaternion::<f32>::new(
        any_nonzero_bounded_f32(0.5, 4.0),
        any_bounded_f32(4.0),
        any_bounded_f32(4.0),
        any_bounded_f32(4.0),
    );
    let v1 = Vector3::new(
        any_bounded_f32(1e2),
        any_bounded_f32(1e2),
        any_bounded_f32(1e2),
    );
    let v2 = Vector3::new(
        any_bounded_f32(1e2),
        any_bounded_f32(1e2),
        any_bounded_f32(1e2),
    );
    let st1 = SpatialTransform::new(q1, v1);
    let st2 = SpatialTransform::new(q2, v2);
    let sm1 = SpatialMotion::new(v1, v2);

    let _ = st1 * st2;
    let _ = st1 + st2;
    let _ = sm1.offset(st1);
}

#[kani::proof]
#[kani::unwind(10)]
fn six_dof_du_no_panic_no_nan() {
    // Non-trivial unit orientation with symbolic velocity and angular rate
    let q = Quaternion::<f64>::new(0.5, 0.5, 0.5, 0.5);
    let vx: i8 = kani::any();
    let vy: i8 = kani::any();
    let vz: i8 = kani::any();
    let wx: i8 = kani::any();
    let wy: i8 = kani::any();
    let wz: i8 = kani::any();
    kani::assume((-2..=2).contains(&vx) && (-2..=2).contains(&vy) && (-2..=2).contains(&vz));
    kani::assume((-2..=2).contains(&wx) && (-2..=2).contains(&wy) && (-2..=2).contains(&wz));
    let v = Vector3::new(vx as f64, vy as f64, vz as f64);
    let w = Vector3::new(wx as f64, wy as f64, wz as f64);

    let body = Body {
        pos: SpatialTransform::new(q, v),
        vel: SpatialMotion::new(w, v),
        accel: SpatialMotion::zero(),
        inertia: SpatialInertia::new(Vector3::new(1.0, 2.0, 4.0), Vector3::zeros(), 2.0),
        force: SpatialForce::zero(),
    };
    let force = SpatialForce::new(Vector3::new(1.0, -2.0, 3.0), Vector3::new(0.5, -1.5, 2.0));

    let du = DU::from_body_force(&body, force);
    let scaled = 0.125 * &du;
    let _ = du + scaled;
}

#[kani::proof]
#[kani::unwind(12)]
fn rk4_integrator_no_panic_no_nan() {
    let dt = any_bounded_f64(10.0);
    let state = Vector::<f64, 2>::from_buf([any_bounded_f64(1e3), any_bounded_f64(1e3)]);
    let out = rk4(dt, &state, |u| {
        let [_x, v] = u.parts();
        Vector::from_arr([v, 0.0])
    });
    assert!(out.as_slice()[0].is_finite());
    assert!(out.as_slice()[1].is_finite());
}
