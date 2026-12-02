use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAGIC: &[u8; 8] = b"HEREDB02";
pub const VERSION: u32 = 2;
pub const MAX_SHARDS: usize = 16;
pub const HEADER_SIZE: usize = 192;
pub const AUTO_REFRESH_SECS: i64 = 180; // Background refresh after 3 minutes

pub const KIND_FILE: u8 = 0;
pub const KIND_DIR: u8 = 1;
pub const KIND_SYMLINK: u8 = 2;
pub const KIND_OTHER: u8 = 3;

const PROT_READ: i32 = 1;
const MAP_PRIVATE: i32 = 2;
const MAP_FAILED: *mut u8 = usize::MAX as *mut u8;

extern "C" {
    fn mmap(
        addr: *mut u8,
        length: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: i64,
    ) -> *mut u8;
    fn munmap(addr: *mut u8, length: usize) -> i32;
}

#[derive(Debug, Clone)]
pub struct IndexHeader {
    pub count: u32,
    pub built_at: i64,
    pub shards: Vec<(usize, usize)>, // (start_offset, end_offset) in mapped bytes
}

pub struct LoadedIndex {
    pub header: IndexHeader,
    ptr: *mut u8,
    len: usize,
}

// Read-only memory-mapped file slice is safe to share across threads.
unsafe impl Send for LoadedIndex {}
unsafe impl Sync for LoadedIndex {}

impl LoadedIndex {
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for LoadedIndex {
    fn drop(&mut self) {
        if !self.ptr.is_null() && self.len > 0 {
            unsafe {
                munmap(self.ptr, self.len);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub count: usize,
    pub elapsed: Duration,
    pub bytes_written: usize,
}

pub fn cache_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("here");
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".cache").join("here")
}

pub fn index_path() -> PathBuf {
    cache_dir().join("index.hidx")
}

fn lock_path() -> PathBuf {
    cache_dir().join("index.lock")
}

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn should_skip_dir(path: &Path, name: &[u8]) -> bool {
    let bytes = path.as_os_str().as_bytes();
    matches!(
        bytes,
        b"/proc"
            | b"/sys"
            | b"/dev"
            | b"/run"
            | b"/tmp"
            | b"/var/tmp"
            | b"/var/run"
            | b"/var/lock"
            | b"/lost+found"
            | b"/var/lib/docker/overlay2"
            | b"/var/lib/containerd"
            | b"/snap"
    ) || (name == b"objects"
        && path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.as_bytes() == b".git")
            .unwrap_or(false))
}

#[inline]
fn append_record(buf: &mut Vec<u8>, kind: u8, path_bytes: &[u8]) -> bool {
    if path_bytes.len() > u16::MAX as usize || path_bytes.is_empty() {
        return false;
    }
    let name_offset = match path_bytes.iter().rposition(|&b| b == b'/') {
        Some(pos) if pos + 1 < path_bytes.len() => (pos + 1) as u16,
        _ => 0u16,
    };
    let path_len = path_bytes.len() as u16;
    buf.push(kind);
    buf.extend_from_slice(&name_offset.to_le_bytes());
    buf.extend_from_slice(&path_len.to_le_bytes());
    buf.extend_from_slice(path_bytes);
    true
}

pub fn build_index(roots: &[PathBuf], show_progress: bool) -> io::Result<IndexStats> {
    let start = Instant::now();
    let dir = cache_dir();
    fs::create_dir_all(&dir)?;

    let queue: Arc<(Mutex<(VecDeque<PathBuf>, usize)>, Condvar)> =
        Arc::new((Mutex::new((VecDeque::new(), 0)), Condvar::new()));

    {
        let (lock, _) = &*queue;
        let mut guard = lock.lock().unwrap();
        for root in roots {
            if root.exists() {
                guard.0.push_back(root.clone());
            }
        }
    }

    let num_threads = thread::available_parallelism()
        .map(|n| n.get().clamp(2, MAX_SHARDS))
        .unwrap_or(4);

    let total_found = Arc::new(AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));

