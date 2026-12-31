//! V4L2 cameras, including the PS4 camera's side-by-side stereo layout.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use v4l::buffer::Type as BufType;
use v4l::control::{Flags, MenuItem, Type as CtrlType, Value};
use v4l::device::{Device, Handle};
use v4l::frameinterval::FrameIntervalEnum;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::CaptureStream;
use v4l::video::capture::Parameters;
use v4l::video::Capture;
use v4l::{Format, FourCC};

use crate::runner::{no_frames, FIRST_FRAME_TIMEOUT};
use crate::{
    CameraSource, CaptureError, Control, ControlKind, ControlOption, Detected, Frame, FrameStream,
    Kind, Mode, Pixels, Result,
};

const PS4_READY: (&str, &str) = ("05a9", "058a");
const PS4_NEEDS_FIRMWARE: (&str, &str) = ("05a9", "0580");
const BUFFERS: u32 = 8;
const POLL: Duration = Duration::from_millis(200);
const MIN_WIDTH: u32 = 640;

/// One PS4 camera mode: the USB frame carries a header, the right eye, then
/// the left eye in each row. We show the left eye.
struct Ps4Layout {
    mode: Mode,
    usb_width: u32,
    usb_height: u32,
    left_x: usize,
}

const PS4_LAYOUTS: [Ps4Layout; 3] = [
    Ps4Layout {
        mode: Mode {
            width: 640,
            height: 400,
            fps: 120,
        },
        usb_width: 1748,
        usb_height: 408,
        left_x: 688,
    },
    Ps4Layout {
        mode: Mode {
            width: 1280,
            height: 800,
            fps: 60,
        },
        usb_width: 3448,
        usb_height: 808,
        left_x: 1328,
    },
    Ps4Layout {
        mode: Mode {
            width: 320,
            height: 192,
            fps: 240,
        },
        usb_width: 898,
        usb_height: 200,
        left_x: 368,
    },
];

