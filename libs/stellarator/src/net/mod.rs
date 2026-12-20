#[cfg(target_family = "wasm")]
pub use crate::web::net::*;

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub use native::*;
