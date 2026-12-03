//! SVT-AV1, one picture in, one packet out.

use std::ffi::CString;
use std::ptr;

use anyhow::{bail, ensure, Result};

use crate::color;
use crate::sys;
use crate::{coded_size, Packet, Rgb, MIN_SIDE};

/// Chosen on an hour of real screens (dev/bench/video.py, then
/// examples/replay.rs): text sharper than JPEG at 85 (luma PSNR 44 against
/// 42), colour a little softer (4:2:0 against JPEG's 4:4:4), at about a
/// quarter of the size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// 0 (slowest) to 13.
    pub preset: u8,
    /// 1 (best) to 63.
    pub crf: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            preset: 10,
            crf: 24,
        }
    }
}

pub struct Encoder {
    handle: *mut sys::EbComponentType,
    width: u32,
    height: u32,
    /// Sequence header, put in front of key packets that lack it.
    header: Vec<u8>,
    sent: i64,
}

// The handle is used by one thread at a time.
unsafe impl Send for Encoder {}

fn check(what: &str, e: sys::EbErrorType) -> Result<()> {
    ensure!(
        e == sys::EbErrorType_EB_ErrorNone,
        "SVT-AV1 {what}: error {e:#x}"
    );
    Ok(())
}

impl Encoder {
    /// For pictures of this size; odd sides lose their last row or column.
    pub fn new(width: u32, height: u32, settings: Settings) -> Result<Self> {
        let (width, height) = coded_size(width, height);
        ensure!(
            width >= MIN_SIDE && height >= MIN_SIDE,
            "a {width}x{height} picture is too small for video"
        );
        let mut handle = ptr::null_mut();
        let mut config = sys::EbSvtAv1EncConfiguration::default();
        // SAFETY: both are written by the call.
        check("init", unsafe {
            sys::svt_av1_enc_init_handle(&mut handle, &mut config)
        })?;
        let mut encoder = Self {
            handle,
            width,
            height,
            header: Vec::new(),
            sent: 0,
        };
        let preset = settings.preset.to_string();
        let crf = settings.crf.to_string();
        for (name, value) in [
            ("preset", preset.as_str()),
            ("crf", crf.as_str()),
            // One packet for each picture, at once.
            ("pred-struct", "1"),
            // Every picture at the same quality: layers would spend the bits
            // on a few and leave the rest blurred, at 30% more for the same
            // quality on screens (crates/video/examples/replay.rs).
            ("hierarchical-levels", "0"),
            // Key pictures only when asked for.
            ("keyint", "-1"),
            // Tools for text and flat areas, which screens are made of.
            ("scm", "1"),
            // One thread: the recorder runs beside everything else.
            ("lp", "1"),
        ] {
            let (n, v) = (CString::new(name)?, CString::new(value)?);
            // SAFETY: config was initialised above; the strings outlive the call.
            check(name, unsafe {
                sys::svt_av1_enc_parse_parameter(&mut config, n.as_ptr(), v.as_ptr())
            })?;
        }
        config.source_width = width;
        config.source_height = height;
        config.encoder_bit_depth = 8;
        config.encoder_color_format = sys::EbColorFormat_EB_YUV420;
        config.color_primaries = sys::EbColorPrimaries_EB_CICP_CP_BT_709;
        config.transfer_characteristics = sys::EbTransferCharacteristics_EB_CICP_TC_SRGB;
        config.matrix_coefficients = sys::EbMatrixCoefficients_EB_CICP_MC_BT_709;
        config.color_range = sys::EbColorRange_EB_CR_FULL_RANGE;
        config.force_key_frames = true;
        // Pictures come every few seconds, not at a rate: one a second is as
        // good as any for rate control, which is constant quality anyway.
        config.frame_rate_numerator = 1;
        config.frame_rate_denominator = 1;
        // SAFETY: the handle is live; the library copies the configuration.
        check("parameters", unsafe {
            sys::svt_av1_enc_set_parameter(encoder.handle, &mut config)
        })?;
        check("start", unsafe { sys::svt_av1_enc_init(encoder.handle) })?;
        let mut header = ptr::null_mut();
        check("header", unsafe {
            sys::svt_av1_enc_stream_header(encoder.handle, &mut header)
        })?;
        // SAFETY: the library filled `n_filled_len` bytes at `p_buffer`.
        unsafe {
            encoder.header = bytes(&*header).to_vec();
            sys::svt_av1_enc_stream_header_release(header);
        }
        Ok(encoder)
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The first picture is always a key one.
    pub fn encode(&mut self, picture: &Rgb, key: bool) -> Result<Packet> {
        self.encode_rgb(&picture.data, picture.width, picture.height, key)
    }

    /// The same, from packed 8-bit RGB rows of `width` pixels.
    pub fn encode_rgb(&mut self, rgb: &[u8], width: u32, height: u32, key: bool) -> Result<Packet> {
        ensure!(
            coded_size(width, height) == (self.width, self.height),
            "a {width}x{height} picture to a {}x{} video",
            self.width,
            self.height
        );
        let stride = width as usize * 3;
        ensure!(rgb.len() >= stride * height as usize, "short picture");
        let mut yuv = color::to_yuv(rgb, stride, self.width as usize, self.height as usize);
        let mut planes = sys::EbSvtIOFormat {
            luma: yuv.y.as_mut_ptr(),
            cb: yuv.u.as_mut_ptr(),
            cr: yuv.v.as_mut_ptr(),
            y_stride: self.width,
            cr_stride: self.width / 2,
            cb_stride: self.width / 2,
        };
        let filled = yuv.y.len() + yuv.u.len() + yuv.v.len();
        let key = key || self.sent == 0;
        let mut input = sys::EbBufferHeaderType {
            size: std::mem::size_of::<sys::EbBufferHeaderType>() as u32,
            p_buffer: (&mut planes as *mut sys::EbSvtIOFormat).cast(),
            n_filled_len: filled as u32,
            n_alloc_len: filled as u32,
            pts: self.sent,
            pic_type: if key {
                sys::EbAv1PictureType_EB_AV1_KEY_PICTURE
            } else {
                sys::EbAv1PictureType_EB_AV1_INVALID_PICTURE
            },
            ..Default::default()
        };
        // SAFETY: the planes and the header live until the packet is out,
        // which in low delay is before get_packet returns.
        let sent = unsafe { sys::svt_av1_enc_send_picture(self.handle, &mut input) };
        check("picture", sent)?;
        self.sent += 1;
        let mut out = ptr::null_mut();
        // Blocks until the packet of this picture is ready.
        let got = unsafe { sys::svt_av1_enc_get_packet(self.handle, &mut out, 0) };
        check("packet", got)?;
        ensure!(!out.is_null(), "SVT-AV1 gave no packet");
        // SAFETY: a packet the library handed over, released below.
        let packet = unsafe {
            let data = bytes(&*out).to_vec();
            let is_key = (*out).pic_type == sys::EbAv1PictureType_EB_AV1_KEY_PICTURE;
            let flags = (*out).flags;
            sys::svt_av1_enc_release_out_buffer(&mut out);
            if flags & sys::EB_BUFFERFLAG_ERROR_MASK != 0 {
                bail!("SVT-AV1 packet flagged as broken");
            }
            Packet { data, key: is_key }
        };
        ensure!(
            packet.key == key,
            "SVT-AV1 did not make the key picture asked for"
        );
        Ok(self.with_header(packet))
    }

    fn with_header(&self, mut packet: Packet) -> Packet {
        if packet.key && !has_sequence_header(&packet.data) {
            let at = temporal_delimiter_len(&packet.data);
            packet.data.splice(at..at, self.header.iter().copied());
        }
        packet
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the handle is live until here; the end of the stream is
        // signalled and its packets taken before tearing down.
        unsafe {
            let mut eos = sys::EbBufferHeaderType {
                size: std::mem::size_of::<sys::EbBufferHeaderType>() as u32,
                flags: sys::EB_BUFFERFLAG_EOS,
                ..Default::default()
            };
            if sys::svt_av1_enc_send_picture(self.handle, &mut eos) == sys::EbErrorType_EB_ErrorNone
            {
                loop {
                    let mut out = ptr::null_mut();
                    if sys::svt_av1_enc_get_packet(self.handle, &mut out, 1)
                        != sys::EbErrorType_EB_ErrorNone
                        || out.is_null()
                    {
                        break;
                    }
                    let last = (*out).flags & sys::EB_BUFFERFLAG_EOS != 0;
                    sys::svt_av1_enc_release_out_buffer(&mut out);
                    if last {
                        break;
                    }
                }
            }
            sys::svt_av1_enc_deinit(self.handle);
            sys::svt_av1_enc_deinit_handle(self.handle);
        }
    }
}

/// SAFETY: `b` must describe a buffer filled by the library.
unsafe fn bytes(b: &sys::EbBufferHeaderType) -> &[u8] {
    if b.p_buffer.is_null() || b.n_filled_len == 0 {
        return &[];
    }
    std::slice::from_raw_parts(b.p_buffer, b.n_filled_len as usize)
}

const OBU_SEQUENCE_HEADER: u8 = 1;
const OBU_TEMPORAL_DELIMITER: u8 = 2;

/// Types and lengths of the OBUs in a packet, as far as they can be read.
fn obus(data: &[u8]) -> impl Iterator<Item = (u8, usize)> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let header = *data.get(at)?;
        let kind = (header >> 3) & 0xf;
        let extension = header & 0x4 != 0;
        let has_size = header & 0x2 != 0;
        let mut len = 1 + usize::from(extension);
        if !has_size {
            // Runs to the end.
            let total = data.len() - at;
            at = data.len();
            return Some((kind, total));
        }
        let mut size = 0usize;
        for i in 0..8 {
            let byte = *data.get(at + len)?;
            len += 1;
            size |= usize::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                break;
            }
        }
        let total = len + size;
        at += total;
        Some((kind, total))
    })
}

fn has_sequence_header(data: &[u8]) -> bool {
    obus(data).any(|(kind, _)| kind == OBU_SEQUENCE_HEADER)
}

/// Where the sequence header goes: after a leading temporal delimiter.
fn temporal_delimiter_len(data: &[u8]) -> usize {
    match obus(data).next() {
        Some((OBU_TEMPORAL_DELIMITER, len)) => len,
        _ => 0,
    }
}