    let progress_handle = if show_progress {
        let total_clone = Arc::clone(&total_found);
        let done_clone = Arc::clone(&done);
        Some(thread::spawn(move || {
            let frames = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
            let mut i = 0usize;
            while !done_clone.load(Ordering::Relaxed) {
                let count = total_clone.load(Ordering::Relaxed);
                let secs = start.elapsed().as_secs_f64();
                eprint!(
                    "\r\x1b[38;2;125;207;255m{}\x1b[0m \x1b[38;2;192;202;245mIndexing filesystem...\x1b[0m \x1b[38;2;158;206;106m{}\x1b[0m \x1b[38;2;86;95;137mentries ({:.1}s)\x1b[0m\x1b[K",
                    frames[i % frames.len()],
                    format_commas(count),
                    secs
                );
                let _ = io::stderr().flush();
                i = i.wrapping_add(1);
                thread::sleep(Duration::from_millis(80));
            }
            eprint!("\r\x1b[K");
            let _ = io::stderr().flush();
        }))
    } else {
        None
    };

    let mut handles = Vec::with_capacity(num_threads);
    for _ in 0..num_threads {
        let q = Arc::clone(&queue);
        let counter = Arc::clone(&total_found);
        handles.push(thread::spawn(move || {
            let mut local_buf: Vec<u8> = Vec::with_capacity(2 * 1024 * 1024);
            let mut local_count: usize = 0;
            let mut local_pending: Vec<PathBuf> = Vec::with_capacity(64);

            loop {
                let dir_path = {
                    let (lock, cvar) = &*q;
                    let mut guard = lock.lock().unwrap();
                    loop {
                        if let Some(p) = guard.0.pop_front() {
                            guard.1 += 1;
                            break Some(p);
                        }
                        if guard.1 == 0 {
                            cvar.notify_all();
                            break None;
                        }
                        guard = cvar.wait(guard).unwrap();
                    }
                };

                let Some(dir_path) = dir_path else {
                    break;
                };

                if let Ok(read_dir) = fs::read_dir(&dir_path) {
                    let mut batch = 0usize;
                    for entry in read_dir.flatten() {
                        let Ok(ft) = entry.file_type() else {
                            continue;
                        };
                        let p = entry.path();
                        let kind = if ft.is_dir() {
                            KIND_DIR
                        } else if ft.is_symlink() {
                            KIND_SYMLINK
                        } else if ft.is_file() {
                            KIND_FILE
                        } else {
                            KIND_OTHER
                        };

                        if append_record(&mut local_buf, kind, p.as_os_str().as_bytes()) {
                            local_count += 1;
                            batch += 1;
                        }

                        if ft.is_dir() && !should_skip_dir(&p, entry.file_name().as_bytes()) {
                            local_pending.push(p);
                        }
                    }
                    if batch > 0 {
                        counter.fetch_add(batch, Ordering::Relaxed);
                    }
                }

                let (lock, cvar) = &*q;
                let mut guard = lock.lock().unwrap();
                guard.1 -= 1;
                if !local_pending.is_empty() {
                    let pushed = local_pending.len();
                    for sub in local_pending.drain(..) {
                        guard.0.push_back(sub);
                    }
                    if pushed == 1 {
                        cvar.notify_one();
                    } else {
                        cvar.notify_all();
                    }
                } else if guard.0.is_empty() && guard.1 == 0 {
                    cvar.notify_all();
                }
            }

            (local_buf, local_count)
        }));
    }

    let mut chunks = Vec::with_capacity(num_threads);
    let mut count_total: usize = 0;
    let mut body_size: usize = 0;
    for h in handles {
        if let Ok((buf, c)) = h.join() {
            if !buf.is_empty() {
                body_size += buf.len();
                count_total += c;
                chunks.push(buf);
            }
        }
    }

    done.store(true, Ordering::Relaxed);
    if let Some(h) = progress_handle {
        let _ = h.join();
    }

    let built_at = now_unix();
    let final_path = index_path();
    let tmp_path = dir.join(format!("index.hidx.{}.tmp", std::process::id()));

    let num_shards = chunks.len().min(MAX_SHARDS);
    let mut shard_offsets = [0u64; MAX_SHARDS];
    let mut cursor = HEADER_SIZE as u64;
    for (i, chunk) in chunks.iter().take(num_shards).enumerate() {
        shard_offsets[i] = cursor;
        cursor += chunk.len() as u64;
    }

