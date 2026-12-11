//! Zero-dependency IPC + wait-free triple-buffered POSIX shared-memory client
//! for `onyx-stream-client --portal-ipc <sock_path>`.
//!
//! - Uses only `std` and `libc` (strictly zero extra crates).
//! - Hand-rolled newline-delimited JSON status parser and input command writer.
//! - Maps the POSIX SHM ring read-only via `libc::shm_open` + `libc::mmap`.

#![allow(dead_code)]

use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const SHM_MAGIC: u32 = 0x4F4E_5958; // "ONYX"
pub const SHM_VERSION: u32 = 1;
pub const RING_SLOTS: usize = 3;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Nv12 = 1,
    Rgba8 = 2,
}

impl PixelFormat {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            1 => Some(Self::Nv12),
            2 => Some(Self::Rgba8),
            _ => None,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSlotMeta {
    pub seq: u64,
    pub pts_us: u64,
    pub width: u32,
    pub height: u32,
    pub pixel_format: u32, // PixelFormat as u32
    pub stride_y: u32,
    pub stride_uv: u32,
    pub y_offset: u32,  // byte offset relative to slot base
    pub uv_offset: u32, // byte offset relative to slot base (unused for Rgba8)
    pub data_len: u32,  // total valid bytes in slot
}

#[repr(C)]
pub struct ShmRingHeader {
    pub magic: u32,
    pub version: u32,
    pub slot_count: u32,
    pub slot_capacity: u32,
    pub data_offset: u32,
    pub _reserved: u32,
    pub published_slot: AtomicU32,
    pub reader_slot: AtomicU32,
    pub published_seq: AtomicU64,
    pub slots: [FrameSlotMeta; RING_SLOTS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelMilestonePhase {
    Idle,
    Initiated,
    SshOrSocketConnected,
    StreamNegotiated,
    WaitingFirstIdr,
    FirstFrameDecoded,
    LiveInteractive,
    Failed,
    Timeout,
}

impl TunnelMilestonePhase {
    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "idle" => Some(Self::Idle),
            "initiated" | "starting" | "spawning" => Some(Self::Initiated),
            "ssh_or_socket_connected" | "ssh_connected" | "socket_connected" | "connected" => {
                Some(Self::SshOrSocketConnected)
            }
            "stream_negotiated" | "negotiated" => Some(Self::StreamNegotiated),
            "waiting_first_idr" | "waiting_idr" | "awaiting_idr" => Some(Self::WaitingFirstIdr),
            "first_frame_decoded" | "first_frame" | "decoded" => Some(Self::FirstFrameDecoded),
            "live_interactive" | "live" | "interactive" => Some(Self::LiveInteractive),
            "failed" | "error" => Some(Self::Failed),
            "timeout" | "timed_out" => Some(Self::Timeout),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct PortalStats {
    pub fps: f32,
    pub rtt_ms: f32,
    pub bitrate_kbps: f32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug)]
pub enum PortalEvent {
    Milestone {
        phase: TunnelMilestonePhase,
        detail: String,
    },
    ShmReady {
        name: String,
        size: usize,
    },
    Error {
        message: String,
    },
    Stats(PortalStats),
}

pub enum PortalFrame<'a> {
    Rgba {
        seq: u64,
        pts_us: u64,
        width: u32,
        height: u32,
        rgba: &'a [u8],
    },
    Nv12 {
        seq: u64,
        pts_us: u64,
        width: u32,
        height: u32,
        y_plane: &'a [u8],
        stride_y: u32,
        uv_plane: &'a [u8],
        stride_uv: u32,
    },
}

struct ShmMapping {
    ptr: *mut libc::c_void,
    len: usize,
    name: String,
}

impl ShmMapping {
    fn open_readonly(name: &str, expected_size: usize) -> Result<Self, String> {
        let shm_name = if name.starts_with('/') {
            name.to_string()
        } else {
            format!("/{name}")
        };
        let cname = CString::new(shm_name.as_str()).map_err(|_| "invalid shm name".to_string())?;
        unsafe {
            let fd = libc::shm_open(cname.as_ptr(), libc::O_RDONLY, 0);
            if fd < 0 {
                return Err(format!(
                    "shm_open({shm_name}) failed: {}",
                    io::Error::last_os_error()
                ));
            }
            let mut st: libc::stat = std::mem::zeroed();
            if libc::fstat(fd, &mut st) != 0 {
                let err = io::Error::last_os_error();
                libc::close(fd);
                return Err(format!("fstat({shm_name}) failed: {err}"));
            }
            let file_len = (st.st_size.max(0)) as usize;
            let map_len = if expected_size > 0 && expected_size <= file_len {
                expected_size
            } else {
                file_len
            };
            if map_len < std::mem::size_of::<ShmRingHeader>() {
                libc::close(fd);
                return Err(format!("shm {shm_name} too small ({map_len} bytes)"));
            }
            // Note: header has AtomicU32 reader_slot; map PROT_READ | PROT_WRITE only if possible,
            // otherwise strictly PROT_READ (we never write into PROT_READ memory).
            let ptr = libc::mmap(
                ptr::null_mut(),
                map_len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd,
                0,
            );
            libc::close(fd);
            if ptr == libc::MAP_FAILED || ptr.is_null() {
                return Err(format!(
                    "mmap({shm_name}, {map_len}) failed: {}",
                    io::Error::last_os_error()
                ));
            }
            let hdr = &*(ptr as *const ShmRingHeader);
            if hdr.magic != SHM_MAGIC || hdr.version != SHM_VERSION {
                libc::munmap(ptr, map_len);
                return Err(format!(
                    "shm {shm_name} bad header magic=0x{:08X} ver={}",
                    hdr.magic, hdr.version
                ));
            }
            Ok(Self {
                ptr,
                len: map_len,
                name: shm_name,
            })
        }
    }