fn read(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn detect() -> Vec<Detected> {
    let mut found = Vec::new();
    for entry in fs::read_dir("/sys/class/video4linux")
        .into_iter()
        .flatten()
        .flatten()
    {
        // Index 0 is the video node; higher ones carry metadata.
        if read(entry.path().join("index")).as_deref() != Some("0") {
            continue;
        }
        let node = PathBuf::from("/dev").join(entry.file_name());
        let Ok(interface) = fs::canonicalize(entry.path().join("device")) else {
            continue;
        };
        // Only attributes Linux answers from memory: `product` and `serial` wait
        // for the device, so one locked-up camera would hang the whole list.
        // Not USB (capture cards, virtual cameras): the node itself is enough.
        let usb = interface
            .parent()
            .filter(|p| p.join("idVendor").exists())
            .map(Path::to_path_buf);
        let attr = |name: &str| usb.as_ref().and_then(|p| read(p.join(name)));
        let ids = (
            attr("idVendor").unwrap_or_default(),
            attr("idProduct").unwrap_or_default(),
        );
        let is_ps4 = (ids.0.as_str(), ids.1.as_str()) == PS4_READY;
        let name = if is_ps4 {
            "PlayStation 4 Camera".to_string()
        } else {
            read(entry.path().join("name")).unwrap_or_else(|| "Camera".into())
        };
        let identity = format!(
            "{}#{}#{}",
            node.display(),
            interface.display(),
            attr("devnum").unwrap_or_default()
        );
        found.push((
            usb.clone().unwrap_or_else(|| node.clone()),
            Detected {
                id: if is_ps4 { "ps4".into() } else { slug(&name) },
                name,
                kind: if is_ps4 { Kind::Ps4 } else { Kind::Webcam },
                identity,
                blocked: None,
                source: Arc::new(V4lCamera {
                    node,
                    is_ps4,
                    modes: OnceLock::new(),
                }),
            },
        ));
    }
    found.extend(ps4_without_firmware());
    disambiguate(found)
}

/// Until its firmware is loaded the PS4 camera is a different USB device with
/// no video at all. Listing it anyway is what makes that explainable.
fn ps4_without_firmware() -> Vec<(PathBuf, Detected)> {
    let devices = fs::read_dir("/sys/bus/usb/devices").into_iter().flatten();
    devices
        .flatten()
        .filter(|d| {
            let id = |f| read(d.path().join(f)).unwrap_or_default();
            (id("idVendor").as_str(), id("idProduct").as_str()) == PS4_NEEDS_FIRMWARE
        })
        .map(|d| {
            let port = d.file_name().to_string_lossy().into_owned();
            (
                d.path(),
                Detected {
                    id: "ps4".into(),
                    name: "PlayStation 4 Camera".into(),
                    kind: Kind::Ps4,
                    identity: format!("bootloader#{port}"),
                    blocked: Some(CaptureError::new(
                        "needs_firmware",
                        "the PS4 camera is connected but its firmware is not loaded. Run `systemctl --user start ps4-camera.service`, or unplug it and plug it back in",
                    )),
                    source: Arc::new(V4lCamera {
                        node: PathBuf::new(),
                        is_ps4: true,
                        modes: OnceLock::from(Vec::new()),
                    }),
                },
            )
        })
        .collect()
}

/// Two cameras of the same model get their serial number or USB port appended.
fn disambiguate(found: Vec<(PathBuf, Detected)>) -> Vec<Detected> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for (_, d) in &found {
        *count.entry(d.id.clone()).or_default() += 1;
    }
    let mut out: Vec<Detected> = found
        .into_iter()
        .map(|(path, mut d)| {
            if count[&d.id] > 1 {
                let unique = read(path.join("serial")).unwrap_or_else(|| {
                    let name = path.file_name().unwrap_or_default();
                    name.to_string_lossy().into_owned()
                });
                d.id = format!("{}-{}", d.id, slug(&unique));
            }
            d
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn slug(s: &str) -> String {
    normalise(s, '-')
}

/// Same naming as `v4l2-ctl`: "Exposure Time, Absolute" -> exposure_time_absolute.
fn normalise(s: &str, sep: char) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with(sep) {
            out.push(sep);
        }
    }
    out.trim_end_matches(sep).to_string()
}

fn io_error(doing: &str, e: io::Error) -> CaptureError {
    let (code, why) = match e.raw_os_error() {
        Some(libc::EBUSY) => (
            "camera_busy",
            "another program is using this camera".to_string(),
        ),
        Some(libc::ENODEV | libc::ENOENT | libc::ENXIO) => {
            ("camera_unplugged", "the camera was unplugged".to_string())
        }
        Some(libc::EACCES | libc::EPERM) => (
            "camera_permission",
            "this user is not allowed to do that on this camera".to_string(),
        ),
        // Not disk space: this is how USB reports that a port is full.
        Some(libc::ENOSPC) => (
            "usb_bandwidth",
            "not enough USB bandwidth. Stop the other cameras, including in other programs, and try again".to_string(),
        ),
        Some(libc::ETIMEDOUT | libc::EPROTO | libc::EIO) => (
            "camera_not_responding",
            "the camera has stopped responding. Unplug it and plug it back in".to_string(),
        ),
        _ => ("camera_failed", e.to_string()),
    };
    CaptureError::new(code, format!("{doing}: {why}"))
}

struct V4lCamera {
    node: PathBuf,
    is_ps4: bool,
    /// Asking the camera is slow, and the answer never changes.
    modes: OnceLock<Vec<Mode>>,
}

impl V4lCamera {
    fn device(&self) -> Result<Device> {
        Device::with_path(&self.node).map_err(|e| io_error("could not open the camera", e))
    }

    fn webcam_format(dev: &Device) -> Option<FourCC> {
        let formats: Vec<FourCC> = dev.enum_formats().ok()?.iter().map(|f| f.fourcc).collect();
        [b"MJPG", b"YUYV"]
            .into_iter()
            .map(FourCC::new)
            .find(|f| formats.contains(f))
    }

    /// The fastest rate for each usable size, largest size first.
    fn query_modes(&self) -> Vec<Mode> {
        if self.is_ps4 {
            return PS4_LAYOUTS.iter().map(|l| l.mode).collect();
        }
        let Ok(dev) = self.device() else {
            return Vec::new();
        };
        let Some(fourcc) = Self::webcam_format(&dev) else {
            return Vec::new();
        };
        let mut modes = Vec::new();
        for size in dev.enum_framesizes(fourcc).unwrap_or_default() {
            for s in size.size.to_discrete() {
                let intervals = dev
                    .enum_frameintervals(fourcc, s.width, s.height)
                    .unwrap_or_default();
                let fps = intervals
                    .iter()
                    .filter_map(|i| match &i.interval {
                        FrameIntervalEnum::Discrete(f) if f.numerator > 0 => {
                            Some((f64::from(f.denominator) / f64::from(f.numerator)).round() as u32)
                        }
                        _ => None,
                    })
                    .max();
                if let Some(fps) = fps.filter(|_| s.width >= MIN_WIDTH) {
                    modes.push(Mode {
                        width: s.width,
                        height: s.height,
                        fps,
                    });
                }
            }
        }
        modes.sort_by_key(|m| std::cmp::Reverse((m.width * m.height, m.fps)));
        modes.dedup();
        modes
    }
}

impl CameraSource for V4lCamera {
    fn modes(&self) -> Vec<Mode> {
        if let Some(m) = self.modes.get() {
            return m.clone();
        }
        let modes = self.query_modes();
        if !modes.is_empty() {
            let _ = self.modes.set(modes.clone());
        }
        modes
    }

    fn default_mode(&self) -> Option<Mode> {
        let modes = self.modes();
        if self.is_ps4 {
            return modes.first().copied();
        }
        // Speed matters most, then being close to 720p.
        modes.into_iter().min_by_key(|m| {
            (
                std::cmp::Reverse(m.fps),
                (m.width * m.height).abs_diff(1280 * 720),
            )
        })
    }

    fn controls(&self) -> Result<Vec<Control>> {
        let dev = self.device()?;
        let described = dev
            .query_controls()
            .map_err(|e| io_error("could not read the camera's controls", e))?;
        let mut out = Vec::new();
        for d in described {
            let kind = match d.typ {
                CtrlType::Integer => ControlKind::Integer,
                CtrlType::Boolean => ControlKind::Boolean,
                CtrlType::Menu => ControlKind::Menu,
                _ => continue,
            };
            if d.flags
                .intersects(Flags::DISABLED | Flags::READ_ONLY | Flags::WRITE_ONLY)
            {
                continue;
            }
            let value = match dev.control(d.id).map(|c| c.value) {
                Ok(Value::Integer(v)) => v,
                Ok(Value::Boolean(b)) => i64::from(b),
                // A dead camera takes seconds per question. Ask only once.
                Err(e) if e.raw_os_error() == Some(libc::ETIMEDOUT) => {
                    return Err(io_error("could not read the camera's controls", e))
                }
                _ => continue,
            };
            out.push(Control {
                name: normalise(&d.name, '_'),
                kind,
                value,
                min: d.minimum,
                max: d.maximum,
                step: d.step,
                default: d.default,
                active: !d.flags.contains(Flags::INACTIVE),
                options: d
                    .items
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(value, item)| ControlOption {
                        value: i64::from(value),
                        label: match item {
                            MenuItem::Name(n) => n,
                            MenuItem::Value(v) => v.to_string(),
                        },
                    })
                    .collect(),
            });
        }
        Ok(out)
    }

    fn set_control(&self, name: &str, value: i64) -> Result<()> {
        let dev = self.device()?;
        let id = dev
            .query_controls()
            .map_err(|e| io_error("could not read the camera's controls", e))?
            .into_iter()
            .find(|d| normalise(&d.name, '_') == name)
            .map(|d| d.id)
            .ok_or_else(|| {
                CaptureError::new(
                    "unknown_control",
                    format!("this camera has no control \"{name}\""),
                )
            })?;
        dev.set_control(v4l::control::Control {
            id,
            value: Value::Integer(value),
        })
        .map_err(|e| {
            let doing = format!("could not set {name} to {value}");
            // V4L2 says "permission denied" when an automatic mode owns it.
            let message = if e.raw_os_error() == Some(libc::EACCES) {
                format!("{doing}: an automatic setting controls it. Switch that to manual first, if this camera has a manual mode")
            } else {
                io_error(&doing, e).message
            };
            CaptureError::new("control_rejected", message)
        })
    }

    fn open(&self, mode: Mode) -> Result<Box<dyn FrameStream>> {
        let dev = self.device()?;
        let layout = PS4_LAYOUTS.iter().find(|l| self.is_ps4 && l.mode == mode);
        let (width, height, fourcc) = match layout {
            Some(l) => (l.usb_width, l.usb_height, FourCC::new(b"YUYV")),
            None => (
                mode.width,
                mode.height,
                Self::webcam_format(&dev).ok_or_else(|| {
                    CaptureError::new(
                        "unsupported_camera",
                        "this camera offers neither MJPEG nor YUYV video",
                    )
                })?,
            ),
        };
        let doing = "could not set the video mode";
        let actual = dev
            .set_format(&Format::new(width, height, fourcc))
            .map_err(|e| io_error(doing, e))?;
        if (actual.width, actual.height, actual.fourcc) != (width, height, fourcc) {
            return Err(CaptureError::new(
                "unsupported_mode",
                format!("the camera refused {mode}"),
            ));
        }
        dev.set_params(&Parameters::with_fps(mode.fps))
            .map_err(|e| io_error(doing, e))?;
        let mut stream = MmapStream::with_buffers(&dev, BufType::VideoCapture, BUFFERS)
            .map_err(|e| io_error("could not start video", e))?;
        stream.set_timeout(FIRST_FRAME_TIMEOUT);
        let row = actual.stride.max(width * 2) as usize;
        Ok(Box::new(V4lStream {
            handle: dev.handle(),
            stream,
            mode,
            crop: match layout {
                Some(l) => Crop::Region { row, x: l.left_x },
                None if fourcc == FourCC::new(b"MJPG") => Crop::Jpeg,
                None => Crop::Region { row, x: 0 },
            },
            streaming: false,
        }))
    }
}

