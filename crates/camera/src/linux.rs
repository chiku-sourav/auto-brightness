use crate::error::{CameraError, Result};
use crate::types::{
    CameraBackend, CameraControlSupport, CameraDeviceInfo, CameraProbeReport, CapturedBurst,
    mjpeg_to_rgb24, yuyv_to_rgb24,
};
use ab_core::{CameraConfig, CameraExposureInfo, ExposureMode, FrameLumaStats, compute_frame_luma};
use std::fs;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::ptr;
use std::time::{Duration, Instant};

// V4L2 constants verified against <linux/videodev2.h> and <linux/v4l2-controls.h>.
const V4L2_BUF_TYPE_VIDEO_CAPTURE: u32 = 1;
const V4L2_MEMORY_MMAP: u32 = 1;
const V4L2_FIELD_ANY: u32 = 0;

const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
const V4L2_CAP_STREAMING: u32 = 0x0400_0000;
const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

const V4L2_PIX_FMT_RGB24: u32 = fourcc(*b"RGB3");
const V4L2_PIX_FMT_YUYV: u32 = fourcc(*b"YUYV");
const V4L2_PIX_FMT_MJPEG: u32 = fourcc(*b"MJPG");

const V4L2_CID_AUTOGAIN: u32 = 0x0098_0900 + 18;
const V4L2_CID_GAIN: u32 = 0x0098_0900 + 19;
const V4L2_CID_EXPOSURE_AUTO: u32 = 0x009a_0900 + 1;
const V4L2_CID_EXPOSURE_ABSOLUTE: u32 = 0x009a_0900 + 2;

const V4L2_EXPOSURE_AUTO: i32 = 0;
const V4L2_EXPOSURE_MANUAL: i32 = 1;
const V4L2_EXPOSURE_APERTURE_PRIORITY: i32 = 3;

const V4L2_CTRL_FLAG_DISABLED: u32 = 0x0001;
const V4L2_CTRL_FLAG_READ_ONLY: u32 = 0x0004;

const V4L2_FRMSIZE_TYPE_DISCRETE: u32 = 1;
const V4L2_FRMSIZE_TYPE_CONTINUOUS: u32 = 2;
const V4L2_FRMSIZE_TYPE_STEPWISE: u32 = 3;

const fn fourcc(bytes: [u8; 4]) -> u32 {
    (bytes[0] as u32)
        | ((bytes[1] as u32) << 8)
        | ((bytes[2] as u32) << 16)
        | ((bytes[3] as u32) << 24)
}

const fn ioc(dir: u32, kind: u8, nr: u8, size: usize) -> libc::Ioctl {
    (((dir) << 30) | ((kind as u32) << 8) | (nr as u32) | (((size as u32) & 0x3fff) << 16))
        as libc::Ioctl
}

