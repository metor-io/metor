#[cfg(feature = "earth")]
pub mod earth;
#[cfg(feature = "earth")]
pub mod iers;

use core::ops::Mul;

use nox::{
    Array, Const, Dim, DotDim, DottedOutput, Field, Matrix, RealField, ShapeConstraint, Storage,
};

pub trait Frame {}

pub struct Transform<T: Field, A: Frame, B: Frame> {
    dcm: Matrix<T, 3, 3>,
    phantom: std::marker::PhantomData<(A, B)>,
}

impl<T: Field, A: Frame, B: Frame> From<Matrix<T, 3, 3>> for Transform<T, A, B> {
    fn from(val: Matrix<T, 3, 3>) -> Self {
        Transform {
            dcm: val,
            phantom: std::marker::PhantomData,
        }
    }
}

pub type DCM<T, A, B> = Transform<T, A, B>;

impl<T: RealField, A: Frame, B: Frame> DCM<T, A, B> {
    pub fn dot<D2: Dim, S2: Storage<T, D2>>(
        &self,
        right: &Array<T, D2, S2>,
    ) -> DottedOutput<T, (Const<3>, Const<3>), D2>
    where
        ShapeConstraint: DotDim<(Const<3>, Const<3>), D2>,
    {
        self.dcm.dot(right)
    }
}

impl<T: RealField, A: Frame, B: Frame, C: Frame> Mul<DCM<T, A, B>> for DCM<T, B, C> {
    type Output = DCM<T, A, C>;

    fn mul(self, rhs: DCM<T, A, B>) -> Self::Output {
        DCM {
            dcm: self.dcm.dot(&rhs.dcm),
            phantom: std::marker::PhantomData,
        }
    }
}

impl<T: RealField, A: Frame, B: Frame> Transform<T, A, B> {
    fn inverse(&self) -> Transform<T, B, A> {
        Transform {
            dcm: self.dcm.transpose(),
            phantom: std::marker::PhantomData,
        }
    }
}