enum Crop {
    Jpeg,
    /// `row` is bytes per USB row; `x` is the first pixel we want.
    Region {
        row: usize,
        x: usize,
    },
}

struct V4lStream {
    stream: MmapStream<'static>,
    handle: Arc<Handle>,
    mode: Mode,
    crop: Crop,
    streaming: bool,
}

impl FrameStream for V4lStream {
    fn next(&mut self) -> Result<Option<Frame>> {
        // `stream.next()` hands the previous buffer back before waiting, so
        // calling it again after a timeout would hand it back twice. Wait here
        // instead, and only call it once a frame is ready. The first call is
        // what turns the camera on, so it has to do its own waiting.
        if self.streaming {
            match self.handle.poll(libc::POLLIN, POLL.as_millis() as i32) {
                Ok(0) => return Ok(None),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(None),
                Err(e) => return Err(io_error("video stopped", e)),
            }
        }
        let (buffer, meta) = self.stream.next().map_err(|e| {
            if e.kind() == io::ErrorKind::TimedOut {
                no_frames()
            } else {
                io_error("video stopped", e)
            }
        })?;
        self.streaming = true;
        let data = &buffer[..(meta.bytesused as usize).min(buffer.len())];
        let captured_ns =
            meta.timestamp.sec as u64 * 1_000_000_000 + meta.timestamp.usec as u64 * 1000;
        let Mode { width, height, .. } = self.mode;
        let pixels = match self.crop {
            Crop::Jpeg if data.starts_with(&[0xff, 0xd8]) => Pixels::Jpeg(data.to_vec()),
            Crop::Jpeg => return Ok(None),
            Crop::Region { row, x } => match crop(data, row, x, width, height) {
                Some(p) => Pixels::Yuyv(p),
                None => return Ok(None),
            },
        };
        Ok(Some(Frame::new(
            meta.sequence,
            captured_ns,
            width,
            height,
            pixels,
        )))
    }
}

