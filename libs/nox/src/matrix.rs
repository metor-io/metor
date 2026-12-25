//! Fixed-size matrix aliases and operations (working seamlessly on owned and borrowed storage).
use crate::{
    Array, ArrayMut, ArrayRef, Const, Dim, Error, NonScalarDim, NonTupleDim, RealField, SquareDim,
    Storage, Vector,
};

/// A fixed-size 2D matrix backed by storage `S` (owned `[[T; C]; R]` by default).
pub type Matrix<T, const R: usize, const C: usize, S = [[T; C]; R]> =
    Array<T, (Const<R>, Const<C>), S>;

pub type Matrix3<T, S = [[T; 3]; 3]> = Matrix<T, 3, 3, S>;
pub type Mat3<T, S = [[T; 3]; 3]> = Matrix3<T, S>;
pub type Matrix3x6<T, S = [[T; 6]; 3]> = Matrix<T, 3, 6, S>;
pub type Matrix4<T, S = [[T; 4]; 4]> = Matrix<T, 4, 4, S>;
pub type Matrix5<T, S = [[T; 5]; 5]> = Matrix<T, 5, 5, S>;
pub type Matrix6<T, S = [[T; 6]; 6]> = Matrix<T, 6, 6, S>;
pub type Matrix6x3<T, S = [[T; 3]; 6]> = Matrix<T, 6, 3, S>;

pub type MatrixRef<'a, T, const R: usize, const C: usize> = ArrayRef<'a, T, (Const<R>, Const<C>)>;
pub type MatrixMut<'a, T, const R: usize, const C: usize> = ArrayMut<'a, T, (Const<R>, Const<C>)>;

impl<const R: usize, const C: usize, T: RealField> Matrix<T, R, C> {
    pub fn from_rows<S: Storage<T, Const<C>>>(rows: [Vector<T, C, S>; R]) -> Self {
        Self::from_buf(rows.map(|row| row.parts()))
    }
}

impl<T: RealField, D: Dim, S: Storage<T, (D, D)>> Array<T, (D, D), S>
where
    D: NonTupleDim + NonScalarDim,
    (D, D): Dim + SquareDim<SideDim = D>,
{
    pub fn try_inverse(&self) -> Result<Array<T, (D, D)>, Error> {
        let shape = self.shape();
        if shape.len() != 2 || shape[0] != shape[1] {
            return Err(Error::NonSquareMatrix);
        }
        if !self.as_slice().iter().all(|x| x.is_finite()) {
            return Err(Error::NonFinite);
        }
        match shape[0] {
            0 => Ok(Array::zeroed(&[0, 0])),
            1 => {
                let a = self.get([0, 0]);
                if a == T::ZERO {
                    return Err(Error::SingularMatrix);
                }
                let inv = T::ONE / a;
                if !inv.is_finite() {
                    return Err(Error::SingularMatrix);
                }
                Ok(Array::from_scalars_with_shape([inv], &[1, 1]))
            }
            2 => {
                let m11 = self.get([0, 0]);
                let m12 = self.get([0, 1]);
                let m21 = self.get([1, 0]);
                let m22 = self.get([1, 1]);

                let determinant = m11 * m22 - m21 * m12;
                if determinant == T::ZERO || !determinant.is_finite() {
                    return Err(Error::SingularMatrix);
                }

                let parts = [
                    m22 / determinant,
                    -m12 / determinant,
                    -m21 / determinant,
                    m11 / determinant,
                ];
                if !parts.iter().all(|x| x.is_finite()) {
                    return Err(Error::SingularMatrix);
                }
                Ok(Array::from_scalars_with_shape(parts, &[2, 2]))
            }
            3 => {
                let m11 = self.get([0, 0]);
                let m12 = self.get([0, 1]);
                let m13 = self.get([0, 2]);

                let m21 = self.get([1, 0]);
                let m22 = self.get([1, 1]);
                let m23 = self.get([1, 2]);

                let m31 = self.get([2, 0]);
                let m32 = self.get([2, 1]);
                let m33 = self.get([2, 2]);

                let minor_m12_m23 = m22 * m33 - m32 * m23;
                let minor_m11_m23 = m21 * m33 - m31 * m23;
                let minor_m11_m22 = m21 * m32 - m31 * m22;

                let determinant =
                    m11 * minor_m12_m23 - m12 * minor_m11_m23 + m13 * minor_m11_m22;
                if determinant == T::ZERO || !determinant.is_finite() {
                    return Err(Error::SingularMatrix);
                }

                let parts = [
                    minor_m12_m23 / determinant,
                    (m13 * m32 - m33 * m12) / determinant,
                    (m12 * m23 - m22 * m13) / determinant,
                    -minor_m11_m23 / determinant,
                    (m11 * m33 - m31 * m13) / determinant,
                    (m13 * m21 - m23 * m11) / determinant,
                    minor_m11_m22 / determinant,
                    (m12 * m31 - m32 * m11) / determinant,
                    (m11 * m22 - m21 * m12) / determinant,
                ];
                if !parts.iter().all(|x| x.is_finite()) {
                    return Err(Error::SingularMatrix);
                }
                Ok(Array::from_scalars_with_shape(parts, &[3, 3]))
            }
            _ => self.try_lu_inverse(),
        }
    }
}