const fn ior<T>(kind: u8, nr: u8) -> libc::Ioctl {
    ioc(2, kind, nr, mem::size_of::<T>())
}
const fn iow<T>(kind: u8, nr: u8) -> libc::Ioctl {
    ioc(1, kind, nr, mem::size_of::<T>())
}
const fn iowr<T>(kind: u8, nr: u8) -> libc::Ioctl {
    ioc(3, kind, nr, mem::size_of::<T>())
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Fmtdesc {
    index: u32,
    buf_type: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2PixFormat {
    width: u32,
    height: u32,
    pixelformat: u32,
    field: u32,
    bytesperline: u32,
    sizeimage: u32,
    colorspace: u32,
    priv_: u32,
    flags: u32,
    ycbcr_enc: u32,
    quantization: u32,
    xfer_func: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FmtUnion {
    pix: V4l2PixFormat,
    raw_data: [u8; 200],
    _align: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Format {
    buf_type: u32,
    fmt: V4l2FmtUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Requestbuffers {
    count: u32,
    buf_type: u32,
    memory: u32,
    capabilities: u32,
    flags: u8,
    reserved: [u8; 3],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Timecode {
    kind: u32,
    flags: u32,
    frames: u8,
    seconds: u8,
    minutes: u8,
    hours: u8,
    userbits: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2BufferMem {
    offset: u32,
    userptr: libc::c_ulong,
    fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Buffer {
    index: u32,
    buf_type: u32,
    bytesused: u32,
    flags: u32,
    field: u32,
    timestamp: libc::timeval,
    timecode: V4l2Timecode,
    sequence: u32,
    memory: u32,
    m: V4l2BufferMem,
    length: u32,
    reserved2: u32,
    request_fd: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Control {
    id: u32,
    value: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Queryctrl {
    id: u32,
    ctrl_type: u32,
    name: [u8; 32],
    minimum: i32,
    maximum: i32,
    step: i32,
    default_value: i32,
    flags: u32,
    reserved: [u32; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmsizeDiscrete {
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2FrmsizeStepwise {
    min_width: u32,
    max_width: u32,
    step_width: u32,
    min_height: u32,
    max_height: u32,
    step_height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
union V4l2FrmsizeUnion {
    discrete: V4l2FrmsizeDiscrete,
    stepwise: V4l2FrmsizeStepwise,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct V4l2Frmsizeenum {
    index: u32,
    pixel_format: u32,
    frmsize_type: u32,
    size: V4l2FrmsizeUnion,
    reserved: [u32; 2],
}

const VIDIOC_QUERYCAP: libc::Ioctl = ior::<V4l2Capability>(b'V', 0);
const VIDIOC_ENUM_FMT: libc::Ioctl = iowr::<V4l2Fmtdesc>(b'V', 2);
const VIDIOC_G_FMT: libc::Ioctl = iowr::<V4l2Format>(b'V', 4);
const VIDIOC_S_FMT: libc::Ioctl = iowr::<V4l2Format>(b'V', 5);
const VIDIOC_REQBUFS: libc::Ioctl = iowr::<V4l2Requestbuffers>(b'V', 8);
const VIDIOC_QUERYBUF: libc::Ioctl = iowr::<V4l2Buffer>(b'V', 9);
const VIDIOC_QBUF: libc::Ioctl = iowr::<V4l2Buffer>(b'V', 15);
const VIDIOC_DQBUF: libc::Ioctl = iowr::<V4l2Buffer>(b'V', 17);
const VIDIOC_STREAMON: libc::Ioctl = iow::<i32>(b'V', 18);
const VIDIOC_STREAMOFF: libc::Ioctl = iow::<i32>(b'V', 19);
const VIDIOC_G_CTRL: libc::Ioctl = iowr::<V4l2Control>(b'V', 27);
const VIDIOC_S_CTRL: libc::Ioctl = iowr::<V4l2Control>(b'V', 28);
const VIDIOC_QUERYCTRL: libc::Ioctl = iowr::<V4l2Queryctrl>(b'V', 36);
const VIDIOC_ENUM_FRAMESIZES: libc::Ioctl = iowr::<V4l2Frmsizeenum>(b'V', 74);

fn xioctl<T>(fd: RawFd, req: libc::Ioctl, arg: &mut T) -> std::io::Result<()> {
    loop {
        let rc = unsafe { libc::ioctl(fd, req, arg as *mut T) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        return Err(err);
    }
}

fn open_video_node(path: &Path) -> Result<OwnedFd> {
    use std::ffi::CString;
    let cpath = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| CameraError::DeviceNotFound(path.display().to_string()))?;
    let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::EACCES | libc::EPERM) => {
                Err(CameraError::PermissionDenied(path.display().to_string()))
            }
            Some(libc::EBUSY) => Err(CameraError::DeviceBusy(path.display().to_string())),
            Some(libc::ENOENT | libc::ENODEV) => {
                Err(CameraError::DeviceNotFound(path.display().to_string()))
            }
            _ => Err(CameraError::Io(err)),
        };
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn c_bytes_to_string(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).trim().to_string()
}

fn query_ctrl(fd: RawFd, id: u32) -> Option<V4l2Queryctrl> {
    let mut qc: V4l2Queryctrl = unsafe { mem::zeroed() };
    qc.id = id;
    xioctl(fd, VIDIOC_QUERYCTRL, &mut qc).ok()?;
    if (qc.flags & V4L2_CTRL_FLAG_DISABLED) != 0 {
        return None;
    }
    Some(qc)
}

fn get_ctrl(fd: RawFd, id: u32) -> Option<i32> {
    let mut ctrl = V4l2Control { id, value: 0 };
    xioctl(fd, VIDIOC_G_CTRL, &mut ctrl).ok()?;
    Some(ctrl.value)
}

fn set_ctrl(fd: RawFd, id: u32, value: i32) -> bool {
    let mut ctrl = V4l2Control { id, value };
    xioctl(fd, VIDIOC_S_CTRL, &mut ctrl).is_ok()
}

fn inspect_controls(fd: RawFd) -> CameraControlSupport {
    let auto_exp = query_ctrl(fd, V4L2_CID_EXPOSURE_AUTO);
    let abs_exp = query_ctrl(fd, V4L2_CID_EXPOSURE_ABSOLUTE);
    let gain = query_ctrl(fd, V4L2_CID_GAIN);

    CameraControlSupport {
        supports_auto_exposure: auto_exp.is_some(),
        supports_manual_exposure: abs_exp
            .map(|c| (c.flags & V4L2_CTRL_FLAG_READ_ONLY) == 0)
            .unwrap_or(false),
        exposure_range: abs_exp.map(|c| (c.minimum, c.maximum, c.default_value)),
        supports_gain: gain
            .map(|c| (c.flags & V4L2_CTRL_FLAG_READ_ONLY) == 0)
            .unwrap_or(false),
        gain_range: gain.map(|c| (c.minimum, c.maximum, c.default_value)),
    }
}

struct MmapSlot {
    ptr: *mut libc::c_void,
    len: usize,
}

struct CaptureStream {
    fd: RawFd,
    slots: Vec<MmapSlot>,
    streaming: bool,
}

impl CaptureStream {
    fn start(fd: RawFd, buffer_count: u32) -> Result<Self> {
        let mut req: V4l2Requestbuffers = unsafe { mem::zeroed() };
        req.count = buffer_count;
        req.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        xioctl(fd, VIDIOC_REQBUFS, &mut req).map_err(|err| {
            if err.raw_os_error() == Some(libc::EBUSY) {
                CameraError::DeviceBusy("video stream locked".to_string())
            } else {
                CameraError::Io(err)
            }
        })?;
        if req.count == 0 {
            return Err(CameraError::Backend("driver allocated 0 buffers".to_string()));
        }

        let mut slots: Vec<MmapSlot> = Vec::with_capacity(req.count as usize);
        for idx in 0..req.count {
            let mut buf: V4l2Buffer = unsafe { mem::zeroed() };
            buf.index = idx;
            buf.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            buf.memory = V4L2_MEMORY_MMAP;
            xioctl(fd, VIDIOC_QUERYBUF, &mut buf)?;
            let offset = unsafe { buf.m.offset } as libc::off_t;
            let len = buf.length as usize;
            let ptr = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    len,
                    libc::PROT_READ | libc::PROT_WRITE,
                    libc::MAP_SHARED,
                    fd,
                    offset,
                )
            };
            if ptr == libc::MAP_FAILED {
                let err = std::io::Error::last_os_error();
                for slot in slots {
                    unsafe { libc::munmap(slot.ptr, slot.len) };
                }
                return Err(CameraError::Io(err));
            }
            slots.push(MmapSlot { ptr, len });
            xioctl(fd, VIDIOC_QBUF, &mut buf)?;
        }

        let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as i32;
        xioctl(fd, VIDIOC_STREAMON, &mut buf_type)?;
        Ok(Self {
            fd,
            slots,
            streaming: true,
        })
    }

    fn read_frame(&self, timeout_ms: i32) -> Result<Vec<u8>> {
        let mut pfd = libc::pollfd {
            fd: self.fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if ready < 0 {
            return Err(CameraError::Io(std::io::Error::last_os_error()));
        }
        if ready == 0 {
            return Err(CameraError::Backend("timed out waiting for webcam frame".to_string()));
        }

        let mut buf: V4l2Buffer = unsafe { mem::zeroed() };
        buf.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        buf.memory = V4L2_MEMORY_MMAP;
        xioctl(self.fd, VIDIOC_DQBUF, &mut buf)?;

        let idx = buf.index as usize;
        let used = (buf.bytesused as usize).min(self.slots[idx].len);
        let slice = unsafe { std::slice::from_raw_parts(self.slots[idx].ptr as *const u8, used) };
        let data = slice.to_vec();

        xioctl(self.fd, VIDIOC_QBUF, &mut buf)?;
        Ok(data)
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        if self.streaming {
            let mut buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE as i32;
            let _ = xioctl(self.fd, VIDIOC_STREAMOFF, &mut buf_type);
            self.streaming = false;
        }
        for slot in &self.slots {
            unsafe {
                libc::munmap(slot.ptr, slot.len);
            }
        }
        let mut req: V4l2Requestbuffers = unsafe { mem::zeroed() };
        req.count = 0;
        req.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        req.memory = V4L2_MEMORY_MMAP;
        let _ = xioctl(self.fd, VIDIOC_REQBUFS, &mut req);
    }
}

struct ExposureRestoreGuard {
    fd: RawFd,
    prev_auto_exp: Option<i32>,
    prev_abs_exp: Option<i32>,
    prev_autogain: Option<i32>,
    prev_gain: Option<i32>,
    modified: bool,
}

impl Drop for ExposureRestoreGuard {
    fn drop(&mut self) {
        if !self.modified {
            return;
        }
        if let Some(v) = self.prev_auto_exp {
            let _ = set_ctrl(self.fd, V4L2_CID_EXPOSURE_AUTO, v);
        }
        if let Some(v) = self.prev_abs_exp {
            let _ = set_ctrl(self.fd, V4L2_CID_EXPOSURE_ABSOLUTE, v);
        }
        if let Some(v) = self.prev_autogain {
            let _ = set_ctrl(self.fd, V4L2_CID_AUTOGAIN, v);
        }
        if let Some(v) = self.prev_gain {
            let _ = set_ctrl(self.fd, V4L2_CID_GAIN, v);
        }
    }
}

pub struct LinuxCameraBackend;

impl LinuxCameraBackend {
    fn enumerate_nodes() -> Vec<(PathBuf, V4l2Capability, CameraControlSupport)> {
        let mut out = Vec::new();
        for idx in 0..64 {
            let path = PathBuf::from(format!("/dev/video{idx}"));
            if !path.exists() {
                continue;
            }
            let Ok(fd) = open_video_node(&path) else {
                continue;
            };
            let mut cap: V4l2Capability = unsafe { mem::zeroed() };
            if xioctl(fd.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap).is_err() {
                continue;
            }
            let eff_caps = if (cap.capabilities & V4L2_CAP_DEVICE_CAPS) != 0 {
                cap.device_caps
            } else {
                cap.capabilities
            };
            if (eff_caps & V4L2_CAP_VIDEO_CAPTURE) == 0 || (eff_caps & V4L2_CAP_STREAMING) == 0 {
                continue;
            }
            let ctrls = inspect_controls(fd.as_raw_fd());
            out.push((path, cap, ctrls));
        }
        out
    }

    fn choose_format(fd: RawFd, max_w: u32, max_h: u32) -> Result<(u32, u32, u32)> {
        let mut supported_formats = Vec::new();
        for idx in 0..32 {
            let mut fmtdesc: V4l2Fmtdesc = unsafe { mem::zeroed() };
            fmtdesc.index = idx;
            fmtdesc.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
            if xioctl(fd, VIDIOC_ENUM_FMT, &mut fmtdesc).is_err() {
                break;
            }
            supported_formats.push(fmtdesc.pixelformat);
        }

        // Prefer uncompressed YUYV / RGB24 first (no JPEG decode overhead), then MJPEG.
        let preferred_order = [V4L2_PIX_FMT_YUYV, V4L2_PIX_FMT_RGB24, V4L2_PIX_FMT_MJPEG];
        let chosen_fourcc = preferred_order
            .into_iter()
            .find(|f| supported_formats.contains(f))
            .or_else(|| supported_formats.first().copied())
            .ok_or_else(|| CameraError::Backend("webcam advertised no capture formats".into()))?;

        // Find smallest resolution <= (max_w, max_h), or smallest overall.
        let mut best_res: Option<(u32, u32)> = None;
        for idx in 0..64 {
            let mut frm: V4l2Frmsizeenum = unsafe { mem::zeroed() };
            frm.index = idx;
            frm.pixel_format = chosen_fourcc;
            if xioctl(fd, VIDIOC_ENUM_FRAMESIZES, &mut frm).is_err() {
                break;
            }
            match frm.frmsize_type {
                V4L2_FRMSIZE_TYPE_DISCRETE => {
                    let d = unsafe { frm.size.discrete };
                    let area = d.width.saturating_mul(d.height);
                    let fits = d.width <= max_w && d.height <= max_h;
                    best_res = match best_res {
                        None => Some((d.width, d.height)),
                        Some((bw, bh)) => {
                            let b_fits = bw <= max_w && bh <= max_h;
                            let b_area = bw.saturating_mul(bh);
                            if (fits && !b_fits) || (fits == b_fits && area < b_area && area >= 160 * 120) {
                                Some((d.width, d.height))
                            } else {
                                Some((bw, bh))
                            }
                        }
                    };
                }
                V4L2_FRMSIZE_TYPE_CONTINUOUS | V4L2_FRMSIZE_TYPE_STEPWISE => {
                    let s = unsafe { frm.size.stepwise };
                    best_res = Some((
                        s.min_width.clamp(160, max_w),
                        s.min_height.clamp(120, max_h),
                    ));
                    break;
                }
                _ => break,
            }
        }

        let (req_w, req_h) = best_res.unwrap_or((max_w.min(640), max_h.min(480)));
        let mut fmt: V4l2Format = unsafe { mem::zeroed() };
        fmt.buf_type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
        let _ = xioctl(fd, VIDIOC_G_FMT, &mut fmt);
        fmt.fmt.pix.width = req_w;
        fmt.fmt.pix.height = req_h;
        fmt.fmt.pix.pixelformat = chosen_fourcc;
        fmt.fmt.pix.field = V4L2_FIELD_ANY;
        xioctl(fd, VIDIOC_S_FMT, &mut fmt)?;
        let pix = unsafe { fmt.fmt.pix };
        Ok((pix.width, pix.height, pix.pixelformat))
    }

    fn decode_to_luma(raw: &[u8], width: u32, height: u32, fourcc_val: u32) -> Result<FrameLumaStats> {
        let (w, h, rgb) = if fourcc_val == V4L2_PIX_FMT_RGB24 {
            (width, height, raw.to_vec())
        } else if fourcc_val == V4L2_PIX_FMT_YUYV {
            (width, height, yuyv_to_rgb24(raw, width, height))
        } else if fourcc_val == V4L2_PIX_FMT_MJPEG {
            mjpeg_to_rgb24(raw)?
        } else {
            return Err(CameraError::Decode(format!(
                "unsupported V4L2 pixel format 0x{fourcc_val:08x}"
            )));
        };
        compute_frame_luma(&rgb, w, h)
            .ok_or_else(|| CameraError::Decode("empty frame buffer".to_string()))
    }
}

impl CameraBackend for LinuxCameraBackend {
    fn list_cameras(&self) -> Result<Vec<CameraDeviceInfo>> {
        let mut list = Vec::new();
        for (i, (path, cap, _)) in Self::enumerate_nodes().into_iter().enumerate() {
            let card = c_bytes_to_string(&cap.card);
            let id = path.to_string_lossy().into_owned();
            list.push(CameraDeviceInfo {
                name: if card.is_empty() { id.clone() } else { card },
                id,
                backend: "v4l2".to_string(),
                index_hint: i,
            });
        }
        Ok(list)
    }

    fn probe_cameras(&self) -> Result<Vec<CameraProbeReport>> {
        let mut reports = Vec::new();
        for (i, (path, cap, controls)) in Self::enumerate_nodes().into_iter().enumerate() {
            let id = path.to_string_lossy().into_owned();
            let card = c_bytes_to_string(&cap.card);
            let busy = self.is_camera_busy(&id);
            reports.push(CameraProbeReport {
                info: CameraDeviceInfo {
                    name: if card.is_empty() { id.clone() } else { card },
                    id,
                    backend: "v4l2".to_string(),
                    index_hint: i,
                },
                busy,
                controls,
            });
        }
        Ok(reports)
    }

    fn is_camera_busy(&self, device_id: &str) -> bool {
        let own_pid = std::process::id().to_string();
        let Ok(proc_entries) = fs::read_dir("/proc") else {
            return false;
        };
        for entry in proc_entries.flatten() {
            let pid_name = entry.file_name();
            let Some(pid_str) = pid_name.to_str() else {
                continue;
            };
            if pid_str == own_pid || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let fd_dir = entry.path().join("fd");
            let Ok(fds) = fs::read_dir(fd_dir) else {
                continue;
            };
            for fd_entry in fds.flatten() {
                if let Ok(target) = fs::read_link(fd_entry.path())
                    && target.to_string_lossy() == device_id
                {
                    return true;
                }
            }
        }
        false
    }

    fn capture_burst(&self, cfg: &CameraConfig, device: &CameraDeviceInfo) -> Result<CapturedBurst> {
        let start = Instant::now();
        if cfg.skip_when_busy && self.is_camera_busy(&device.id) {
            return Err(CameraError::DeviceBusy(device.id.clone()));
        }

        let fd = open_video_node(Path::new(&device.id))?;
        let raw_fd = fd.as_raw_fd();
        let (width, height, fourcc_val) =
            Self::choose_format(raw_fd, cfg.max_capture_width, cfg.max_capture_height)?;

        let mut restore_guard = ExposureRestoreGuard {
            fd: raw_fd,
            prev_auto_exp: get_ctrl(raw_fd, V4L2_CID_EXPOSURE_AUTO),
            prev_abs_exp: get_ctrl(raw_fd, V4L2_CID_EXPOSURE_ABSOLUTE),
            prev_autogain: get_ctrl(raw_fd, V4L2_CID_AUTOGAIN),
            prev_gain: get_ctrl(raw_fd, V4L2_CID_GAIN),
            modified: false,
        };

        // Apply manual lock when requested or when reference exposure is configured in Hybrid mode.
        let want_manual_lock = cfg.exposure_mode == ExposureMode::ManualLock
            || (cfg.exposure_mode == ExposureMode::Hybrid && cfg.reference_exposure.is_some());

        if want_manual_lock {
            let exp_ctrl = query_ctrl(raw_fd, V4L2_CID_EXPOSURE_ABSOLUTE);
            let manual_supported = exp_ctrl
                .map(|c| (c.flags & (V4L2_CTRL_FLAG_READ_ONLY | V4L2_CTRL_FLAG_DISABLED)) == 0)
                .unwrap_or(false);
            if !manual_supported && cfg.exposure_mode == ExposureMode::ManualLock {
                return Err(CameraError::Backend(
                    "webcam does not support manual exposure control".to_string(),
                ));
            }
            if manual_supported && set_ctrl(raw_fd, V4L2_CID_EXPOSURE_AUTO, V4L2_EXPOSURE_MANUAL) {
                restore_guard.modified = true;
                if let Some(ref_exp) = cfg.reference_exposure {
                    let _ = set_ctrl(raw_fd, V4L2_CID_EXPOSURE_ABSOLUTE, ref_exp);
                }
                if let Some(ref_gain) = cfg.reference_gain {
                    let _ = set_ctrl(raw_fd, V4L2_CID_AUTOGAIN, 0);
                    let _ = set_ctrl(raw_fd, V4L2_CID_GAIN, ref_gain);
                }
            }
        }

        let stream = CaptureStream::start(raw_fd, 4)?;
        let warmup = Duration::from_millis(cfg.warmup_ms);
        let warmup_deadline = Instant::now() + warmup;
        // Drain warmup frames while the sensor stabilizes.
        while Instant::now() < warmup_deadline {
            let _ = stream.read_frame(250);
        }

        let mut stats = Vec::with_capacity(cfg.sample_frames);
        for _ in 0..cfg.sample_frames {
            let bytes = stream.read_frame(1500)?;
            if let Ok(luma) = Self::decode_to_luma(&bytes, width, height, fourcc_val) {
                stats.push(luma);
            }
        }

        let auto_exp_val = get_ctrl(raw_fd, V4L2_CID_EXPOSURE_AUTO);
        let abs_exp_val = get_ctrl(raw_fd, V4L2_CID_EXPOSURE_ABSOLUTE);
        let gain_val = get_ctrl(raw_fd, V4L2_CID_GAIN);

        let is_auto = auto_exp_val.map(|v| v == V4L2_EXPOSURE_AUTO || v == V4L2_EXPOSURE_APERTURE_PRIORITY);
        let exposure_info = if abs_exp_val.is_some() || gain_val.is_some() || auto_exp_val.is_some()
        {
            Some(CameraExposureInfo {
                exposure_time_us: abs_exp_val.filter(|v| *v > 0).map(|v| (v as f32) * 100.0),
                exposure_raw: abs_exp_val,
                gain_raw: gain_val,
                gain_multiplier: None,
                auto_exposure: is_auto,
            })
        } else {
            None
        };

        // Explicit drop order: stream stops first, then exposure controls restore, then fd closes.
        drop(stream);
        drop(restore_guard);
        drop(fd);

        if stats.is_empty() {
            return Err(CameraError::Decode(
                "failed to decode any frames from webcam".to_string(),
            ));
        }

        Ok(CapturedBurst {
            device: device.clone(),
            frame_stats: stats,
            exposure_info,
            capture_ms: start.elapsed().as_millis() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4l2_abi_struct_sizes_match_kernel() {
        assert_eq!(mem::size_of::<V4l2Capability>(), 104);
        assert_eq!(mem::size_of::<V4l2Fmtdesc>(), 64);
        assert_eq!(mem::size_of::<V4l2PixFormat>(), 48);
        assert_eq!(mem::size_of::<V4l2Format>(), 208);
        assert_eq!(mem::size_of::<V4l2Requestbuffers>(), 20);
        assert_eq!(mem::size_of::<V4l2Buffer>(), 88);
        assert_eq!(mem::size_of::<V4l2Control>(), 8);
        assert_eq!(mem::size_of::<V4l2Queryctrl>(), 68);
        assert_eq!(mem::size_of::<V4l2Frmsizeenum>(), 44);
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600 as libc::Ioctl);
        assert_eq!(VIDIOC_S_FMT, 0xc0d0_5605 as libc::Ioctl);
        assert_eq!(VIDIOC_DQBUF, 0xc058_5611 as libc::Ioctl);
    }
}