    fn header(&self) -> &ShmRingHeader {
        unsafe { &*(self.ptr as *const ShmRingHeader) }
    }

    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr as *const u8, self.len) }
    }
}

impl Drop for ShmMapping {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                libc::munmap(self.ptr, self.len);
            }
            self.ptr = ptr::null_mut();
            self.len = 0;
        }
    }
}

pub struct PortalWorkerClient {
    child: Option<Child>,
    sock_path: PathBuf,
    stream: Option<UnixStream>,
    read_buf: Vec<u8>,
    shm: Option<ShmMapping>,
    last_seq: u64,
    phase: TunnelMilestonePhase,
    last_error: Option<String>,
    stats: PortalStats,
    spawned_at: Instant,
}

impl PortalWorkerClient {
    /// Resolve `onyx-stream-client` binary path:
    /// 1. `$ONYX_STREAM_CLIENT` env var
    /// 2. `/home/modesty-owner/onyx-stream/target/release/onyx-stream-client`
    /// 3. `onyx-stream-client` in `$PATH`
    pub fn resolve_binary() -> PathBuf {
        if let Ok(env_p) = std::env::var("ONYX_STREAM_CLIENT") {
            let pb = PathBuf::from(env_p.trim());
            if pb.is_file() {
                return pb;
            }
        }
        let default_rel = PathBuf::from("/home/modesty-owner/onyx-stream/target/release/onyx-stream-client");
        if default_rel.is_file() {
            return default_rel;
        }
        PathBuf::from("onyx-stream-client")
    }

    /// Spawn `onyx-stream-client --portal-ipc <sock_path> <extra_args...>` and prepare non-blocking IPC.
    pub fn spawn(extra_args: &[String]) -> Result<Self, String> {
        let bin = Self::resolve_binary();
        let pid = std::process::id();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let sock_path = std::env::temp_dir().join(format!("modesty-portal-{pid}-{nanos}.sock"));
        let _ = std::fs::remove_file(&sock_path);

        let mut cmd = Command::new(&bin);
        cmd.arg("--portal-ipc")
            .arg(&sock_path)
            .args(extra_args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit());

        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn {}: {e}", bin.display()))?;

        Ok(Self {
            child: Some(child),
            sock_path,
            stream: None,
            read_buf: Vec::with_capacity(4096),
            shm: None,
            last_seq: 0,
            phase: TunnelMilestonePhase::Initiated,
            last_error: None,
            stats: PortalStats::default(),
            spawned_at: Instant::now(),
        })
    }

