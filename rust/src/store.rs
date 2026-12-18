use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::{self, Json};
use crate::model::{
    Anchor, CalibrationConfig, Floorplan, Room, SignalFrame, Wall, format_rfc3339, now_ms,
};

#[derive(Debug, Clone)]
pub struct RecordingInfo {
    pub name: String,
    pub size_bytes: u64,
    pub mod_time_ms: i64,
}

impl RecordingInfo {
    pub fn to_json(&self) -> Json {
        let mut m = Json::obj();
        m.insert("name".into(), Json::Str(self.name.clone()));
        m.insert("size_bytes".into(), Json::Num(self.size_bytes as f64));
        m.insert("mod_time".into(), Json::Str(format_rfc3339(self.mod_time_ms)));
        Json::Obj(m)
    }
}

const MAX_FLOORPLAN_BYTES: u64 = 2 * 1024 * 1024;
const MAX_RECORDING_BYTES: u64 = 50 * 1024 * 1024;
const MAX_TOTAL_RECORDING_BYTES: u64 = 512 * 1024 * 1024;
const MAX_RECORDING_FILES: usize = 256;
const MAX_RECORDING_LINE_BYTES: usize = 256 * 1024;
const MAX_RECORDING_LINES: usize = 50_000;
const MAX_REPLAY_FRAMES: usize = 20_000;
const MAX_LIST_RECORDINGS: usize = 256;
const MAX_SCAN_RECORDING_ENTRIES: usize = 1024;
const MAX_RECORDING_PREFIX_LEN: usize = 48;

#[cfg(any(target_os = "macos", target_os = "ios"))]
const UNIX_O_NOFOLLOW: i32 = 0x0100;
#[cfg(any(target_os = "macos", target_os = "ios"))]
const UNIX_O_NONBLOCK: i32 = 0x0004;
#[cfg(any(target_os = "macos", target_os = "ios"))]
const UNIX_O_DIRECTORY: i32 = 0x0010_0000;

#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "dragonfly"))]
const UNIX_O_NOFOLLOW: i32 = 0x0100;
#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "dragonfly"))]
const UNIX_O_NONBLOCK: i32 = 0x0004;
#[cfg(any(target_os = "freebsd", target_os = "openbsd", target_os = "dragonfly"))]
const UNIX_O_DIRECTORY: i32 = 0x0002_0000;

#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
const UNIX_O_NOFOLLOW: i32 = 0x0000_8000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
const UNIX_O_NONBLOCK: i32 = 0x0000_0800;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "m68k"
    )
))]
const UNIX_O_DIRECTORY: i32 = 0x0000_4000;

#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64"
    )
))]
const UNIX_O_NOFOLLOW: i32 = 0x0002_0000;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64"
    )
))]
const UNIX_O_NONBLOCK: i32 = 0x0000_0800;
#[cfg(all(
    any(target_os = "linux", target_os = "android"),
    any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "riscv64",
        target_arch = "s390x",
        target_arch = "loongarch64"
    )
))]
const UNIX_O_DIRECTORY: i32 = 0x0001_0000;

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
))]
fn open_regular_file_nofollow(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(UNIX_O_NOFOLLOW | UNIX_O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
)))]
fn open_regular_file_nofollow(path: &Path) -> std::io::Result<File> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    File::open(path)
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
))]
fn sync_dir_nofollow(path: &Path) {
    use std::os::unix::fs::OpenOptionsExt;
    if let Ok(dir) = OpenOptions::new()
        .read(true)
        .custom_flags(UNIX_O_NOFOLLOW | UNIX_O_DIRECTORY | UNIX_O_NONBLOCK)
        .open(path)
    {
        let _ = dir.sync_all();
    }
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
)))]
fn sync_dir_nofollow(_path: &Path) {}