    {
        let mut f = File::create(&tmp_path)?;
        let mut header = [0u8; HEADER_SIZE];
        header[0..8].copy_from_slice(MAGIC);
        header[8..12].copy_from_slice(&VERSION.to_le_bytes());
        header[12..16].copy_from_slice(&(count_total.min(u32::MAX as usize) as u32).to_le_bytes());
        header[16..24].copy_from_slice(&built_at.to_le_bytes());
        header[24..28].copy_from_slice(&(num_shards as u32).to_le_bytes());
        for (i, &off) in shard_offsets.iter().enumerate() {
            let start_b = 32 + i * 8;
            header[start_b..start_b + 8].copy_from_slice(&off.to_le_bytes());
        }
        f.write_all(&header)?;
        for chunk in chunks.iter().take(num_shards) {
            f.write_all(chunk)?;
        }
        f.flush()?;
    }

    fs::rename(&tmp_path, &final_path)?;

    Ok(IndexStats {
        count: count_total,
        elapsed: start.elapsed(),
        bytes_written: HEADER_SIZE + body_size,
    })
}

fn parse_header_bytes(header: &[u8; HEADER_SIZE], total_len: usize) -> io::Result<IndexHeader> {
    if &header[0..8] != MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Outdated or corrupt index header",
        ));
    }
    let version = u32::from_le_bytes(header[8..12].try_into().unwrap());
    if version != VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unsupported index version",
        ));
    }
    let count = u32::from_le_bytes(header[12..16].try_into().unwrap());
    let built_at = i64::from_le_bytes(header[16..24].try_into().unwrap());
    let num_shards = (u32::from_le_bytes(header[24..28].try_into().unwrap()) as usize)
        .min(MAX_SHARDS);

    let mut offsets = Vec::with_capacity(num_shards);
    for i in 0..num_shards {
        let start_b = 32 + i * 8;
        let off = u64::from_le_bytes(header[start_b..start_b + 8].try_into().unwrap()) as usize;
        offsets.push(off);
    }

    let mut shards = Vec::with_capacity(num_shards.max(1));
    if offsets.is_empty() {
        if total_len > HEADER_SIZE {
            shards.push((HEADER_SIZE, total_len));
        }
    } else {
        for i in 0..offsets.len() {
            let s = offsets[i];
            let e = if i + 1 < offsets.len() {
                offsets[i + 1]
            } else {
                total_len
            };
            if s < e && e <= total_len {
                shards.push((s, e));
            }
        }
    }

    Ok(IndexHeader {
        count,
        built_at,
        shards,
    })
}

/// Zero-copy mmap loader for instant (< 0.1 ms) startup!
pub fn load_index() -> io::Result<LoadedIndex> {
    let path = index_path();
    let file = File::open(&path)?;
    let len = file.metadata()?.len() as usize;
    if len < HEADER_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Index file too small",
        ));
    }

    let mapped = unsafe { mmap(ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, file.as_raw_fd(), 0) };
    if mapped == MAP_FAILED || mapped.is_null() {
        return Err(io::Error::last_os_error());
    }

    let header_slice: &[u8; HEADER_SIZE] = unsafe {
        slice::from_raw_parts(mapped, HEADER_SIZE)
            .try_into()
            .unwrap()
    };

    let header = match parse_header_bytes(header_slice, len) {
        Ok(h) => h,
        Err(e) => {
            unsafe {
                munmap(mapped, len);
            }
            return Err(e);
        }
    };

    Ok(LoadedIndex {
        header,
        ptr: mapped,
        len,
    })
}

pub fn read_header_only() -> io::Result<(IndexHeader, u64)> {
    let path = index_path();
    let meta = fs::metadata(&path)?;
    let mut f = File::open(&path)?;
    let mut header = [0u8; HEADER_SIZE];
    io::Read::read_exact(&mut f, &mut header)?;
    let parsed = parse_header_bytes(&header, meta.len() as usize)?;
    Ok((parsed, meta.len()))
}

pub fn default_roots() -> Vec<PathBuf> {
    vec![PathBuf::from("/")]
}

pub fn maybe_spawn_bg_reindex(built_at: i64) {
    let age = now_unix().saturating_sub(built_at);
    if age < AUTO_REFRESH_SECS {
        return;
    }

    let lock = lock_path();
    if let Ok(meta) = fs::metadata(&lock) {
        if let Ok(modified) = meta.modified() {
            if modified.elapsed().unwrap_or_default() < Duration::from_secs(60) {
                return;
            }
        }
    }

    let _ = fs::create_dir_all(cache_dir());
    let _ = fs::write(&lock, format!("{}", std::process::id()));

    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe)
            .arg("--bg-reindex")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn run_bg_reindex() {
    let lock = lock_path();
    let _ = build_index(&default_roots(), false);
    let _ = fs::remove_file(&lock);
}

pub fn format_commas(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