    /// Attach directly to an existing portal IPC socket path without spawning a child.
    pub fn connect_existing(sock_path: impl AsRef<Path>) -> Result<Self, String> {
        let path = sock_path.as_ref().to_path_buf();
        let stream = UnixStream::connect(&path)
            .map_err(|e| format!("connect({}) failed: {e}", path.display()))?;
        stream
            .set_nonblocking(true)
            .map_err(|e| format!("set_nonblocking failed: {e}"))?;
        Ok(Self {
            child: None,
            sock_path: path,
            stream: Some(stream),
            read_buf: Vec::with_capacity(4096),
            shm: None,
            last_seq: 0,
            phase: TunnelMilestonePhase::Initiated,
            last_error: None,
            stats: PortalStats::default(),
            spawned_at: Instant::now(),
        })
    }

    pub fn phase(&self) -> TunnelMilestonePhase {
        self.phase
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    pub fn stats(&self) -> &PortalStats {
        &self.stats
    }

    pub fn is_shm_ready(&self) -> bool {
        self.shm.is_some()
    }

    pub fn sock_path(&self) -> &Path {
        &self.sock_path
    }

    pub fn elapsed(&self) -> Duration {
        self.spawned_at.elapsed()
    }

    /// Attempt to connect to the worker Unix socket if not yet connected (non-blocking).
    fn ensure_connected(&mut self) {
        if self.stream.is_some() {
            return;
        }
        if let Ok(s) = UnixStream::connect(&self.sock_path) {
            if s.set_nonblocking(true).is_ok() {
                self.stream = Some(s);
            }
        }
    }

    /// Non-blocking poll of newline-delimited JSON status events from the worker.
    /// Automatically maps the SHM ring upon receiving `shm_ready`.
    pub fn poll_events(&mut self) -> Vec<PortalEvent> {
        let mut out = Vec::new();
        self.ensure_connected();

        // Check if child exited unexpectedly
        if let Some(child) = self.child.as_mut() {
            if let Ok(Some(status)) = child.try_wait() {
                if self.phase != TunnelMilestonePhase::Failed
                    && self.phase != TunnelMilestonePhase::Timeout
                {
                    let msg = format!("onyx-stream-client exited ({status})");
                    self.phase = TunnelMilestonePhase::Failed;
                    self.last_error = Some(msg.clone());
                    out.push(PortalEvent::Error { message: msg });
                }
                self.child = None;
            }
        }

        let Some(stream) = self.stream.as_mut() else {
            return out;
        };

        let mut tmp = [0u8; 4096];
        loop {
            match stream.read(&mut tmp) {
                Ok(0) => {
                    // Peer closed socket
                    self.stream = None;
                    break;
                }
                Ok(n) => {
                    self.read_buf.extend_from_slice(&tmp[..n]);
                    if self.read_buf.len() > 256 * 1024 {
                        self.read_buf.clear();
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    let msg = format!("portal ipc read error: {e}");
                    self.last_error = Some(msg.clone());
                    self.stream = None;
                    out.push(PortalEvent::Error { message: msg });
                    break;
                }
            }
        }

        while let Some(nl) = self.read_buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.read_buf.drain(..=nl).collect();
            let line = String::from_utf8_lossy(&line_bytes);
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(ev) = parse_portal_event(trimmed) {
                match &ev {
                    PortalEvent::Milestone { phase, .. } => {
                        self.phase = *phase;
                    }
                    PortalEvent::ShmReady { name, size } => {
                        match ShmMapping::open_readonly(name, *size) {
                            Ok(mapping) => {
                                self.shm = Some(mapping);
                                self.last_seq = 0;
                            }
                            Err(err) => {
                                self.last_error = Some(err.clone());
                                out.push(PortalEvent::Error { message: err });
                            }
                        }
                    }
                    PortalEvent::Error { message } => {
                        self.phase = TunnelMilestonePhase::Failed;
                        self.last_error = Some(message.clone());
                    }
                    PortalEvent::Stats(s) => {
                        self.stats = s.clone();
                    }
                }
                out.push(ev);
            }
        }

        out
    }

    /// Wait-free triple-buffer reader: returns the latest newly published frame
    /// as borrowed slices directly into the mapped SHM ring (zero copies).
    /// Returns `None` if SHM is not mapped yet or no new sequence number has arrived.
    pub fn poll_latest_frame(&mut self) -> Option<PortalFrame<'_>> {
        let shm = self.shm.as_ref()?;
        let hdr = shm.header();
        let pub_seq = hdr.published_seq.load(Ordering::Acquire);
        if pub_seq == 0 || pub_seq == self.last_seq {
            return None;
        }
        let slot_idx = (hdr.published_slot.load(Ordering::Acquire) as usize) % RING_SLOTS;
        let meta = hdr.slots[slot_idx];
        if meta.width == 0 || meta.height == 0 {
            return None;
        }
        let fmt = PixelFormat::from_u32(meta.pixel_format)?;
        let slot_cap = hdr.slot_capacity as usize;
        let slot_base = (hdr.data_offset as usize).checked_add(slot_idx.checked_mul(slot_cap)?)?;
        let raw = shm.bytes();
        if slot_base.checked_add(slot_cap)? > raw.len() {
            return None;
        }

        // Re-check published_seq wasn't overwritten while reading slot metadata
        let check_seq = hdr.published_seq.load(Ordering::Acquire);
        if check_seq.wrapping_sub(pub_seq) >= (RING_SLOTS as u64) {
            return None;
        }

        self.last_seq = pub_seq;
        if self.phase == TunnelMilestonePhase::WaitingFirstIdr
            || self.phase == TunnelMilestonePhase::StreamNegotiated
        {
            self.phase = TunnelMilestonePhase::FirstFrameDecoded;
        }

        match fmt {
            PixelFormat::Rgba8 => {
                let off = slot_base.checked_add(meta.y_offset as usize)?;
                let needed = (meta.width as usize)
                    .checked_mul(meta.height as usize)?
                    .checked_mul(4)?;
                let len = (meta.data_len as usize).max(needed);
                if off.checked_add(needed)? > raw.len() || len < needed {
                    return None;
                }
                Some(PortalFrame::Rgba {
                    seq: pub_seq,
                    pts_us: meta.pts_us,
                    width: meta.width,
                    height: meta.height,
                    rgba: &raw[off..off + needed],
                })
            }
            PixelFormat::Nv12 => {
                let stride_y = if meta.stride_y >= meta.width {
                    meta.stride_y
                } else {
                    meta.width
                };
                let stride_uv = if meta.stride_uv >= meta.width {
                    meta.stride_uv
                } else {
                    meta.width
                };
                let y_off = slot_base.checked_add(meta.y_offset as usize)?;
                let y_len = (stride_y as usize).checked_mul(meta.height as usize)?;
                let uv_off = slot_base.checked_add(meta.uv_offset as usize)?;
                let uv_h = ((meta.height as usize) + 1) / 2;
                let uv_len = (stride_uv as usize).checked_mul(uv_h)?;
                if y_off.checked_add(y_len)? > raw.len() || uv_off.checked_add(uv_len)? > raw.len()
                {
                    return None;
                }
                Some(PortalFrame::Nv12 {
                    seq: pub_seq,
                    pts_us: meta.pts_us,
                    width: meta.width,
                    height: meta.height,
                    y_plane: &raw[y_off..y_off + y_len],
                    stride_y,
                    uv_plane: &raw[uv_off..uv_off + uv_len],
                    stride_uv,
                })
            }
        }
    }