/// Reads one newline-delimited line without allocating beyond `max_len` bytes.
/// Returns `Ok(None)` at EOF, `Ok(Some(None))` when a line exceeds `max_len` (discarded cleanly),
/// and `Ok(Some(Some(line)))` for a valid bounded UTF-8 line.
fn read_bounded_jsonl_line<R: BufRead>(
    reader: &mut R,
    max_len: usize,
) -> std::io::Result<Option<Option<String>>> {
    let mut buf = Vec::new();
    let mut exceeded = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() && !exceeded {
                return Ok(None);
            }
            break;
        }
        if let Some(nl) = available.iter().position(|&b| b == b'\n') {
            if !exceeded {
                if buf.len() + nl > max_len {
                    exceeded = true;
                    buf.clear();
                } else {
                    buf.extend_from_slice(&available[..nl]);
                }
            }
            reader.consume(nl + 1);
            break;
        }
        let len = available.len();
        if !exceeded {
            if buf.len() + len > max_len {
                exceeded = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
    if exceeded {
        return Ok(Some(None));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(String::from_utf8(buf).ok()))
}

#[cfg(unix)]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
fn create_exclusive_private_file(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().write(true).create_new(true).open(path)
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
))]
fn ensure_private_dir(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(format!("data directory is not a real directory: {}", path.display()));
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .map_err(|err| format!("create data dir: {err}"))?;
        }
        Err(e) => return Err(format!("inspect data dir: {e}")),
    }
    // Open directory with O_NOFOLLOW | O_DIRECTORY and apply fchmod on the FD (zero TOCTOU).
    let dir_file = OpenOptions::new()
        .read(true)
        .custom_flags(UNIX_O_NOFOLLOW | UNIX_O_DIRECTORY | UNIX_O_NONBLOCK)
        .open(path)
        .map_err(|_| format!("data directory is not a real directory: {}", path.display()))?;
    let meta = dir_file.metadata().map_err(|e| format!("inspect data dir: {e}"))?;
    if !meta.file_type().is_dir() {
        return Err(format!("data directory is not a real directory: {}", path.display()));
    }
    let my_uid = unsafe { geteuid() };
    if meta.uid() != my_uid {
        return Err(format!("data directory is not owned by current user: {}", path.display()));
    }
    dir_file
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod data dir: {e}"))
}

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "dragonfly",
    all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "m68k",
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "riscv64",
            target_arch = "s390x",
            target_arch = "loongarch64"
        )
    )
)))]
fn ensure_private_dir(path: &Path) -> Result<(), String> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(format!("data directory is not a real directory: {}", path.display()));
        }
    } else {
        fs::create_dir_all(path).map_err(|e| format!("create data dir: {e}"))?;
    }
    Ok(())
}

fn is_safe_recording_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.starts_with('.') || !name.ends_with(".jsonl") {
        return false;
    }
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

struct RecorderState {
    file: Option<File>,
    name: String,
    bytes_written: u64,
    max_file_bytes: u64,
}

pub struct Store {
    data_dir: PathBuf,
    record_dir: PathBuf,
    fp_lock: Mutex<()>,
    seq: AtomicU64,
    rec: Mutex<RecorderState>,
}

impl Store {
    pub fn new(data_dir: &str) -> Result<Self, String> {
        let base = if data_dir.is_empty() {
            PathBuf::from("./data")
        } else {
            PathBuf::from(data_dir)
        };
        let record_dir = base.join("recordings");
        ensure_private_dir(&base)?;
        ensure_private_dir(&record_dir)?;
        Ok(Self {
            data_dir: base,
            record_dir,
            fp_lock: Mutex::new(()),
            seq: AtomicU64::new(1),
            rec: Mutex::new(RecorderState {
                file: None,
                name: String::new(),
                bytes_written: 0,
                max_file_bytes: MAX_RECORDING_BYTES,
            }),
        })
    }

    fn floorplan_path(&self) -> PathBuf {
        self.data_dir.join("floorplan.json")
    }