/// `None` if the camera delivered an incomplete frame.
fn crop(data: &[u8], row: usize, x: usize, width: u32, height: u32) -> Option<Vec<u8>> {
    let (bytes, height) = (width as usize * 2, height as usize);
    let mut out = Vec::with_capacity(bytes * height);
    for y in 0..height {
        let start = y * row + x * 2;
        out.extend_from_slice(data.get(start..start + bytes)?);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_names_match_v4l2_ctl() {
        assert_eq!(
            normalise("Exposure Time, Absolute", '_'),
            "exposure_time_absolute"
        );
        assert_eq!(slug("HD Pro Webcam C920"), "hd-pro-webcam-c920");
    }

    #[test]
    fn ps4_layouts_fit_inside_their_usb_frames() {
        for l in &PS4_LAYOUTS {
            assert!(l.left_x + l.mode.width as usize <= l.usb_width as usize);
            assert!(l.mode.height <= l.usb_height);
            assert_eq!(l.left_x % 2, 0, "crop must keep colour pairs together");
        }
    }

    #[test]
    fn crop_takes_the_requested_eye_and_rejects_short_frames() {
        // Two rows of four pixels; take the last two pixels of each.
        let data: Vec<u8> = (0..16).collect();
        assert_eq!(
            crop(&data, 8, 2, 2, 2).unwrap(),
            [4, 5, 6, 7, 12, 13, 14, 15]
        );
        assert!(crop(&data[..12], 8, 2, 2, 2).is_none());
    }
}