    fn send_json_line(&mut self, json: &str) -> bool {
        self.ensure_connected();
        let Some(stream) = self.stream.as_mut() else {
            return false;
        };
        let mut line = String::with_capacity(json.len() + 1);
        line.push_str(json);
        line.push('\n');
        match stream.write_all(line.as_bytes()) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
            Err(_) => {
                self.stream = None;
                false
            }
        }
    }

    /// Send normalized pointer movement (`x_norm`, `y_norm` in `0.0..=1.0`).
    pub fn send_pointer_move(&mut self, x_norm: f32, y_norm: f32) -> bool {
        let x = x_norm.clamp(0.0, 1.0);
        let y = y_norm.clamp(0.0, 1.0);
        self.send_json_line(&format!(
            r#"{{"type":"pointer_move","x":{x:.6},"y":{y:.6}}}"#
        ))
    }

    /// Send pointer button press/release (`button`: 1=left, 2=middle, 3=right).
    pub fn send_pointer_button(&mut self, button: u8, pressed: bool, x_norm: f32, y_norm: f32) -> bool {
        let x = x_norm.clamp(0.0, 1.0);
        let y = y_norm.clamp(0.0, 1.0);
        self.send_json_line(&format!(
            r#"{{"type":"pointer_button","button":{button},"pressed":{pressed},"x":{x:.6},"y":{y:.6}}}"#
        ))
    }

    /// Send mouse scroll wheel delta.
    pub fn send_pointer_wheel(&mut self, dx: f32, dy: f32) -> bool {
        self.send_json_line(&format!(
            r#"{{"type":"pointer_wheel","dx":{dx:.4},"dy":{dy:.4}}}"#
        ))
    }

    /// Send keyboard event using SDL keycode/scancode + modifier bitmask.
    pub fn send_key(&mut self, keycode: u32, scancode: u32, mods: u16, pressed: bool) -> bool {
        self.send_json_line(&format!(
            r#"{{"type":"key","keycode":{keycode},"scancode":{scancode},"mods":{mods},"pressed":{pressed}}}"#
        ))
    }

    /// Gracefully request the worker to disconnect and shut down.
    pub fn send_disconnect(&mut self) -> bool {
        self.send_json_line(r#"{"type":"disconnect"}"#)
    }

    /// Terminate child process, unmap SHM, and clean up socket path.
    pub fn shutdown(&mut self) {
        let _ = self.send_disconnect();
        self.stream = None;
        self.shm = None;
        if let Some(mut child) = self.child.take() {
            let deadline = Instant::now() + Duration::from_millis(120);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&self.sock_path);
    }
}

