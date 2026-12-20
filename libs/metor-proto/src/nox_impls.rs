use crate::{
    com_de::{AsComponentView, FromComponentView},
    component::{Component, PrimTypeElem},
    error::Error,
    schema::Schema,
    types::ComponentView,
    util::concat_str,
};
use nox::{Array, ConstDim, Dim, Field, array::ArrayViewExt};

macro_rules! impl_array {
    ($ty:tt, $prim:tt) => {
        impl<D: nox::Dim + nox::ConstDim> AsComponentView for nox::Array<$ty, D> {
            fn as_component_view(&self) -> ComponentView<'_> {
                ComponentView::$prim(self.view())
            }
        }

        impl<D: nox::Dim + nox::ConstDim> FromComponentView for nox::Array<$ty, D> {
            fn from_component_view(view: ComponentView<'_>) -> Result<Self, Error> {
                let ComponentView::$prim(view) = view else {
                    return Err(Error::InvalidComponentData);
                };
                view.try_to_owned().ok_or(Error::InvalidComponentData)
            }
        }
    };
}

impl_array!(f32, F32);
impl_array!(f64, F64);
impl_array!(i16, I16);
impl_array!(i32, I32);
impl_array!(i64, I64);
impl_array!(u16, U16);
impl_array!(u32, U32);
impl_array!(u64, U64);
impl_array!(bool, Bool);

macro_rules! impl_spatial_ty {
    ($ty:ident, $len:literal) => {
        impl<T> FromComponentView for nox::$ty<T>
        where
            T: Field,
            nox::Vector<T, $len>: FromComponentView,
        {
            fn from_component_view(view: ComponentView<'_>) -> Result<Self, Error> {
                let inner = nox::Vector::<T, $len>::from_component_view(view)?;
                Ok(nox::$ty { inner })
            }
        }

        impl<T> AsComponentView for nox::$ty<T>
        where
            T: Field,
            nox::Vector<T, $len>: AsComponentView,
        {
            fn as_component_view(&self) -> ComponentView<'_> {
                self.inner.as_component_view()
            }
        }
    };
}

impl_spatial_ty!(SpatialMotion, 6);
impl_spatial_ty!(SpatialTransform, 7);
impl_spatial_ty!(SpatialForce, 6);
impl_spatial_ty!(SpatialInertia, 7);

impl<T> FromComponentView for nox::Quaternion<T>
where
    T: Field,
    nox::Vector<T, 4>: FromComponentView,
{
    fn from_component_view(view: ComponentView<'_>) -> Result<Self, Error> {
        let inner = nox::Vector::<T, 4>::from_component_view(view)?;
        Ok(nox::Quaternion(inner))
    }
}

impl<T> AsComponentView for nox::Quaternion<T>
where
    T: Field,
    nox::Vector<T, 4>: AsComponentView,
{
    fn as_component_view(&self) -> ComponentView<'_> {
        self.0.as_component_view()
    }
}

impl<T> Component for nox::SpatialTransform<T>
where
    T: Field + PrimTypeElem,
{
    const NAME: &'static str = concat_str!("spatial_transform_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, [7usize]).unwrap()
    }
}

impl<T> Component for nox::SpatialMotion<T>
where
    T: Field + PrimTypeElem,
{
    const NAME: &'static str = concat_str!("spatial_motion_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, [6usize]).unwrap()
    }
}

impl<T> Component for nox::SpatialForce<T>
where
    T: Field + PrimTypeElem,
{
    const NAME: &'static str = concat_str!("spatial_force_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, [6usize]).unwrap()
    }
}

impl<T> Component for nox::SpatialInertia<T>
where
    T: Field + PrimTypeElem,
{
    const NAME: &'static str = concat_str!("spatial_inertia_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, [7usize]).unwrap()
    }
}

impl<T> Component for nox::Quaternion<T>
where
    T: Field + PrimTypeElem,
{
    const NAME: &'static str = concat_str!("quaternion_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, [4usize]).unwrap()
    }
}

impl<T, D> Component for Array<T, D>
where
    T: Field + PrimTypeElem,
    D: Dim + ConstDim,
{
    const NAME: &'static str = concat_str!("tensor_", T::PRIM_TYPE.as_str());

    #[cfg(feature = "alloc")]
    fn schema() -> Schema<Vec<u64>> {
        Schema::new(T::PRIM_TYPE, D::DIM).unwrap()
    }
}
