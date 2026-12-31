use std::sync::{Arc, OnceLock};

use jpeg_encoder::{Encoder, ImageBuffer, JpegColorType, SamplingFactor};

use crate::{CaptureError, Result};

const JPEG_QUALITY: u8 = 80;

pub enum Pixels {
    /// Already compressed by the camera; passed through untouched.
    Jpeg(Vec<u8>),
    /// Packed YUV 4:2:2, two bytes per pixel, no row padding.
    Yuyv(Vec<u8>),
}

pub struct Frame {
    /// The camera's own counter. Gaps mean missed frames.
    pub sequence: u32,
    /// Capture time on the system monotonic clock, shared by all cameras.
    pub captured_ns: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    jpeg: OnceLock<Arc<Vec<u8>>>,
}

impl Frame {
    pub fn new(sequence: u32, captured_ns: u64, width: u32, height: u32, pixels: Pixels) -> Self {
        Self {
            sequence,
            captured_ns,
            width,
            height,
            pixels,
            jpeg: OnceLock::new(),
        }
    }

    pub fn age_ms(&self) -> f64 {
        now_ns().saturating_sub(self.captured_ns) as f64 / 1e6
    }

    /// Packed 8-bit RGB (`width * height * 3` bytes) for computer vision.
    pub fn rgb(&self) -> Result<Vec<u8>> {
        match &self.pixels {
            Pixels::Yuyv(yuyv) => yuyv_to_rgb(yuyv, self.width, self.height),
            Pixels::Jpeg(bytes) => {
                let mut decoder =
                    zune_jpeg::JpegDecoder::new(std::io::Cursor::new(bytes.as_slice()));
                let pixels = decoder
                    .decode()
                    .map_err(|e| CaptureError::new("decode_failed", e.to_string()))?;
                let expected = self.width as usize * self.height as usize * 3;
                if pixels.len() != expected {
                    return Err(CaptureError::new(
                        "decode_failed",
                        format!("decoded {} bytes, expected {expected}", pixels.len()),
                    ));
                }
                Ok(pixels)
            }
        }
    }

    /// Encodes on first use and shares the result, so frames nobody looks at
    /// cost nothing. Blocking: a few milliseconds for raw frames.
    pub fn jpeg(&self) -> Result<Arc<Vec<u8>>> {
        if let Some(done) = self.jpeg.get() {
            return Ok(done.clone());
        }
        let bytes = match &self.pixels {
            Pixels::Jpeg(data) => data.clone(),
            Pixels::Yuyv(data) => encode_yuyv(data, self.width, self.height)?,
        };
        Ok(self.jpeg.get_or_init(|| Arc::new(bytes)).clone())
    }
}

struct Yuyv<'a> {
    data: &'a [u8],
    width: u16,
    height: u16,
}

impl ImageBuffer for Yuyv<'_> {
    fn get_jpeg_color_type(&self) -> JpegColorType {
        JpegColorType::Ycbcr
    }
    fn width(&self) -> u16 {
        self.width
    }
    fn height(&self) -> u16 {
        self.height
    }
    fn fill_buffers(&self, y: u16, buffers: &mut [Vec<u8>; 4]) {
        let stride = usize::from(self.width) * 2;
        let row = &self.data[usize::from(y) * stride..][..stride];
        for px in row.as_chunks::<4>().0 {
            buffers[0].extend_from_slice(&[px[0], px[2]]);
            buffers[1].extend_from_slice(&[px[1], px[1]]);
            buffers[2].extend_from_slice(&[px[3], px[3]]);
        }
    }
}

fn encode_yuyv(data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let bad = |why: String| CaptureError::new("encode_failed", why);
    if width % 2 != 0 || data.len() < (width * height * 2) as usize {
        return Err(bad(format!(
            "frame is {} bytes, too small for {width}x{height}",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(data.len() / 8);
    let mut encoder = Encoder::new(&mut out, JPEG_QUALITY);
    encoder.set_sampling_factor(SamplingFactor::F_2_1);
    encoder
        .encode_image(Yuyv {
            data,
            width: width as u16,
            height: height as u16,
        })
        .map_err(|e| bad(e.to_string()))?;
    Ok(out)
}

/// Now, on the same clock V4L2 stamps frames with.
#[cfg(target_os = "linux")]
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid, writable timespec; CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

#[cfg(not(target_os = "linux"))]
pub fn now_ns() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_nanos() as u64
}

fn yuyv_to_rgb(yuyv: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let pixels = width as usize * height as usize;
    let needed = pixels * 2;
    if width % 2 != 0 || yuyv.len() < needed {
        return Err(CaptureError::new(
            "decode_failed",
            format!(
                "frame is {} bytes, too small for {width}x{height}",
                yuyv.len()
            ),
        ));
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for pair in yuyv[..needed].as_chunks::<4>().0 {
        let (y0, u, y1, v) = (
            i32::from(pair[0]),
            i32::from(pair[1]) - 128,
            i32::from(pair[2]),
            i32::from(pair[3]) - 128,
        );
        let r_off = (359 * v) >> 8;
        let g_off = (-88 * u - 183 * v) >> 8;
        let b_off = (454 * u) >> 8;
        for y in [y0, y1] {
            rgb.push((y + r_off).clamp(0, 255) as u8);
            rgb.push((y + g_off).clamp(0, 255) as u8);
            rgb.push((y + b_off).clamp(0, 255) as u8);
        }
    }
    Ok(rgb)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_frames_become_jpegs() {
        let f = Frame::new(1, now_ns(), 16, 8, Pixels::Yuyv(vec![128; 16 * 8 * 2]));
        let jpeg = f.jpeg().unwrap();
        assert_eq!(&jpeg[..2], &[0xff, 0xd8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xff, 0xd9]);
    }

    #[test]
    fn short_frames_are_an_error_not_a_panic() {
        let f = Frame::new(1, 0, 16, 8, Pixels::Yuyv(vec![0; 10]));
        assert_eq!(f.jpeg().unwrap_err().code, "encode_failed");
    }

    #[test]
    fn yuyv_and_jpeg_decode_to_rgb() {
        let f = Frame::new(1, now_ns(), 16, 8, Pixels::Yuyv(vec![128; 16 * 8 * 2]));
        assert_eq!(f.rgb().unwrap().len(), 16 * 8 * 3);
        let jpeg = (*f.jpeg().unwrap()).clone();
        let jf = Frame::new(2, now_ns(), 16, 8, Pixels::Jpeg(jpeg));
        assert_eq!(jf.rgb().unwrap().len(), 16 * 8 * 3);
    }
}
