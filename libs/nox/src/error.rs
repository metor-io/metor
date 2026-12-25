//! Provides error definitions.
use thiserror::Error;

/// Enumerates possible error types that can occur within Nox array operations.
#[derive(Error, Debug)]
pub enum Error {
    #[error("concat dim failed with dims")]
    InvalidConcatDims,

    /// Error when Cholesky factorization encounters a non-positive pivot.
    #[error("matrix cholesky failed: {0}")]
    Cholesky(#[from] faer::linalg::cholesky::llt::factor::LltError),

    /// Error when a matrix is not square (e.g. non-square dynamic matrix in inverse or Cholesky).
    #[error("expected a square 2D matrix")]
    NonSquareMatrix,

    /// Error when a matrix is singular or numerically non-invertible.
    #[error("matrix is singular")]
    SingularMatrix,

    /// Error when an input contains NaN or infinite values.
    #[error("matrix contains non-finite values")]
    NonFinite,

    /// faer stack overflow error
    #[error("size overflow")]
    SizeOverflow,
}