    pub fn load_floorplan(&self) -> Result<Floorplan, String> {
        let path = self.floorplan_path();
        let file = match open_regular_file_nofollow(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                let fp = preset_floorplan("room");
                let _ = self.save_floorplan(&fp);
                return Ok(fp);
            }
            Err(_) => return Err("invalid floorplan file".to_string()),
        };
        let meta = file.metadata().map_err(|_| "invalid floorplan file".to_string())?;
        if !meta.file_type().is_file() || meta.len() > MAX_FLOORPLAN_BYTES {
            return Err("invalid floorplan file".to_string());
        }
        let mut raw_bytes = Vec::new();
        file.take(MAX_FLOORPLAN_BYTES + 1)
            .read_to_end(&mut raw_bytes)
            .map_err(|e| e.to_string())?;
        if raw_bytes.len() as u64 > MAX_FLOORPLAN_BYTES {
            return Err("invalid floorplan file".to_string());
        }
        let raw = String::from_utf8(raw_bytes).unwrap_or_default();
        let parsed = json::parse(&raw)
            .ok()
            .and_then(|j| Floorplan::from_json(&j))
            .filter(|fp| fp.width_m > 0.0 && fp.height_m > 0.0)
            .unwrap_or_else(|| preset_floorplan("room"));
        Ok(parsed)
    }

    pub fn save_floorplan(&self, fp: &Floorplan) -> Result<(), String> {
        let _guard = self.fp_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut copy = fp.clone();
        copy.updated_at_ms = now_ms();
        let data = copy.to_json().to_json_pretty();
        if data.len() as u64 > MAX_FLOORPLAN_BYTES {
            return Err("floorplan exceeds maximum size limit".to_string());
        }
        let pid = std::process::id();
        let ts_ns = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut tmp_path = None;
        let mut tmp_file = None;
        for _ in 0..32 {
            let n = self.seq.fetch_add(1, Ordering::Relaxed);
            let candidate = self.data_dir.join(format!("floorplan-{pid}-{ts_ns}-{n}.tmp"));
            match create_exclusive_private_file(&candidate) {
                Ok(f) => {
                    tmp_path = Some(candidate);
                    tmp_file = Some(f);
                    break;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        let (Some(tmp), Some(mut f)) = (tmp_path, tmp_file) else {
            return Err("failed to create temporary floorplan file".to_string());
        };
        if let Err(e) = f
            .write_all(data.as_bytes())
            .and_then(|_| f.flush())
            .and_then(|_| f.sync_all())
        {
            drop(f);
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        drop(f);
        if let Err(e) = fs::rename(&tmp, self.floorplan_path()) {
            let _ = fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        sync_dir_nofollow(&self.data_dir);
        Ok(())
    }

    fn recording_quota_usage(&self) -> (usize, u64) {
        let Ok(entries) = fs::read_dir(&self.record_dir) else {
            return (0, 0);
        };
        let mut count = 0usize;
        let mut total_bytes = 0u64;
        for entry in entries.flatten().take(MAX_SCAN_RECORDING_ENTRIES) {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_safe_recording_filename(&name) {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                if meta.file_type().is_file() {
                    count += 1;
                    total_bytes = total_bytes.saturating_add(meta.len());
                }
            }
        }
        (count, total_bytes)
    }

    pub fn start_recording(&self, label: &str) -> Result<String, String> {
        let mut st = self.rec.lock().unwrap_or_else(|e| e.into_inner());
        if st.file.is_some() {
            return Ok(st.name.clone());
        }
        let (existing_count, existing_bytes) = self.recording_quota_usage();
        if existing_count >= MAX_RECORDING_FILES {
            return Err("recording file count limit reached".to_string());
        }
        if existing_bytes >= MAX_TOTAL_RECORDING_BYTES {
            return Err("recording storage quota exceeded".to_string());
        }
        let remaining_quota = MAX_TOTAL_RECORDING_BYTES.saturating_sub(existing_bytes);
        let max_file_bytes = MAX_RECORDING_BYTES.min(remaining_quota);
        let safe: String = label
            .trim()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .take(MAX_RECORDING_PREFIX_LEN)
            .collect();
        let trimmed = safe.trim_matches('-');
        let prefix = if trimmed.is_empty() { "capture" } else { trimmed };
        let ts_sec = now_ms() / 1000;
        let mut chosen_name = None;
        let mut opened = None;
        for attempt in 0..32u64 {
            let candidate_name = if attempt == 0 {
                format!("{prefix}-{ts_sec}.jsonl")
            } else {
                let n = self.seq.fetch_add(1, Ordering::Relaxed);
                format!("{prefix}-{ts_sec}-{n}.jsonl")
            };
            let full_path = self.record_dir.join(&candidate_name);
            match create_exclusive_private_file(&full_path) {
                Ok(f) => {
                    chosen_name = Some(candidate_name);
                    opened = Some(f);
                    break;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        let (Some(name), Some(f)) = (chosen_name, opened) else {
            return Err("failed to create recording file".to_string());
        };
        st.file = Some(f);
        st.name = name.clone();
        st.bytes_written = 0;
        st.max_file_bytes = max_file_bytes;
        Ok(name)
    }

    pub fn append_frame(&self, frame: &SignalFrame) {
        let mut st = self.rec.lock().unwrap_or_else(|e| e.into_inner());
        if st.file.is_none() {
            return;
        }
        let line = frame.to_json().to_json_string();
        let add_bytes = line.len() as u64 + 1;
        if st.bytes_written.saturating_add(add_bytes) > st.max_file_bytes {
            st.file = None;
            st.name.clear();
            st.bytes_written = 0;
            return;
        }
        if let Some(ref mut f) = st.file {
            if writeln!(f, "{line}").is_ok() {
                st.bytes_written = st.bytes_written.saturating_add(add_bytes);
            } else {
                st.file = None;
                st.name.clear();
                st.bytes_written = 0;
            }
        }
    }

    pub fn stop_recording(&self) -> String {
        let mut st = self.rec.lock().unwrap_or_else(|e| e.into_inner());
        st.file = None;
        st.bytes_written = 0;
        std::mem::take(&mut st.name)
    }

    pub fn recording_status(&self) -> (bool, String) {
        let st = self.rec.lock().unwrap_or_else(|e| e.into_inner());
        (st.file.is_some(), st.name.clone())
    }

    pub fn list_recordings(&self) -> Vec<RecordingInfo> {
        let Ok(entries) = fs::read_dir(&self.record_dir) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in entries.flatten().take(MAX_SCAN_RECORDING_ENTRIES) {
            let name = entry.file_name().to_string_lossy().to_string();
            if !is_safe_recording_filename(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if !meta.file_type().is_file() || meta.len() > MAX_RECORDING_BYTES {
                continue;
            }
            let mod_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            out.push(RecordingInfo {
                name,
                size_bytes: meta.len(),
                mod_time_ms: mod_ms,
            });
        }
        out.sort_by(|a, b| b.mod_time_ms.cmp(&a.mod_time_ms));
        out.truncate(MAX_LIST_RECORDINGS);
        out
    }

    pub fn load_recording(&self, name: &str) -> Result<Vec<SignalFrame>, String> {
        if !is_safe_recording_filename(name) {
            return Err("invalid recording name".to_string());
        }
        let path = self.record_dir.join(name);
        let file = open_regular_file_nofollow(&path).map_err(|_| "recording not found".to_string())?;
        let meta = file.metadata().map_err(|_| "invalid recording file".to_string())?;
        if !meta.file_type().is_file() || meta.len() > MAX_RECORDING_BYTES {
            return Err("invalid recording file".to_string());
        }
        let mut reader = BufReader::new(file.take(MAX_RECORDING_BYTES));
        let mut frames = Vec::new();
        let mut lines_read = 0usize;
        while frames.len() < MAX_REPLAY_FRAMES && lines_read < MAX_RECORDING_LINES {
            lines_read += 1;
            match read_bounded_jsonl_line(&mut reader, MAX_RECORDING_LINE_BYTES) {
                Ok(None) => break,
                Ok(Some(None)) => continue,
                Ok(Some(Some(line))) => {
                    if let Ok(j) = json::parse(&line) {
                        if let Some(fr) = SignalFrame::from_json(&j) {
                            frames.push(fr);
                        }
                    }
                }
                Err(_) => return Err("failed to read recording".to_string()),
            }
        }
        Ok(frames)
    }
}

pub fn preset_floorplan(name: &str) -> Floorplan {
    let mut cal = CalibrationConfig::default();
    if cfg!(target_os = "macos") {
        // Apple Silicon (M1/M2/M3/M4) and Intel Mac CoreWLAN report firmware-smoothed 1 dBm
        // integer RSSI; 0.18 balances idle quantization rejection with reliable walk detection.
        cal.motion_threshold = 0.18;
    }
    let updated = now_ms();
    match name {
        "room" | "" => Floorplan {
            name: "Single Room 3D Volume (Mesh Auto-Map)".into(),
            width_m: 10.0,
            height_m: 8.0,
            calibration: cal,
            rooms: vec![Room {
                id: "rm-main".into(),
                name: "Current Room".into(),
                x: 0.4,
                y: 0.4,
                w: 9.2,
                h: 7.2,
                color: "#06b6d4".into(),
            }],
            walls: vec![
                Wall { id: "w-n".into(), x1: 0.4, y1: 0.4, x2: 9.6, y2: 0.4, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-s".into(), x1: 0.4, y1: 7.6, x2: 9.6, y2: 7.6, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-w".into(), x1: 0.4, y1: 0.4, x2: 0.4, y2: 7.6, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-e".into(), x1: 9.6, y1: 0.4, x2: 9.6, y2: 7.6, material: "drywall".into(), attenuation_db: 3.5 },
            ],
            anchors: vec![Anchor {
                id: "rx-local".into(),
                label: "Center".into(),
                role: "sensor".into(),
                bssid: String::new(),
                node_id: "local".into(),
                x: 5.0,
                y: 4.0,
                tx_power_1m: 0.0,
            }],
            fingerprints: Vec::new(),
            updated_at_ms: updated,
        },
        "studio" => Floorplan {
            name: "Ubuntu Studio Loft".into(),
            width_m: 10.0,
            height_m: 8.0,
            calibration: cal,
            rooms: vec![
                Room { id: "rm-main".into(), name: "Main Studio".into(), x: 0.4, y: 0.4, w: 6.2, h: 7.2, color: "#0ea5e9".into() },
                Room { id: "rm-work".into(), name: "Work Bay".into(), x: 6.6, y: 0.4, w: 3.0, h: 4.0, color: "#10b981".into() },
                Room { id: "rm-bath".into(), name: "Utility".into(), x: 6.6, y: 4.4, w: 3.0, h: 3.2, color: "#8b5cf6".into() },
            ],
            walls: vec![
                Wall { id: "w-outer-n".into(), x1: 0.4, y1: 0.4, x2: 9.6, y2: 0.4, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-outer-s".into(), x1: 0.4, y1: 7.6, x2: 9.6, y2: 7.6, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-outer-w".into(), x1: 0.4, y1: 0.4, x2: 0.4, y2: 7.6, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-outer-e".into(), x1: 9.6, y1: 0.4, x2: 9.6, y2: 7.6, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-int-1".into(), x1: 6.6, y1: 0.4, x2: 6.6, y2: 2.4, material: "glass".into(), attenuation_db: 2.0 },
                Wall { id: "w-int-2".into(), x1: 6.6, y1: 3.8, x2: 6.6, y2: 7.6, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-int-3".into(), x1: 6.6, y1: 4.4, x2: 9.6, y2: 4.4, material: "drywall".into(), attenuation_db: 3.5 },
            ],
            anchors: vec![
                Anchor { id: "ap-1".into(), label: "Router-North".into(), role: "ap".into(), bssid: "aa:bb:cc:11:22:01".into(), node_id: String::new(), x: 1.4, y: 1.1, tx_power_1m: -38.0 },
                Anchor { id: "ap-2".into(), label: "Mesh-East".into(), role: "ap".into(), bssid: "aa:bb:cc:11:22:02".into(), node_id: String::new(), x: 8.8, y: 1.4, tx_power_1m: -38.0 },
                Anchor { id: "rx-1".into(), label: "Ubuntu-South".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-south".into(), x: 5.0, y: 7.0, tx_power_1m: 0.0 },
                Anchor { id: "rx-2".into(), label: "ESP32-West".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-west".into(), x: 1.0, y: 6.4, tx_power_1m: 0.0 },
            ],
            fingerprints: Vec::new(),
            updated_at_ms: updated,
        },
        "blank" => Floorplan {
            name: "Custom Floorplan".into(),
            width_m: 12.0,
            height_m: 9.0,
            calibration: cal,
            rooms: Vec::new(),
            walls: Vec::new(),
            anchors: vec![Anchor {
                id: "rx-local".into(),
                label: "Ubuntu-Host".into(),
                role: "sensor".into(),
                bssid: String::new(),
                node_id: "local".into(),
                x: 6.0,
                y: 4.5,
                tx_power_1m: 0.0,
            }],
            fingerprints: Vec::new(),
            updated_at_ms: updated,
        },
        _ => Floorplan {
            name: "Smart Apartment (RF Mesh Demo)".into(),
            width_m: 14.0,
            height_m: 10.0,
            calibration: cal,
            rooms: vec![
                Room { id: "rm-living".into(), name: "Living Room".into(), x: 0.5, y: 0.5, w: 5.5, h: 4.8, color: "#0ea5e9".into() },
                Room { id: "rm-office".into(), name: "Home Office".into(), x: 8.0, y: 0.5, w: 5.5, h: 4.8, color: "#10b981".into() },
                Room { id: "rm-hall".into(), name: "Hallway".into(), x: 6.0, y: 0.5, w: 2.0, h: 9.0, color: "#6366f1".into() },
                Room { id: "rm-bedroom".into(), name: "Bedroom".into(), x: 0.5, y: 5.3, w: 5.5, h: 4.2, color: "#a855f7".into() },
                Room { id: "rm-kitchen".into(), name: "Kitchen & Dining".into(), x: 8.0, y: 5.3, w: 5.5, h: 4.2, color: "#f59e0b".into() },
            ],
            walls: vec![
                Wall { id: "w-ext-n".into(), x1: 0.5, y1: 0.5, x2: 13.5, y2: 0.5, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-ext-s".into(), x1: 0.5, y1: 9.5, x2: 13.5, y2: 9.5, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-ext-w".into(), x1: 0.5, y1: 0.5, x2: 0.5, y2: 9.5, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-ext-e".into(), x1: 13.5, y1: 0.5, x2: 13.5, y2: 9.5, material: "concrete".into(), attenuation_db: 10.0 },
                Wall { id: "w-liv-bed".into(), x1: 0.5, y1: 5.3, x2: 6.0, y2: 5.3, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-liv-hall-a".into(), x1: 6.0, y1: 0.5, x2: 6.0, y2: 2.3, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-liv-hall-b".into(), x1: 6.0, y1: 3.8, x2: 6.0, y2: 6.4, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-bed-hall".into(), x1: 6.0, y1: 8.0, x2: 6.0, y2: 9.5, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-off-hall-a".into(), x1: 8.0, y1: 0.5, x2: 8.0, y2: 2.4, material: "glass".into(), attenuation_db: 2.0 },
                Wall { id: "w-off-hall-b".into(), x1: 8.0, y1: 3.9, x2: 8.0, y2: 6.2, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-kit-hall".into(), x1: 8.0, y1: 7.8, x2: 8.0, y2: 9.5, material: "drywall".into(), attenuation_db: 3.5 },
                Wall { id: "w-off-kit".into(), x1: 8.0, y1: 5.3, x2: 11.4, y2: 5.3, material: "wood".into(), attenuation_db: 4.0 },
            ],
            anchors: vec![
                Anchor { id: "ap-living".into(), label: "AP-Living-5G".into(), role: "ap".into(), bssid: "aa:bb:cc:11:22:01".into(), node_id: String::new(), x: 1.2, y: 1.2, tx_power_1m: -38.0 },
                Anchor { id: "ap-office".into(), label: "AP-Office-5G".into(), role: "ap".into(), bssid: "aa:bb:cc:11:22:02".into(), node_id: String::new(), x: 12.8, y: 1.2, tx_power_1m: -38.0 },
                Anchor { id: "ap-kitchen".into(), label: "AP-Kitchen-2G".into(), role: "ap".into(), bssid: "aa:bb:cc:11:22:03".into(), node_id: String::new(), x: 12.8, y: 8.8, tx_power_1m: -39.0 },
                Anchor { id: "rx-west".into(), label: "Ubuntu-Node-W".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-west".into(), x: 1.2, y: 8.8, tx_power_1m: 0.0 },
                Anchor { id: "rx-center".into(), label: "ESP32-Hall".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-center".into(), x: 7.0, y: 1.1, tx_power_1m: 0.0 },
                Anchor { id: "rx-south".into(), label: "Ubuntu-Node-S".into(), role: "sensor".into(), bssid: String::new(), node_id: "node-south".into(), x: 7.0, y: 9.0, tx_power_1m: 0.0 },
            ],
            fingerprints: Vec::new(),
            updated_at_ms: updated,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_store_atomic_permissions_and_symlink_protection() {
        let dir = std::env::temp_dir().join(format!("wavemap-store-sec-{}", now_ms()));
        let _ = fs::remove_dir_all(&dir);
        let st = Store::new(&dir.to_string_lossy()).expect("create store");

        let fp = preset_floorplan("room");
        st.save_floorplan(&fp).expect("save floorplan");
        let loaded = st.load_floorplan().expect("load floorplan");
        assert_eq!(loaded.name, fp.name);

        // Starting two recordings within the same second creates distinct exclusive files.
        let r1 = st.start_recording("audit").expect("rec1");
        st.stop_recording();
        let r2 = st.start_recording("audit").expect("rec2");
        st.stop_recording();
        assert_ne!(r1, r2, "same-second recordings must not overwrite each other");

        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};

            let fp_meta = fs::metadata(dir.join("floorplan.json")).expect("fp meta");
            assert_eq!(fp_meta.permissions().mode() & 0o777, 0o600);

            // Replace floorplan.json with a symlink and verify load_floorplan rejects it.
            let target = dir.join("decoy.txt");
            fs::write(&target, "{}").unwrap();
            fs::remove_file(dir.join("floorplan.json")).unwrap();
            symlink(&target, dir.join("floorplan.json")).unwrap();
            assert!(
                st.load_floorplan().is_err(),
                "load_floorplan must reject symlinks"
            );
            // Symlink inside recordings/ must be ignored by list_recordings and rejected by load_recording.
            let rec_decoy = dir.join("recordings").join("evil-link.jsonl");
            symlink(&target, &rec_decoy).unwrap();
            let listed = st.list_recordings();
            assert!(
                listed.iter().all(|r| r.name != "evil-link.jsonl"),
                "list_recordings must ignore symlinks"
            );
            assert!(
                st.load_recording("evil-link.jsonl").is_err(),
                "load_recording must reject symlinks"
            );

            // Oversized (>256 KiB) JSONL line is safely skipped without unbounded allocation.
            let big_name = "oversized-line.jsonl";
            let big_path = dir.join("recordings").join(big_name);
            let mut content = "x".repeat(MAX_RECORDING_LINE_BYTES + 4096);
            content.push('\n');
            content.push_str(
                r#"{"timestamp_ms":1000,"source_mode":"simulator","interface":"sim0","samples":[]}"#,
            );
            content.push('\n');
            fs::write(&big_path, content).unwrap();
            let loaded_frames = st.load_recording(big_name).expect("bounded load");
            assert_eq!(loaded_frames.len(), 1);

            // Leading-dot recording filenames must be rejected.
            assert!(
                st.load_recording(".hidden.jsonl").is_err(),
                "leading-dot recording filename must be rejected"
            );

            // FIFO placed in recordings/ must be rejected immediately via O_NONBLOCK without hanging.
            unsafe extern "C" {
                fn mkfifo(path: *const std::ffi::c_char, mode: u32) -> i32;
            }
            let fifo_path = dir.join("recordings").join("hang-trap.jsonl");
            let c_fifo = std::ffi::CString::new(fifo_path.to_string_lossy().as_bytes()).unwrap();
            let rc = unsafe { mkfifo(c_fifo.as_ptr(), 0o600) };
            assert_eq!(rc, 0, "mkfifo failed");
            assert!(
                st.load_recording("hang-trap.jsonl").is_err(),
                "FIFO must be rejected immediately without blocking"
            );
            let _ = fs::remove_file(&fifo_path);
        }

        // Oversized (>2 MiB) floorplan must be rejected before disk write.
        let mut huge_fp = preset_floorplan("room");
        huge_fp.name = "A".repeat((MAX_FLOORPLAN_BYTES as usize) + 1024);
        assert!(
            st.save_floorplan(&huge_fp).is_err(),
            "save_floorplan must reject payloads larger than MAX_FLOORPLAN_BYTES"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