impl<T: RealField> Matrix3<T> {
    pub fn look_at_rh<S1: Storage<T, Const<3>>, S2: Storage<T, Const<3>>>(
        dir: Vector<T, 3, S1>,
        up: Vector<T, 3, S2>,
    ) -> Self {
        let f = dir.normalize();
        let up_unit = up.normalize();
        let up = if !up_unit.as_slice().iter().all(|x| x.is_finite())
            || up_unit.dot(&f).abs() >= T::ONE - T::EPSILON * T::SIX
        {
            if f.y().abs() < T::ONE / T::TWO {
                Vector::y_axis()
            } else {
                Vector::x_axis()
            }
        } else {
            up.to_owned()
        };
        let s = f.cross(&up).normalize();
        let u = s.cross(&f);
        Self::from_rows([s, f, u]).transpose()
    }
}

#[cfg(test)]
mod tests {
    use crate::{Vector3, array};

    use super::*;

    #[test]
    fn test_add() {
        let a = array![[1.0f32, 2.0]];
        let b = array![[2.0, 3.0]];
        assert_eq!(a + b, array![[3.0, 5.0]]);
    }

    #[test]
    fn test_sub() {
        let a = array![[1.0f32, 2.0]];
        let b = array![[2.0, 3.0]];
        assert_eq!(a - b, array![[-1.0, -1.0]]);
    }

    #[test]
    fn test_mul() {
        let a = array![[1.0f32, 2.0], [2.0, 3.0]];
        let b = array![[2.0, 3.0], [4.0, 5.0]];
        assert_eq!(a * b, array![[2., 6.], [8., 15.]]);
    }

    #[test]
    fn test_fixed_slice() {
        let mat = array![[1.0f32, 2.0, 3.0, 4.0]];
        let out = mat.fixed_slice::<(Const<1>, Const<1>)>(&[0, 2]);
        assert_eq!(out, array![[3.0]]);
    }

    #[test]
    fn test_eye() {
        let out = Matrix::<f32, 3, 3>::eye();
        assert_eq!(
            out,
            array![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
        );
    }

    #[test]
    fn test_diag() {
        let out = Matrix::<f32, 3, 3>::from_diag(array![1.0, 4.0, 8.0]);
        assert_eq!(
            out,
            array![[1.0, 0.0, 0.0], [0.0, 4.0, 0.0], [0.0, 0.0, 8.0]]
        );
    }

    #[test]
    fn test_from_rows() {
        let out = Matrix::<f32, 3, 3>::from_rows([
            array![1.0, 2.0, 3.0],
            array![4.0, 5.0, 6.0],
            array![7.0, 8.0, 9.0],
        ]);
        assert_eq!(
            out,
            array![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0], [7.0, 8.0, 9.0]]
        );
    }

    #[test]
    fn test_look_at() {
        let expected = array![
            [
                -0.9486832980505139,
                0.2672612419124244,
                -0.16903085094570333
            ],
            [0.0, 0.5345224838248488, 0.8451542547285167],
            [0.31622776601683794, 0.8017837257372732, -0.50709255283711]
        ];
        assert_eq!(
            Matrix3::look_at_rh(Vector3::new(1.0, 2.0, 3.0).normalize(), Vector3::y_axis()),
            expected
        );

        let m: Matrix3<f64> =
            Matrix3::look_at_rh(Vector3::new(0.0, 1.0, 0.0).normalize(), Vector3::z_axis());
        assert_eq!(m, Matrix3::eye());

        let m: Matrix3<f64> =
            Matrix3::look_at_rh(Vector3::new(1.0, 0.0, 0.0).normalize(), Vector3::y_axis());
        assert_eq!(m.dot(&array![0.0, 0.0, -1.0]), array![0.0, -1.0, 0.0]);
    }
}
