#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

pub mod array;
mod dim;
mod error;
mod fields;
mod integrators;
mod matrix;
mod mrp;
mod quaternion;
mod six_dof;
mod spatial;
pub mod utils;
mod vector;
#[cfg(kani)]
mod verify;

pub use array::{
    Array, ArrayMut, ArrayRef, ArrayView, ArrayViewExt, ArrayViewMut, DynBuf, OwnedStorage, Scalar,
    Storage, StorageMut,
};
pub use dim::*;
pub use error::*;
pub use fields::*;
pub use integrators::*;
pub use matrix::*;
pub use mrp::*;
pub use quaternion::*;
pub use six_dof::*;
pub use spatial::*;
pub use vector::*;