impl Drop for PortalWorkerClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ── Hand-rolled minimal JSON helpers (matching gateway.rs style) ────────────

fn find_key_value<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut rest = json;
    while let Some(idx) = rest.find(&needle) {
        let after = rest[idx + needle.len()..].trim_start();
        if let Some(val) = after.strip_prefix(':') {
            return Some(val.trim_start());
        }
        rest = &rest[idx + needle.len()..];
    }
    None
}

fn json_get_str(json: &str, key: &str) -> Option<String> {
    let val = find_key_value(json, key)?;
    let mut chars = val.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for c in chars {
        if esc {
            match c {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            return Some(out);
        } else {
            out.push(c);
        }
    }
    None
}

fn json_get_f64(json: &str, key: &str) -> Option<f64> {
    let val = find_key_value(json, key)?;
    let end = val
        .find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == 'e' || c == 'E'))
        .unwrap_or(val.len());
    val[..end].parse::<f64>().ok()
}

fn parse_portal_event(line: &str) -> Option<PortalEvent> {
    let kind = json_get_str(line, "type")
        .or_else(|| json_get_str(line, "event"))?;
    match kind.as_str() {
        "milestone" => {
            let phase_str = json_get_str(line, "phase")
                .or_else(|| json_get_str(line, "milestone"))?;
            let phase = TunnelMilestonePhase::from_str(&phase_str)?;
            let detail = json_get_str(line, "detail")
                .or_else(|| json_get_str(line, "message"))
                .unwrap_or_default();
            Some(PortalEvent::Milestone { phase, detail })
        }
        "shm_ready" => {
            let name = json_get_str(line, "name")
                .or_else(|| json_get_str(line, "shm_name"))?;
            let size = json_get_f64(line, "size")
                .or_else(|| json_get_f64(line, "bytes"))
                .map(|v| v.max(0.0) as usize)
                .unwrap_or(0);
            Some(PortalEvent::ShmReady { name, size })
        }
        "error" => {
            let message = json_get_str(line, "message")
                .or_else(|| json_get_str(line, "error"))
                .unwrap_or_else(|| "unknown portal worker error".to_string());
            Some(PortalEvent::Error { message })
        }
        "stats" => Some(PortalEvent::Stats(PortalStats {
            fps: json_get_f64(line, "fps").unwrap_or(0.0) as f32,
            rtt_ms: json_get_f64(line, "rtt_ms").unwrap_or(0.0) as f32,
            bitrate_kbps: json_get_f64(line, "bitrate_kbps").unwrap_or(0.0) as f32,
            width: json_get_f64(line, "width").unwrap_or(0.0).max(0.0) as u32,
            height: json_get_f64(line, "height").unwrap_or(0.0).max(0.0) as u32,
        })),
        _ => None,
    }
}
