//! dav1d, one packet in, one picture out.

use std::ptr;

use anyhow::{bail, ensure, Result};

use crate::color;
use crate::sys;
use crate::Rgb;

const EAGAIN: i32 = 11;
/// Pixels in a picture, at most: a screen of 16384 x 8192.
const MAX_PIXELS: u32 = 1 << 27;

/// Packets go in their order, starting from a key one.
pub struct Decoder {
    context: *mut sys::Dav1dContext,
}

// The context is used by one thread at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self> {
        let mut settings = sys::Dav1dSettings::default();
        let mut context = ptr::null_mut();
        // SAFETY: settings are filled by the library before being changed.
        unsafe {
            sys::dav1d_default_settings(&mut settings);
            settings.n_threads = 1;
            settings.max_frame_delay = 1;
            settings.frame_size_limit = MAX_PIXELS;
            let e = sys::dav1d_open(&mut context, &settings);
            ensure!(e == 0 && !context.is_null(), "dav1d: cannot start ({e})");
        }
        Ok(Self { context })
    }

    /// Forgets the pictures before: the next packet must be a key one.
    pub fn reset(&mut self) {
        // SAFETY: the context is live.
        unsafe { sys::dav1d_flush(self.context) }
    }

    pub fn decode(&mut self, packet: &[u8]) -> Result<Rgb> {
        self.decode_within(packet, u32::MAX)
    }

    /// Made smaller by a whole factor, if needed, so that no side is longer
    /// than `limit`: cheaper than the whole picture, made smaller afterwards.
    pub fn decode_within(&mut self, packet: &[u8], limit: u32) -> Result<Rgb> {
        self.send(packet, Some(limit.max(1)))
            .map(|rgb| rgb.expect("asked for"))
    }

    /// Decodes it for the pictures after it, without making it RGB.
    pub fn skip(&mut self, packet: &[u8]) -> Result<()> {
        self.send(packet, None).map(|_| ())
    }

    fn send(&mut self, packet: &[u8], limit: Option<u32>) -> Result<Option<Rgb>> {
        ensure!(!packet.is_empty(), "empty packet");
        // SAFETY: data is allocated by dav1d and filled before it is sent;
        // what dav1d does not take is released.
        unsafe {
            let mut data = sys::Dav1dData::default();
            let buffer = sys::dav1d_data_create(&mut data, packet.len());
            ensure!(!buffer.is_null(), "dav1d: out of memory");
            ptr::copy_nonoverlapping(packet.as_ptr(), buffer, packet.len());
            let sent = sys::dav1d_send_data(self.context, &mut data);
            if data.sz > 0 {
                sys::dav1d_data_unref(&mut data);
            }
            ensure!(sent == 0, "dav1d: packet refused ({sent})");
            let mut picture = sys::Dav1dPicture::default();
            let got = sys::dav1d_get_picture(self.context, &mut picture);
            if got == -EAGAIN {
                bail!("dav1d: the packet made no picture");
            }
            ensure!(got == 0, "dav1d: broken packet ({got})");
            let rgb = limit.map(|limit| convert(&picture, limit)).transpose();
            sys::dav1d_picture_unref(&mut picture);
            rgb
        }
    }
}

/// SAFETY: `p` must be a picture handed out by dav1d.
unsafe fn convert(p: &sys::Dav1dPicture, limit: u32) -> Result<Rgb> {
    let (w, h) = (p.p.w as usize, p.p.h as usize);
    ensure!(
        p.p.layout == sys::Dav1dPixelLayout_DAV1D_PIXEL_LAYOUT_I420 && p.p.bpc == 8,
        "not 8-bit 4:2:0 video"
    );
    ensure!(
        w > 0 && h > 0 && w % 2 == 0 && h % 2 == 0,
        "odd picture size {w}x{h}"
    );
    let (ys, uvs) = (p.stride[0] as usize, p.stride[1] as usize);
    let y = std::slice::from_raw_parts(p.data[0] as *const u8, ys * h);
    let u = std::slice::from_raw_parts(p.data[1] as *const u8, uvs * (h / 2));
    let v = std::slice::from_raw_parts(p.data[2] as *const u8, uvs * (h / 2));
    let factor = w.max(h).div_ceil(limit as usize);
    let (data, w, h) = color::to_rgb_reduced(y, ys, u, v, uvs, w, h, factor);
    Ok(Rgb {
        data,
        width: w as u32,
        height: h as u32,
    })
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the context is live until here.
        unsafe { sys::dav1d_close(&mut self.context) }
    }
}
