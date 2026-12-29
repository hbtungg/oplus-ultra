//! Error types for `oplus-core-proto`.

use thiserror::Error;

pub type Result<T> = std::result::Result<T, ProtoError>;

#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("malformed frame: {0}")]
    MalformedFrame(String),

    #[error("missing required field: {0}")]
    MissingField(&'static str),

    #[error("invalid field value for {field}: {detail}")]
    InvalidField { field: &'static str, detail: String },

    #[error("frame too large: {len} bytes exceeds limit {max}")]
    FrameTooLarge { len: usize, max: usize },

    #[error("crypto error: {0}")]
    Crypto(String),

    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
}
