//! Pure, zero-I/O protocol framing, models, and parsers for `oplus-ultra`.

pub mod cast;
pub mod databus;
pub mod dbr;
pub mod error;
pub mod oshare;
pub mod panta;
pub mod panta_wire;
pub mod scp;
pub mod scp_wire;
pub mod sdp;
pub mod ukey2;

pub use error::{ProtoError, Result};
