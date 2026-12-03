//! Screens as AV1 video: SVT-AV1 encodes, dav1d decodes, both built from
//! pinned sources by build.rs and linked statically.
//!
//! Each picture becomes one packet, at once (low delay): what was captured is
//! stored before the next capture, and nothing is lost to a crash. A packet
//! depends on those before it back to the last key packet, which carries the
//! sequence header too and so can be decoded on its own.

mod color;
mod decode;
mod encode;
#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    clippy::all
)]
mod sys {
    include!(concat!(env!("OUT_DIR"), "/bindings.rs"));
}

pub use decode::Decoder;
pub use encode::{Encoder, Settings};

/// Media type of the packets, in records.
pub const MEDIA: &str = "video/av1";

/// Smallest side SVT-AV1 accepts.
pub const MIN_SIDE: u32 = 64;

/// 8-bit RGB, rows without padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rgb {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// One encoded picture.
#[derive(Clone, Debug)]
pub struct Packet {
    pub data: Vec<u8>,
    /// Decodable on its own; the others need those before them.
    pub key: bool,
}

/// The size a picture is encoded at: 4:2:0 wants even sides, so an odd last
/// row or column is left out.
pub fn coded_size(width: u32, height: u32) -> (u32, u32) {
    (width & !1, height & !1)
}
