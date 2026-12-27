use std::io;

use metor_proto::types::{ComponentId, PacketId};
use metor_proto_wkt::{ErrorResponse, StreamId};
use thiserror::Error;
#[derive(Debug, Error)]
pub enum Error {
    #[error("map overflow")]
    MapOverflow,
    #[error("stellarator {0}")]
    Stellar(stellarator::Error),
    #[error("io {0}")]
    Io(#[from] std::io::Error),
    #[error("impeller_stella {0}")]
    ImpellerStella(metor_proto_stellar::Error),
    #[error("impeller {0}")]
    Impeller(#[from] metor_proto::error::Error),
    #[error("component not found {0}")]
    ComponentNotFound(ComponentId),
    #[error("postcard error {0}")]
    Postcard(#[from] postcard::Error),
    #[error("invalid component id")]
    InvalidComponentId,
    #[error("timestamp precedes latest entry")]
    TimeTravel,
    #[cfg(feature = "sql")]
    #[error("datafusion {0}")]
    DataFusion(#[from] datafusion::error::DataFusionError),
    #[cfg(feature = "sql")]
    #[error("arrow {0}")]
    Arrow(#[from] arrow::error::ArrowError),
    #[error("stream not found {0}")]
    StreamNotFound(StreamId),
    #[error("time range out of bounds")]
    TimeRangeOutOfBounds,
    #[error("a {0} byte sample does not fit a time series response")]
    ComponentTooLarge(usize),
    #[error("time series data is shorter than its timestamps")]
    SeriesTruncated,
    #[error("invalid msg id")]
    InvalidMsgId,
    #[error("msg not found {0:?}")]
    MsgNotFound(PacketId),
    #[error("bad message")]
    BadMessage,
    #[error(
        "`{0}` can't name a notebook: use letters, digits, spaces, `-` and `_`, up to 100 of them"
    )]
    InvalidNotebookName(String),
    #[error("unsupported archive format")]
    UnsupportedArchiveFormat,
    #[error("unsupported manifest version {0}")]
    UnsupportedManifestVersion(u32),
    #[cfg(feature = "parquet")]
    #[error("parquet {0}")]
    Parquet(#[from] parquet::errors::ParquetError),
    #[error("schema mismatch")]
    SchemaMismatch,
    #[error("vtable id {0:?} is registered with a different vtable")]
    VTableConflict(PacketId),
    #[error("store {0}")]
    Store(#[from] crate::store::StoreError),
}

impl From<metor_proto_stellar::Error> for Error {
    fn from(value: metor_proto_stellar::Error) -> Self {
        match value {
            metor_proto_stellar::Error::Stellar(error) => Error::from(error),
            err => Error::ImpellerStella(err),
        }
    }
}

impl From<stellarator::Error> for Error {
    fn from(value: stellarator::Error) -> Self {
        match value {
            stellarator::Error::Io(err) => Error::from(err),
            err => Error::Stellar(err),
        }
    }
}

impl Error {
    pub fn is_stream_closed(&self) -> bool {
        match self {
            Error::Stellar(stellarator::Error::EOF) => true,
            Error::Io(err)
                if err.kind() == io::ErrorKind::BrokenPipe
                    || err.kind() == io::ErrorKind::ConnectionReset =>
            {
                true
            }
            _ => false,
        }
    }
}

impl From<Error> for ErrorResponse {
    fn from(val: Error) -> Self {
        ErrorResponse {
            description: val.to_string(),
        }
    }
}
