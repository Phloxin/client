// Encoding on the CPU: pictures in memory, their conversion to planar pictures, and libopenh264
// through FFmpeg.

pub mod convert;
#[cfg(feature = "encode")]
pub mod encoder;
#[cfg(feature = "encode")]
pub mod pattern;
pub mod picture;
pub mod scale;

#[cfg(feature = "encode")]
pub use encoder::SoftwareEncoder;
#[cfg(feature = "encode")]
pub use pattern::{MemoryPattern, pattern_source};
