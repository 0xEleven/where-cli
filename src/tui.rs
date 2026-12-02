use crate::copy::{
    delete_path, extract_to_cwd, is_archive_name, perform_transfer_silent, targz_items_to_cwd,
    zip_items_to_cwd, TransferMode,
};
use crate::format::{format_age, format_date, format_perms, format_size_mb_gb, format_size_plain};
use crate::icons::{
    icon_for, TN_BLUE, TN_CYAN, TN_DIM, TN_FG, TN_GREEN, TN_ORANGE, TN_PURPLE, TN_RED, TN_TEAL,
    TN_YELLOW,
};
use crate::index::{
    build_index, default_roots, format_commas, load_index, now_unix, IndexStats, LoadedIndex,
};
use crate::openwith::{apps_for_hit, launch_app, launch_custom_command, OpenWithApp};
use crate::search::{
    find_highlight_ranges, is_in_dir, search_index, KindFilter, SearchHit, SearchOptions, SortBy,
};
use crate::state::save_results;

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

// Linux x86_64 termios FFI (zero external crates)
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const TIOCGWINSZ: u64 = 0x5413;

const ICANON: u32 = 0o0000002;
const ECHO: u32 = 0o0000010;
const ISIG: u32 = 0o0000001;
const IEXTEN: u32 = 0o0100000;
const IXON: u32 = 0o0002000;
const ICRNL: u32 = 0o0000400;
const OPOST: u32 = 0o0000001;
const VMIN: usize = 6;
const VTIME: usize = 5;

#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_line: u8,
    c_cc: [u8; 32],
    c_ispeed: u32,
    c_ospeed: u32,
}

#[repr(C)]
struct WinSize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn poll(fds: *mut PollFd, nfds: u64, timeout: i32) -> i32;
    fn read(fd: i32, buf: *mut std::ffi::c_void, count: usize) -> isize;
}

/// Raw unbuffered fd-0 reader with small internal byte queue so rapid touchpad/mouse
/// bursts and escape sequences are parsed cleanly without touching std::io::stdin's BufReader.
struct TermInput {
    buf: [u8; 256],
    pos: usize,
    len: usize,
}

impl TermInput {
    fn new() -> Self {
        Self {
            buf: [0u8; 256],
            pos: 0,
            len: 0,
        }
    }

    fn fill(&mut self, timeout_ms: i32) -> io::Result<bool> {
        if self.pos < self.len {
            return Ok(true);
        }
        self.pos = 0;
        self.len = 0;
        if timeout_ms >= 0 {
            let mut pfd = PollFd {
                fd: 0,
                events: 1, // POLLIN
                revents: 0,
            };
            let ready = unsafe { poll(&mut pfd as *mut PollFd, 1, timeout_ms) };
            if ready <= 0 {
                return Ok(false);
            }
        }
        let n = unsafe {
            read(
                0,
                self.buf.as_mut_ptr() as *mut std::ffi::c_void,
                self.buf.len(),
            )
        };
        if n <= 0 {
            return Ok(false);
        }
        self.len = n as usize;
        Ok(true)
    }

    fn next_byte(&mut self, timeout_ms: i32) -> io::Result<Option<u8>> {
        if self.pos >= self.len {
            if !self.fill(timeout_ms)? {
                return Ok(None);
            }
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    fn read_key(&mut self, timeout_ms: i32) -> io::Result<Key> {
        let Some(first) = self.next_byte(timeout_ms)? else {
            return if timeout_ms < 0 {
                Ok(Key::Ctrl('q'))
            } else {
                Ok(Key::None)
            };
        };

        match first {
            0x1b => {
                // Peek if an escape sequence follows within 20ms
                let Some(b1) = self.next_byte(20)? else {
                    return Ok(Key::Esc);
                };
                // If next byte isn't CSI (`[`) or SS3 (`O`), push it back and treat this as standalone Esc!
                if b1 != b'[' && b1 != b'O' {
                    if self.pos > 0 {
                        self.pos -= 1;
                    }
                    return Ok(Key::Esc);
                }
                let mut seq = [0u8; 40];
                seq[0] = b1;
                let mut n = 1usize;

                while n < seq.len() {
                    let Some(ch) = self.next_byte(15)? else {
                        break;
                    };
                    seq[n] = ch;
                    n += 1;
                    if ch.is_ascii_alphabetic() || ch == b'~' {
                        break;
                    }
                }

                let s = &seq[..n];
                if s.starts_with(b"[<") {
                    if let Ok(text) = std::str::from_utf8(&s[2..]) {
                        let is_press = text.ends_with('M');
                        let body = text.trim_end_matches(|c| c == 'M' || c == 'm');
                        let parts: Vec<&str> = body.split(';').collect();
                        if parts.len() == 3 {
                            let cb = parts[0].parse::<u32>().unwrap_or(99);
                            let col = parts[1].parse::<usize>().unwrap_or(1);
                            let row = parts[2].parse::<usize>().unwrap_or(1);
                            if cb == 64 {
                                return Ok(Key::MouseScrollUp);
                            } else if cb == 65 {
                                return Ok(Key::MouseScrollDown);
                            } else if cb & 32 != 0 {
                                return Ok(Key::MouseMove(col, row));
                            } else if is_press {
                                let btn = cb & 0b11;
                                if btn == 0 {
                                    return Ok(Key::MouseLeft(col, row));
                                } else if btn == 2 {
                                    return Ok(Key::MouseRight(col, row));
                                }
                            }
                        }
                    }
                    return Ok(Key::None);
                }

                match s {
                    b"[A" | b"OA" => Ok(Key::Up),
                    b"[B" | b"OB" => Ok(Key::Down),
                    b"[C" | b"OC" => Ok(Key::Right),
                    b"[D" | b"OD" => Ok(Key::Left),
                    b"[H" | b"OH" | b"[1~" => Ok(Key::Home),
                    b"[F" | b"OF" | b"[4~" => Ok(Key::End),
                    b"[5~" => Ok(Key::PageUp),
                    b"[6~" => Ok(Key::PageDown),
                    b"[3~" => Ok(Key::Delete),
                    b"OQ" | b"[12~" => Ok(Key::F2),
                    b"OR" | b"[13~" => Ok(Key::F3),
                    b"OS" | b"[14~" => Ok(Key::F4),
                    b"[15~" => Ok(Key::F5),
                    _ => Ok(Key::None),
                }
            }
            b'\r' | b'\n' => Ok(Key::Enter),
            b'\t' => Ok(Key::Tab),
            0x7f | 0x08 => Ok(Key::Backspace),
            1..=26 => {
                let ch = (b'a' + (first - 1)) as char;
                Ok(Key::Ctrl(ch))
            }
            _ => {
                let expected_len = if first < 0x80 {
                    1
                } else if first & 0xE0 == 0xC0 {
                    2
                } else if first & 0xF0 == 0xE0 {
                    3
                } else if first & 0xF8 == 0xF0 {
                    4
                } else {
                    return Ok(Key::None);
                };
                let mut utf = [0u8; 4];
                utf[0] = first;
                for i in 1..expected_len {
                    if let Some(b) = self.next_byte(10)? {
                        utf[i] = b;
                    } else {
                        return Ok(Key::None);
                    }
                }
                if let Ok(s) = std::str::from_utf8(&utf[..expected_len]) {
                    if let Some(c) = s.chars().next() {
                        return Ok(Key::Char(c));
                    }
                }
                Ok(Key::None)
            }
        }
    }
}

struct RawTermGuard {
    orig: Termios,
    raw: Termios,
    active: bool,
}

impl RawTermGuard {
    fn enter() -> io::Result<Self> {
        let mut orig = Termios {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: 0,
            c_line: 0,
            c_cc: [0; 32],
            c_ispeed: 0,
            c_ospeed: 0,
        };
        if unsafe { ioctl(0, TCGETS, &mut orig as *mut Termios) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let mut raw = orig;
        raw.c_lflag &= !(ICANON | ECHO | ISIG | IEXTEN);
        raw.c_iflag &= !(IXON | ICRNL);
        raw.c_oflag &= !OPOST;
        raw.c_cc[VMIN] = 1;
        raw.c_cc[VTIME] = 0;

        let mut guard = Self {
            orig,
            raw,
            active: false,
        };
        guard.resume()?;
        Ok(guard)
    }

    fn suspend(&mut self) {
        if self.active {
            let mut out = io::stdout();
            // Disable all mouse tracking modes (1006, 1003, 1002, 1000), restore cursor & screen
            let _ = out.write_all(b"\x1b[?1006l\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?25h\x1b[0m\x1b[?1049l");
            let _ = out.flush();
            unsafe {
                ioctl(0, TCSETS, &self.orig as *const Termios);
            }
            self.active = false;
        }
    }

    fn resume(&mut self) -> io::Result<()> {
        if !self.active {
            if unsafe { ioctl(0, TCSETS, &self.raw as *const Termios) } != 0 {
                return Err(io::Error::last_os_error());
            }
            let mut out = io::stdout();
            // Alt screen + normal click (1000) + any-event hover (1003) + SGR coords (1006)
            let _ = out.write_all(b"\x1b[?1049h\x1b[?1000h\x1b[?1003h\x1b[?1006h\x1b[2J\x1b[H");
            let _ = out.flush();
            self.active = true;
        }
        Ok(())
    }
}

impl Drop for RawTermGuard {
    fn drop(&mut self) {
        self.suspend();
    }
}

fn term_size() -> (usize, usize) {
    let mut ws = WinSize {
        ws_row: 24,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    if unsafe { ioctl(1, TIOCGWINSZ, &mut ws as *mut WinSize) } == 0
        && ws.ws_col >= 40
        && ws.ws_row >= 12
    {
        (ws.ws_col as usize, ws.ws_row as usize)
    } else {
        (100, 30)
    }
}

#[derive(Debug)]
enum Key {
    Char(char),
    Backspace,
    Delete,
    Enter,
    Tab,
    Esc,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    F2,
    F3,
    F4,
    F5,
    Ctrl(char),
    MouseScrollUp,
    MouseScrollDown,
    MouseLeft(usize, usize),  // 1-based (col, row)
    MouseRight(usize, usize), // 1-based (col, row)
    MouseMove(usize, usize),  // 1-based (col, row)
    None,
}

fn fg(c: (u8, u8, u8)) -> String {
    format!("\x1b[38;2;{};{};{}m", c.0, c.1, c.2)
}

fn bg(c: (u8, u8, u8)) -> String {
    format!("\x1b[48;2;{};{};{}m", c.0, c.1, c.2)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 1 {
        return "…".to_string();
    }
    let mut out = String::with_capacity(max_chars * 2);
    for ch in s.chars().take(max_chars - 1) {
        out.push(ch);
    }
    out.push('…');
    out
}

fn truncate_left_path(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 2 {
        return "…".to_string();
    }
    let skip = count - (max_chars - 1);
    let mut out = String::with_capacity(max_chars * 2);
    out.push('…');
    for ch in s.chars().skip(skip) {
        out.push(ch);
    }
    out
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    let mut i = 0;
    while i < bytes.len() {
        let b0 = bytes[i];
        let b1 = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
        let b2 = if i + 2 < bytes.len() { bytes[i + 2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if i + 1 < bytes.len() {
            out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if i + 2 < bytes.len() {
            out.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn percent_encode_file_uri(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

/// Non-blocking clipboard copy (text/plain) via OSC 52 + wl-copy / xclip.
fn copy_text_to_clipboard(text: &str) {
    let b64 = base64_encode(text.as_bytes());
    let _ = write!(io::stdout(), "\x1b]52;c;{}\x07", b64);
    let _ = io::stdout().flush();

    let owned = text.to_string();
    thread::spawn(move || {
        for (cmd, args) in [
            ("wl-copy", &[][..]),
            ("xclip", &["-selection", "clipboard"][..]),
            ("xsel", &["--clipboard", "--input"][..]),
        ] {
            if let Ok(mut child) = Command::new(cmd)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(owned.as_bytes());
                }
                break;
            }
        }
    });
}

/// Copies files in GNOME/GTK `x-special/gnome-copied-files` format so Ctrl+V in GNOME Files (Nautilus) pastes the real file!
fn copy_files_for_gui_manager(items: &[SearchHit], is_cut: bool) {
    let action = if is_cut { "cut" } else { "copy" };
    let mut payload = String::from(action);
    for h in items {
        payload.push('\n');
        payload.push_str(&percent_encode_file_uri(&h.path.to_string_lossy()));
    }

    thread::spawn(move || {
        for (cmd, args) in [
            ("wl-copy", &["-t", "x-special/gnome-copied-files"][..]),
            (
                "xclip",
                &["-selection", "clipboard", "-t", "x-special/gnome-copied-files"][..],
            ),
        ] {
            if let Ok(mut child) = Command::new(cmd)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(payload.as_bytes());
                }
                break;
            }
        }
    });
}

fn is_probably_text(path: &Path) -> bool {
    if let Ok(mut f) = File::open(path) {
        let mut buf = [0u8; 512];
        if let Ok(n) = f.read(&mut buf) {
            return !buf[..n].contains(&0);
        }
    }
    false
}

fn open_file_externally(hit: &SearchHit, guard: &mut RawTermGuard) -> (String, (u8, u8, u8)) {
    if hit.is_dir {
        let _ = Command::new("xdg-open")
            .arg(&hit.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        return (format!("✓ Opened folder: {}", hit.name), TN_GREEN);
    }

    if is_probably_text(&hit.path) {
        guard.suspend();
        let status = Command::new("bat")
            .arg("--paging=always")
            .arg(&hit.path)
            .status()
            .or_else(|_| Command::new("batcat").arg("--paging=always").arg(&hit.path).status())
            .or_else(|_| Command::new("less").arg("-R").arg(&hit.path).status());
        let _ = guard.resume();
        match status {
            Ok(_) => (format!("Viewed {}", hit.name), TN_CYAN),
            Err(e) => (format!("✗ Could not view file: {}", e), TN_RED),
        }
    } else {
        let _ = Command::new("xdg-open")
            .arg(&hit.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        (format!("✓ Opened with default app: {}", hit.name), TN_GREEN)
    }
}

fn preview_snippet(path: &Path, is_dir: bool) -> String {
    if is_dir {
        if let Ok(rd) = fs::read_dir(path) {
            let mut names: Vec<String> = rd
                .flatten()
                .take(8)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            return format!("Contents: {}", names.join(", "));
        }
        return "Directory (unreadable)".to_string();
    }
    if let Ok(mut f) = File::open(path) {
        let mut buf = [0u8; 256];
        if let Ok(n) = f.read(&mut buf) {
            let slice = &buf[..n];
            if slice.contains(&0) {
                return "Binary file".to_string();
            }
            if let Ok(text) = std::str::from_utf8(slice) {
                let one_line: String = text
                    .lines()
                    .take(2)
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect::<Vec<_>>()
                    .join("  ⏎  ");
                if !one_line.is_empty() {
                    return format!("Preview: {}", one_line);
                }
            }
        }
    }
    "Empty or unreadable file".to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Search,
    Browse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileAction {
    OpenView,
    OpenWithMenu,
    OpenParentFolder,
    CopyHere,
    StageCopy,
    StageCut,
    PasteStaged,
    SymlinkHere,
    CopyPath,
    CopyForGuiManager,
    ZipHere,
    TarGzHere,
    ExtractHere,
    CopyRename,
    MoveHere,
    Delete,
    ToggleInfo,
}

#[derive(Debug, Clone)]
enum MenuEntry {
    Separator,
    Item {
        key: char,
        icon: &'static str,
        label: String,
        shortcut: &'static str,
        action: FileAction,
        bold: bool,
        danger: bool,
    },
}

impl MenuEntry {
    fn is_selectable(&self) -> bool {
        matches!(self, MenuEntry::Item { .. })
    }
}

#[derive(Clone)]
struct StagedClipboard {
    items: Vec<SearchHit>,
    mode: TransferMode, // Copy or Move (Cut)
}

#[derive(Clone, Copy)]
struct MenuRect {
    left: usize,
    top: usize,
    width: usize,
}

enum BgJobResult {
    Reindexed(Result<(IndexStats, LoadedIndex), String>),
    Toast(String, (u8, u8, u8), bool), // (msg, color, clear_marked)
}

struct BgJob {
    label: String,
    started: Instant,
    rx: Receiver<BgJobResult>,
}

struct Toast {
    msg: String,
    color: (u8, u8, u8),
    created: Instant,
}

impl Toast {
    fn new(msg: String, color: (u8, u8, u8)) -> Self {
        Self {
            msg,
            color,
            created: Instant::now(),
        }
    }
}

enum Overlay {
    None,
    ContextMenu {
        items: Vec<SearchHit>,
        entries: Vec<MenuEntry>,
        cursor: usize,
        anchor: Option<(usize, usize)>,
        rect: MenuRect,
        opened_at: Instant,
    },
    OpenWithMenu {
        item: SearchHit,
        apps: Vec<OpenWithApp>,
        cursor: usize, // 0..apps.len() = app, apps.len() = separator, apps.len()+1 = custom command
        parent_rect: MenuRect,
        rect: MenuRect,
        opened_at: Instant,
    },
    ConfirmTransfer {
        items: Vec<SearchHit>,
        mode: TransferMode,
        has_conflict: bool,
    },
    ConfirmExtract {
        item: SearchHit,
    },
    ConfirmDelete {
        items: Vec<SearchHit>,
    },
    PromptInput {
        kind: InputPromptKind,
        items: Vec<SearchHit>,
        prompt_label: String,
        value: String,
    },
    Help,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputPromptKind {
    CopyRename,
    ZipName,
    TarGzName,
    CustomOpenWith,
}

fn compute_menu_rect(
    cols: usize,
    rows: usize,
    num_entries: usize,
    anchor: Option<(usize, usize)>,
) -> MenuRect {
    let width = cols.saturating_sub(4).min(42).max(34);
    let height = num_entries + 2;
    let (left, top) = if let Some((ax, ay)) = anchor {
        let l = if ax + width + 1 <= cols + 1 {
            ax.max(1)
        } else {
            cols.saturating_sub(width + 1).max(1)
        };
        let t = if ay + height + 1 <= rows {
            ay.max(2)
        } else {
            rows.saturating_sub(height + 1).max(2)
        };
        (l, t)
    } else {
        (
            cols.saturating_sub(width) / 2 + 1,
            rows.saturating_sub(height) / 2 + 1,
        )
    };
    MenuRect { left, top, width }
}

fn next_selectable(entries: &[MenuEntry], cur: usize, dir: i32) -> usize {
    if entries.is_empty() {
        return 0;
    }
    let len = entries.len() as i32;
    let mut i = cur as i32;
    for _ in 0..entries.len() {
        i = (i + dir).rem_euclid(len);
        if entries[i as usize].is_selectable() {
            return i as usize;
        }
    }
    cur
}

fn build_context_menu(
    items: Vec<SearchHit>,
    staged: &Option<StagedClipboard>,
    anchor: Option<(usize, usize)>,
    cols: usize,
    rows: usize,
) -> Overlay {
    let single = items.len() == 1;
    let first = &items[0];
    let mut entries = Vec::new();

    // Group 1: Open / Open with ▸ / Open Path (Windows 10 + Everything style)
    if single {
        entries.push(MenuEntry::Item {
            key: 'o',
            icon: "\u{f03cc}", // 󰏌
            label: "Open".to_string(),
            shortcut: "",
            action: FileAction::OpenView,
            bold: true,
            danger: false,
        });
        entries.push(MenuEntry::Item {
            key: 'w',
            icon: "\u{f03cc}", // 󰏌
            label: "Open with".to_string(),
            shortcut: "▸",
            action: FileAction::OpenWithMenu,
            bold: false,
            danger: false,
        });
        entries.push(MenuEntry::Item {
            key: 'p',
            icon: "\u{e5ff}", // 
            label: "Open Path".to_string(),
            shortcut: "",
            action: FileAction::OpenParentFolder,
            bold: false,
            danger: false,
        });
        entries.push(MenuEntry::Separator);
    }

    // Group 2: Clipboard & Bring-Here actions
    entries.push(MenuEntry::Item {
        key: 'c',
        icon: "\u{f0c5}", // 
        label: if single {
            "Copy Here (to cwd)".to_string()
        } else {
            format!("Copy {} Items Here", items.len())
        },
        shortcut: "c",
        action: FileAction::CopyHere,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 'C',
        icon: "\u{f0c5}", // 
        label: "Copy".to_string(),
        shortcut: "Ctrl+C",
        action: FileAction::StageCopy,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 'X',
        icon: "\u{f0c4}", // 
        label: "Cut".to_string(),
        shortcut: "Ctrl+X",
        action: FileAction::StageCut,
        bold: false,
        danger: false,
    });
    if staged.is_some() {
        entries.push(MenuEntry::Item {
            key: 'v',
            icon: "\u{f0ea}", // 
            label: "Paste Here".to_string(),
            shortcut: "Ctrl+V",
            action: FileAction::PasteStaged,
            bold: false,
            danger: false,
        });
    }
    entries.push(MenuEntry::Item {
        key: 'm',
        icon: "\u{f061}", // 
        label: "Move Here".to_string(),
        shortcut: "m",
        action: FileAction::MoveHere,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 'l',
        icon: "\u{f0c1}", // 
        label: "Create Shortcut".to_string(),
        shortcut: "Ctrl+L",
        action: FileAction::SymlinkHere,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 'y',
        icon: "\u{f0ea}", // 
        label: "Copy Full Path".to_string(),
        shortcut: "Ctrl+Y",
        action: FileAction::CopyPath,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 'g',
        icon: "\u{e5ff}", // 
        label: "Copy for Files (GUI)".to_string(),
        shortcut: "g",
        action: FileAction::CopyForGuiManager,
        bold: false,
        danger: false,
    });

    entries.push(MenuEntry::Separator);

    // Group 3: Send to / Archive
    entries.push(MenuEntry::Item {
        key: 'z',
        icon: "\u{f410}", // 
        label: "Send to Compressed (.zip)".to_string(),
        shortcut: "Ctrl+Z",
        action: FileAction::ZipHere,
        bold: false,
        danger: false,
    });
    entries.push(MenuEntry::Item {
        key: 't',
        icon: "\u{f410}", // 
        label: "Send to Archive (.tar.gz)".to_string(),
        shortcut: "t",
        action: FileAction::TarGzHere,
        bold: false,
        danger: false,
    });
    if single && is_archive_name(&first.name) {
        entries.push(MenuEntry::Item {
            key: 'x',
            icon: "\u{f410}", // 
            label: "Extract Here...".to_string(),
            shortcut: "x",
            action: FileAction::ExtractHere,
            bold: false,
            danger: false,
        });
    }

    entries.push(MenuEntry::Separator);

    // Group 4: Rename & Delete
    if single {
        entries.push(MenuEntry::Item {
            key: 'r',
            icon: "\u{f044}", // 
            label: "Copy & Rename".to_string(),
            shortcut: "F2",
            action: FileAction::CopyRename,
            bold: false,
            danger: false,
        });
    }
    entries.push(MenuEntry::Item {
        key: 'd',
        icon: "\u{f1f8}", // 
        label: "Delete".to_string(),
        shortcut: "Del",
        action: FileAction::Delete,
        bold: false,
        danger: true,
    });

    entries.push(MenuEntry::Separator);

    // Group 5: Properties (just like bottom of Windows 10 context menu!)
    entries.push(MenuEntry::Item {
        key: 'i',
        icon: "\u{f05a}", // 
        label: "Properties".to_string(),
        shortcut: "Tab",
        action: FileAction::ToggleInfo,
        bold: false,
        danger: false,
    });

    let rect = compute_menu_rect(cols, rows, entries.len(), anchor);
    let initial_cursor = entries.iter().position(|e| e.is_selectable()).unwrap_or(0);
    Overlay::ContextMenu {
        items,
        entries,
        cursor: initial_cursor,
        anchor,
        rect,
        opened_at: Instant::now(),
    }
}

fn compute_submenu_rect(cols: usize, rows: usize, num_rows: usize, parent: MenuRect) -> MenuRect {
    let width = cols.saturating_sub(4).min(36).max(28);
    let height = num_rows + 2;
    // Dock to the right of the parent context menu (like Windows 10), or flip left if out of space
    let left = if parent.left + parent.width + width + 1 <= cols + 1 {
        parent.left + parent.width
    } else if parent.left > width + 1 {
        parent.left.saturating_sub(width)
    } else {
        cols.saturating_sub(width + 1).max(1)
    };
    let top = if parent.top + 1 + height + 1 <= rows {
        parent.top + 1
    } else {
        rows.saturating_sub(height + 1).max(2)
    };
    MenuRect { left, top, width }
}

fn build_open_with_menu(
    item: SearchHit,
    parent_rect: MenuRect,
    cols: usize,
    rows: usize,
) -> Overlay {
    let apps = apps_for_hit(&item);
    // Rows inside submenu: apps.len() + 1 separator + 1 "Choose custom command..."
    let total_rows = apps.len() + 2;
    let rect = compute_submenu_rect(cols, rows, total_rows, parent_rect);
    Overlay::OpenWithMenu {
        item,
        apps,
        cursor: 0,
        parent_rect,
        rect,
        opened_at: Instant::now(),
    }
}

/// Smooth ease-out unfold row count for crisp 60fps Windows 10 menu reveal (~65ms).
fn animated_visible_rows(total: usize, opened_at: Instant) -> (usize, bool) {
    let dur_ms = 65.0_f64;
    let elapsed = opened_at.elapsed().as_secs_f64() * 1000.0;
    if elapsed >= dur_ms || total <= 2 {
        return (total, false);
    }
    let t = (elapsed / dur_ms).clamp(0.0, 1.0);
    // Cubic ease-out: fast start, silky finish
    let eased = 1.0 - (1.0 - t).powi(3);
    let vis = ((eased * total as f64).ceil() as usize).clamp(2, total);
    (vis, vis < total)
}

fn collect_target_items(
    hits: &[SearchHit],
    selected: usize,
    marked: &HashSet<PathBuf>,
) -> Vec<SearchHit> {
    if !marked.is_empty() {
        hits.iter()
            .filter(|h| marked.contains(&h.path))
            .cloned()
            .collect()
    } else {
        hits.get(selected).cloned().into_iter().collect()
    }
}

fn trigger_action(
    action: FileAction,
    items: Vec<SearchHit>,
    staged: &mut Option<StagedClipboard>,
    cwd: &Path,
    show_info: &mut bool,
    guard: &mut RawTermGuard,
    menu_ctx: Option<(MenuRect, usize, usize)>,
) -> (Overlay, Option<Toast>) {
    if matches!(action, FileAction::PasteStaged) {
        if let Some(st) = staged.clone() {
            let has_conflict = st
                .items
                .iter()
                .any(|h| fs::symlink_metadata(cwd.join(&h.name)).is_ok());
            return (
                Overlay::ConfirmTransfer {
                    items: st.items,
                    mode: st.mode,
                    has_conflict,
                },
                None,
            );
        }
        return (
            Overlay::None,
            Some(Toast::new(
                "Clipboard empty — select a file and press Ctrl+C (copy) or Ctrl+X (cut) first!"
                    .to_string(),
                TN_YELLOW,
            )),
        );
    }

    if items.is_empty() {
        return (Overlay::None, None);
    }

    match action {
        FileAction::OpenWithMenu => {
            let (parent_rect, cols, rows) = menu_ctx.unwrap_or_else(|| {
                let (c, r) = term_size();
                (
                    MenuRect {
                        left: c / 3,
                        top: r / 4,
                        width: 0,
                    },
                    c,
                    r,
                )
            });
            (
                build_open_with_menu(items[0].clone(), parent_rect, cols, rows),
                None,
            )
        }
        FileAction::StageCopy => {
            let plain_paths: String = items
                .iter()
                .map(|h| h.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            copy_text_to_clipboard(&plain_paths);
            let msg = if items.len() == 1 {
                format!(
                    "✓ Copied '{}' ({}) — Ctrl+V here copies file to cwd • terminal paste gives clean path",
                    items[0].name,
                    format_size_plain(items[0].size, items[0].is_dir)
                )
            } else {
                let tot: u64 = items.iter().map(|h| h.size).sum();
                format!(
                    "✓ Copied {} items ({}) — press Ctrl+V to copy into cwd",
                    items.len(),
                    format_size_plain(tot, false)
                )
            };
            *staged = Some(StagedClipboard {
                items,
                mode: TransferMode::Copy,
            });
            (Overlay::None, Some(Toast::new(msg, TN_GREEN)))
        }
        FileAction::CopyForGuiManager => {
            copy_files_for_gui_manager(&items, false);
            let msg = if items.len() == 1 {
                format!(
                    "✓ Copied '{}' for GNOME Files — press Ctrl+V inside any GUI folder!",
                    items[0].name
                )
            } else {
                format!(
                    "✓ Copied {} items for GNOME Files — press Ctrl+V inside any GUI folder!",
                    items.len()
                )
            };
            *staged = Some(StagedClipboard {
                items,
                mode: TransferMode::Copy,
            });
            (Overlay::None, Some(Toast::new(msg, TN_CYAN)))
        }
        FileAction::StageCut => {
            let plain_paths: String = items
                .iter()
                .map(|h| h.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            copy_text_to_clipboard(&plain_paths);
            let msg = if items.len() == 1 {
                format!(
                    "✂ Cut '{}' ({}) — press Ctrl+V to move into cwd",
                    items[0].name,
                    format_size_plain(items[0].size, items[0].is_dir)
                )
            } else {
                format!("✂ Cut {} items — press Ctrl+V to move into cwd", items.len())
            };
            *staged = Some(StagedClipboard {
                items,
                mode: TransferMode::Move,
            });
            (Overlay::None, Some(Toast::new(msg, TN_YELLOW)))
        }
        FileAction::PasteStaged => unreachable!(),
        FileAction::CopyHere => {
            let has_conflict = items
                .iter()
                .any(|h| fs::symlink_metadata(cwd.join(&h.name)).is_ok());
            (
                Overlay::ConfirmTransfer {
                    items,
                    mode: TransferMode::Copy,
                    has_conflict,
                },
                None,
            )
        }
        FileAction::MoveHere => {
            let has_conflict = items
                .iter()
                .any(|h| fs::symlink_metadata(cwd.join(&h.name)).is_ok());
            (
                Overlay::ConfirmTransfer {
                    items,
                    mode: TransferMode::Move,
                    has_conflict,
                },
                None,
            )
        }
        FileAction::SymlinkHere => {
            let has_conflict = items
                .iter()
                .any(|h| fs::symlink_metadata(cwd.join(&h.name)).is_ok());
            (
                Overlay::ConfirmTransfer {
                    items,
                    mode: TransferMode::Symlink,
                    has_conflict,
                },
                None,
            )
        }
        FileAction::CopyRename => {
            let default_name = items[0].name.clone();
            (
                Overlay::PromptInput {
                    kind: InputPromptKind::CopyRename,
                    items,
                    prompt_label: "Save copy in cwd as:".to_string(),
                    value: default_name,
                },
                None,
            )
        }
        FileAction::CopyPath => {
            let joined: String = items
                .iter()
                .map(|h| h.path.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("\n");
            copy_text_to_clipboard(&joined);
            let msg = if items.len() == 1 {
                format!("✓ Copied full path: {}", joined)
            } else {
                format!("✓ Copied {} full paths to clipboard", items.len())
            };
            (Overlay::None, Some(Toast::new(msg, TN_GREEN)))
        }
        FileAction::ZipHere => {
            let default_name = if items.len() == 1 {
                format!("{}.zip", items[0].name)
            } else {
                "bundle.zip".to_string()
            };
            (
                Overlay::PromptInput {
                    kind: InputPromptKind::ZipName,
                    items,
                    prompt_label: "Create ZIP in cwd as:".to_string(),
                    value: default_name,
                },
                None,
            )
        }
        FileAction::TarGzHere => {
            let default_name = if items.len() == 1 {
                format!("{}.tar.gz", items[0].name)
            } else {
                "bundle.tar.gz".to_string()
            };
            (
                Overlay::PromptInput {
                    kind: InputPromptKind::TarGzName,
                    items,
                    prompt_label: "Create tar.gz in cwd as:".to_string(),
                    value: default_name,
                },
                None,
            )
        }
        FileAction::ExtractHere => {
            if !is_archive_name(&items[0].name) {
                (
                    Overlay::None,
                    Some(Toast::new(
                        format!("'{}' is not an archive (.zip/.tar.gz/.7z/.gz)", items[0].name),
                        TN_YELLOW,
                    )),
                )
            } else {
                (
                    Overlay::ConfirmExtract {
                        item: items[0].clone(),
                    },
                    None,
                )
            }
        }
        FileAction::OpenView => {
            let (m, c) = open_file_externally(&items[0], guard);
            (Overlay::None, Some(Toast::new(m, c)))
        }
        FileAction::OpenParentFolder => {
            let parent = items[0]
                .path
                .parent()
                .unwrap_or_else(|| Path::new("/"));
            let _ = Command::new("xdg-open")
                .arg(parent)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();
            (
                Overlay::None,
                Some(Toast::new(
                    format!("✓ Opened folder: {}", parent.to_string_lossy()),
                    TN_GREEN,
                )),
            )
        }
        FileAction::ToggleInfo => {
            *show_info = !*show_info;
            (Overlay::None, None)
        }
        FileAction::Delete => (Overlay::ConfirmDelete { items }, None),
    }
}

fn spawn_bg_reindex() -> BgJob {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = build_index(&default_roots(), false)
            .map_err(|e| format!("Reindex failed: {}", e))
            .and_then(|stats| {
                load_index()
                    .map(|idx| (stats, idx))
                    .map_err(|e| format!("Reload failed: {}", e))
            });
        let _ = tx.send(BgJobResult::Reindexed(res));
    });
    BgJob {
        label: "Reindexing filesystem".to_string(),
        started: Instant::now(),
        rx,
    }
}

fn spawn_bg_zip(items: Vec<SearchHit>, cwd: PathBuf, name: String) -> BgJob {
    let label = format!("Zipping -> ./{}", name);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = match zip_items_to_cwd(&items, &cwd, &name) {
            Ok(zip_path) => {
                let sz = fs::metadata(&zip_path)
                    .map(|m| format_size_plain(m.len(), false))
                    .unwrap_or_default();
                let fname = zip_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(name);
                BgJobResult::Toast(format!("✓ Zipped -> ./{} ({})", fname, sz), TN_GREEN, true)
            }
            Err(e) => BgJobResult::Toast(format!("✗ {}", e), TN_RED, false),
        };
        let _ = tx.send(res);
    });
    BgJob {
        label,
        started: Instant::now(),
        rx,
    }
}

fn spawn_bg_targz(items: Vec<SearchHit>, cwd: PathBuf, name: String) -> BgJob {
    let label = format!("Archiving -> ./{}", name);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = match targz_items_to_cwd(&items, &cwd, &name) {
            Ok(tar_path) => {
                let sz = fs::metadata(&tar_path)
                    .map(|m| format_size_plain(m.len(), false))
                    .unwrap_or_default();
                let fname = tar_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or(name);
                BgJobResult::Toast(format!("✓ Archived -> ./{} ({})", fname, sz), TN_GREEN, true)
            }
            Err(e) => BgJobResult::Toast(format!("✗ {}", e), TN_RED, false),
        };
        let _ = tx.send(res);
    });
    BgJob {
        label,
        started: Instant::now(),
        rx,
    }
}

fn spawn_bg_extract(item: SearchHit, cwd: PathBuf) -> BgJob {
    let label = format!("Extracting {}", item.name);
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let res = match extract_to_cwd(&item, &cwd) {
            Ok(()) => {
                BgJobResult::Toast(format!("✓ Extracted '{}' into cwd", item.name), TN_GREEN, false)
            }
            Err(e) => BgJobResult::Toast(format!("✗ {}", e), TN_RED, false),
        };
        let _ = tx.send(res);
    });
    BgJob {
        label,
        started: Instant::now(),
        rx,
    }
}

pub fn run_tui(
    mut index: LoadedIndex,
    initial_query: String,
    initial_sort: SortBy,
    initial_kind: KindFilter,
    initial_hidden: bool,
    cwd: &Path,
) -> Result<(), String> {
    let mut guard =
        RawTermGuard::enter().map_err(|e| format!("Failed to enter TUI mode: {}", e))?;
    let mut input = TermInput::new();

    let mut focus = Focus::Search;
    let mut query = initial_query;
    let mut cursor_chars = query.chars().count();
    let mut sort = initial_sort;
    let mut reverse = false;
    let mut kind = initial_kind;
    let mut include_hidden = initial_hidden;
    let mut show_info = false;

    let mut hits: Vec<SearchHit> = Vec::new();
    let mut total_matches: usize = 0;
    let mut highlight_terms: Vec<String> = Vec::new();
    let mut effective_cs = false;
    let mut last_elapsed = Duration::from_millis(0);

    let mut selected: usize = 0;
    let mut scroll: usize = 0;
    let mut marked: HashSet<PathBuf> = HashSet::new();
    let mut staged: Option<StagedClipboard> = None;
    let mut status_msg: Option<Toast> = None;
    let mut bg_job: Option<BgJob> = None;
    let mut overlay = Overlay::None;
    let mut last_click: Option<(usize, Instant)> = None;

    let mut dirty_search = true;
    let mut need_redraw = true;
    let mut was_animating = false;

    loop {
        let (cols, rows) = term_size();

        // Poll active background job (Reindex / Zip / Tar.gz / Extract)
        if let Some(ref job) = bg_job {
            if let Ok(res) = job.rx.try_recv() {
                bg_job = None;
                match res {
                    BgJobResult::Reindexed(Ok((stats, new_idx))) => {
                        index = new_idx;
                        dirty_search = true;
                        status_msg = Some(Toast::new(
                            format!(
                                "✓ Reindexed {} entries in {:.2}s",
                                format_commas(stats.count),
                                stats.elapsed.as_secs_f64()
                            ),
                            TN_GREEN,
                        ));
                    }
                    BgJobResult::Reindexed(Err(e)) => {
                        status_msg = Some(Toast::new(format!("✗ {}", e), TN_RED));
                    }
                    BgJobResult::Toast(msg, col, clear_marked) => {
                        if clear_marked {
                            marked.clear();
                        }
                        status_msg = Some(Toast::new(msg, col));
                    }
                }
                need_redraw = true;
            }
        }

        if dirty_search {
            let t0 = Instant::now();
            let terms: Vec<String> = query.split_whitespace().map(|s| s.to_string()).collect();
            let opts = SearchOptions {
                terms,
                case_sensitive: None,
                kind,
                ext: None,
                root: None,
                limit: 300,
                sort,
                reverse,
                include_hidden,
                min_size: None,
                max_size: None,
                newer_than_secs: None,
            };
            let out = search_index(&index, &opts);
            last_elapsed = t0.elapsed();
            hits = out.hits;
            total_matches = out.total_matches;
            highlight_terms = out.highlight_terms;
            effective_cs = out.effective_case_sensitive;
            selected = 0;
            scroll = 0;
            dirty_search = false;
            need_redraw = true;
        }

        let info_lines = if show_info && !hits.is_empty() { 4 } else { 0 };
        let bar_overlay_lines = match overlay {
            Overlay::ConfirmTransfer { .. }
            | Overlay::ConfirmExtract { .. }
            | Overlay::ConfirmDelete { .. }
            | Overlay::PromptInput { .. } => 1,
            _ => {
                if bg_job.is_some() || status_msg.is_some() {
                    1
                } else {
                    0
                }
            }
        };
        let footer_lines = 2;
        let header_lines = 6; // Row 1: Title, Rows 2-4: Bordered Search Box, Row 5: Filters, Row 6: Columns
        let list_start_row = 7usize; // 1-based terminal row where results begin
        let list_height = rows
            .saturating_sub(header_lines + info_lines + bar_overlay_lines + footer_lines)
            .max(3);

        if !hits.is_empty() {
            if selected >= hits.len() {
                selected = hits.len() - 1;
            }
            if selected < scroll {
                scroll = selected;
            } else if selected >= scroll + list_height {
                scroll = selected + 1 - list_height;
            }
        } else {
            selected = 0;
            scroll = 0;
        }

        // Update menu rect if terminal resized
        match overlay {
            Overlay::ContextMenu {
                ref entries,
                anchor,
                ref mut rect,
                ..
            } => {
                *rect = compute_menu_rect(cols, rows, entries.len(), anchor);
            }
            Overlay::OpenWithMenu {
                ref apps,
                parent_rect,
                ref mut rect,
                ..
            } => {
                *rect = compute_submenu_rect(cols, rows, apps.len() + 2, parent_rect);
            }
            _ => {}
        }

        // Check if any smooth animation is actively ticking (60fps only while animating, 0% CPU when idle!)
        let mut animating = bg_job.is_some();
        if let Some(ref t) = status_msg {
            if t.created.elapsed() < Duration::from_millis(240) {
                animating = true;
            }
        }
        match &overlay {
            Overlay::ContextMenu {
                entries, opened_at, ..
            } => {
                if animated_visible_rows(entries.len(), *opened_at).1 {
                    animating = true;
                }
            }
            Overlay::OpenWithMenu {
                apps, opened_at, ..
            } => {
                if animated_visible_rows(apps.len() + 2, *opened_at).1 {
                    animating = true;
                }
            }
            _ => {}
        }
        if animating || was_animating {
            need_redraw = true;
        }
        was_animating = animating;

        if need_redraw {
            let mut frame = String::with_capacity(cols * rows * 4);
            let bg_bar = (26, 27, 38);
            let bg_sel = (40, 52, 87);
            let bg_sel_browse = (54, 74, 130);
            let bg_hdr = (31, 35, 53);
            let bg_popup = (22, 22, 30);

            frame.push_str("\x1b[?25l\x1b[H");

            // --- Row 1: Title bar with clickable [×] Quit ---
            let ms = last_elapsed.as_secs_f64() * 1000.0;
            let speed = if ms < 1.0 {
                format!("{:.2} ms", ms)
            } else {
                format!("{:.1} ms", ms)
            };
            let cwd_str = cwd.to_string_lossy();
            let quit_btn = " [×] ";
            let right_meta = format!(
                " {} entries • {} • cwd: {}",
                format_commas(index.header.count as usize),
                speed,
                truncate_left_path(&cwd_str, (cols / 3).max(14))
            );
            let left_title = " ⚡ where_? /tui";
            let pad1 = cols.saturating_sub(
                left_title.chars().count() + right_meta.chars().count() + quit_btn.chars().count(),
            );
            frame.push_str(&format!(
                "{}\x1b[1m{}{}{}{}{}{}{}\x1b[0m\x1b[K\r\n",
                bg(bg_hdr),
                fg(TN_CYAN),
                left_title,
                " ".repeat(pad1),
                fg(TN_DIM),
                right_meta,
                fg(TN_RED),
                quit_btn
            ));

            // --- Rows 2-4: Rounded Bordered Search Box ---
            let (border_col, mode_badge) = match focus {
                Focus::Search => (TN_PURPLE, " SEARCH "),
                Focus::Browse => (TN_DIM, " BROWSE (/ to search) "),
            };
            let match_pill = if total_matches > hits.len() {
                format!(" {}/{} ", hits.len(), format_commas(total_matches))
            } else {
                format!(" {} matches ", hits.len())
            };
            let inner_box_w = cols.saturating_sub(4).max(20); // outer 1-space margin + │ ... │ + 1-space margin

            // Row 2: Top border ╭─ SEARCH ──────────── 1 matches ─╮
            let top_dashes = inner_box_w
                .saturating_sub(mode_badge.chars().count() + match_pill.chars().count() + 2);
            frame.push_str(&format!(
                " {}╭─\x1b[1m{}{}\x1b[0m{}{}{}{}{}{}{}─╮\x1b[0m\x1b[K\r\n",
                fg(border_col),
                fg(if focus == Focus::Search { TN_CYAN } else { TN_GREEN }),
                mode_badge,
                fg(border_col),
                "─".repeat(top_dashes),
                fg(TN_GREEN),
                match_pill,
                fg(border_col),
                "",
                ""
            ));

            // Row 3: Search input inside │    query...  │
            let prompt_icon = "    ";
            let avail_query = inner_box_w.saturating_sub(prompt_icon.chars().count() + 2);
            let query_disp = if query.is_empty() && focus == Focus::Browse {
                "click here or press / to search...".to_string()
            } else if query.is_empty() {
                "type to search (try: ext:exe, size:>50mb, dm:7d)...".to_string()
            } else {
                truncate_chars(&query, avail_query)
            };
            let query_fg = if query.is_empty() { TN_DIM } else { TN_FG };
            let q_pad = inner_box_w
                .saturating_sub(prompt_icon.chars().count() + query_disp.chars().count());
            frame.push_str(&format!(
                " {}│{}{}{}\x1b[1m{}{}{}{}{}│\x1b[0m\x1b[K\r\n",
                fg(border_col),
                bg(bg_bar),
                fg(if focus == Focus::Search { TN_PURPLE } else { TN_DIM }),
                prompt_icon,
                fg(query_fg),
                query_disp,
                " ".repeat(q_pad),
                "\x1b[0m",
                fg(border_col)
            ));

            // Row 4: Bottom border ╰──────────────────────────────╯
            frame.push_str(&format!(
                " {}╰{}╯\x1b[0m\x1b[K\r\n",
                fg(border_col),
                "─".repeat(inner_box_w)
            ));

            // Cursor column inside Row 3: 1(space) + 1(│) + prompt_icon(5) + cursor_chars + 1(1-based)
            let search_cursor_col =
                (2 + prompt_icon.chars().count() + cursor_chars.min(avail_query) + 1).min(cols.saturating_sub(2));

            // --- Row 3: Clickable Filter / Sort / Clipboard Bar ---
            let dir_arrow = if reverse { "↑" } else { "↓" };
            let hidden_lbl = if include_hidden { "On" } else { "Off" };
            let mut extras = String::new();
            if !marked.is_empty() {
                extras.push_str(&format!("   ★ Marked: {}", marked.len()));
            }
            if let Some(ref st) = staged {
                let tag = if st.mode == TransferMode::Move { "✂ Cut" } else { "📋 Copied" };
                extras.push_str(&format!("   {}: {} (^V paste)", tag, st.items.len()));
            }
            let bar3_left = format!(
                "  [Sort: {} {}]  [Type: {}]  [Hidden: {}]  [↻ Reindex]{}",
                sort.label(),
                dir_arrow,
                kind.label(),
                hidden_lbl,
                extras
            );
            let bar3_hint = "Right-click any file for menu • ? Help ";
            let show_hint = cols > bar3_left.chars().count() + bar3_hint.chars().count() + 2;
            frame.push_str(&format!("{}{}", bg(bg_hdr), fg(TN_YELLOW)));
            frame.push_str(&truncate_chars(&bar3_left, cols));
            if show_hint {
                let p = cols - bar3_left.chars().count() - bar3_hint.chars().count();
                frame.push_str(&" ".repeat(p));
                frame.push_str(&fg(TN_DIM));
                frame.push_str(bar3_hint);
            }
            frame.push_str("\x1b[0m\x1b[K\r\n");

            // --- Row 4: Clickable Column Headers (like Voidtools Everything!) ---
            let sz_hdr = if sort == SortBy::Size {
                format!("SIZE {}", dir_arrow)
            } else {
                "SIZE".to_string()
            };
            let dt_hdr = if sort == SortBy::Date {
                format!("MODIFIED {}", dir_arrow)
            } else {
                "MODIFIED".to_string()
            };
            let nm_hdr = if sort == SortBy::Name {
                format!("FULL PATH {}", dir_arrow)
            } else {
                "FULL PATH".to_string()
            };
            let col_hdr = format!(
                "  {:<10}  {:>10}  {:<16}  {}",
                "PERMS", sz_hdr, dt_hdr, nm_hdr
            );
            frame.push_str(&format!(
                "\x1b[1m{}{}\x1b[0m\x1b[K\r\n",
                fg(TN_DIM),
                truncate_chars(&col_hdr, cols)
            ));

            // --- Rows 5..: Results List ---
            for row_idx in 0..list_height {
                let item_idx = scroll + row_idx;
                if let Some(hit) = hits.get(item_idx) {
                    let is_sel = item_idx == selected;
                    let is_marked = marked.contains(&hit.path);
                    let row_bg = if is_sel {
                        if focus == Focus::Browse {
                            bg(bg_sel_browse)
                        } else {
                            bg(bg_sel)
                        }
                    } else {
                        String::new()
                    };

                    let pointer = if is_sel && is_marked {
                        format!("{}{}★", row_bg, fg(TN_GREEN))
                    } else if is_sel {
                        let ptr_col = if focus == Focus::Browse {
                            TN_GREEN
                        } else {
                            TN_PURPLE
                        };
                        format!("{}{}▸", row_bg, fg(ptr_col))
                    } else if is_marked {
                        format!("{}★", fg(TN_GREEN))
                    } else {
                        " ".to_string()
                    };

                    let perms = format_perms(hit.mode, true);
                    let (sz_txt, sz_rgb, sz_bold) = format_size_mb_gb(hit.size, hit.is_dir);
                    let sz_pad = format!("{:>10}", sz_txt);
                    let sz_styled = if sz_bold {
                        format!("\x1b[1m{}{}", fg(sz_rgb), sz_pad)
                    } else {
                        format!("{}{}", fg(sz_rgb), sz_pad)
                    };
                    let date_str = format_date(hit.mtime);
                    let icon = icon_for(&hit.name, hit.is_dir, hit.is_symlink, hit.is_exec);

                    let path_budget = cols.saturating_sub(47).max(10);
                    let full_str = hit.path.to_string_lossy();
                    let cwd_badge = if is_in_dir(&hit.path, cwd) {
                        " [cwd]"
                    } else {
                        ""
                    };
                    let avail_for_path = path_budget.saturating_sub(cwd_badge.len());

                    let path_rendered = render_tui_path(
                        hit,
                        &full_str,
                        avail_for_path,
                        &highlight_terms,
                        effective_cs,
                        &row_bg,
                    );

                    let perms_with_bg = if is_sel {
                        perms.replace("\x1b[0m", &format!("\x1b[0m{}", row_bg))
                    } else {
                        perms
                    };

                    frame.push_str(&format!(
                        "{}{} {} {}  {}{}  {}{}  {}{} {}{}{}{}\x1b[0m\x1b[K\r\n",
                        row_bg,
                        pointer,
                        perms_with_bg,
                        row_bg,
                        sz_styled,
                        row_bg,
                        fg(TN_BLUE),
                        date_str,
                        fg(icon.rgb),
                        icon.icon,
                        path_rendered,
                        row_bg,
                        fg(TN_TEAL),
                        cwd_badge
                    ));
                } else if row_idx == 1 && hits.is_empty() {
                    let empty_msg = if query.is_empty() {
                        "    Start typing to search across your filesystem..."
                    } else {
                        "    No matches found. Click [Hidden] or [Reindex] above, or try fewer terms."
                    };
                    frame.push_str(&format!(
                        "{}{}\x1b[0m\x1b[K\r\n",
                        fg(TN_DIM),
                        truncate_chars(empty_msg, cols)
                    ));
                } else {
                    frame.push_str("\x1b[K\r\n");
                }
            }

            // --- Optional Details Drawer ---
            if info_lines > 0 {
                if let Some(hit) = hits.get(selected) {
                    frame.push_str(&format!(
                        "{}{}\x1b[0m\x1b[K\r\n",
                        fg(TN_DIM),
                        "─".repeat(cols)
                    ));
                    let l1 = format!("  Path: {}", hit.path.to_string_lossy());
                    let octal = format!("{:04o}", hit.mode & 0o7777);
                    let l2 = format!(
                        "  Size: {} ({} bytes)   Perms: {} ({})   Modified: {}   Index: {}",
                        format_size_plain(hit.size, hit.is_dir),
                        format_commas(hit.size as usize),
                        format_perms(hit.mode, false),
                        octal,
                        format_date(hit.mtime),
                        format_age(now_unix().saturating_sub(index.header.built_at))
                    );
                    let l3 = format!("  {}", preview_snippet(&hit.path, hit.is_dir));
                    frame.push_str(&format!(
                        "{}{}\x1b[0m\x1b[K\r\n",
                        fg(TN_CYAN),
                        truncate_chars(&l1, cols)
                    ));
                    frame.push_str(&format!(
                        "{}{}\x1b[0m\x1b[K\r\n",
                        fg(TN_FG),
                        truncate_chars(&l2, cols)
                    ));
                    frame.push_str(&format!(
                        "{}{}\x1b[0m\x1b[K\r\n",
                        fg(TN_DIM),
                        truncate_chars(&l3, cols)
                    ));
                }
            }

            // --- Bottom Bar Overlay (Confirm / Input / Toast) ---
            let mut prompt_cursor_pos: Option<(usize, usize)> = None;
            let prompt_bar_row = rows.saturating_sub(footer_lines);
            match &overlay {
                Overlay::ConfirmTransfer {
                    items,
                    mode,
                    has_conflict,
                } => {
                    let total_bytes: u64 = items.iter().map(|h| h.size).sum();
                    let desc = if items.len() == 1 {
                        format!(
                            "'{}' ({})",
                            items[0].name,
                            format_size_plain(items[0].size, items[0].is_dir)
                        )
                    } else {
                        format!(
                            "{} items ({})",
                            items.len(),
                            format_size_plain(total_bytes, false)
                        )
                    };
                    let bar_msg = if *has_conflict {
                        format!(
                            " ⚠ {} already exists in cwd! {} & OVERWRITE? [y/N] ",
                            desc,
                            mode.label()
                        )
                    } else {
                        format!(
                            " ➜ {} {} into cwd? [Y/n]  (l: symlink • m: move • Esc: cancel) ",
                            mode.label(),
                            desc
                        )
                    };
                    let accent = if *has_conflict { TN_RED } else { TN_ORANGE };
                    frame.push_str(&format!(
                        "{}\x1b[1m{}{}\x1b[0m\x1b[K\r\n",
                        bg(bg_hdr),
                        fg(accent),
                        truncate_chars(&bar_msg, cols)
                    ));
                }
                Overlay::ConfirmExtract { item } => {
                    let msg = format!(
                        " ➜ Extract '{}' ({}) into cwd? [Y/n] ",
                        item.name,
                        format_size_plain(item.size, false)
                    );
                    frame.push_str(&format!(
                        "{}\x1b[1m{}{}\x1b[0m\x1b[K\r\n",
                        bg(bg_hdr),
                        fg(TN_ORANGE),
                        truncate_chars(&msg, cols)
                    ));
                }
                Overlay::ConfirmDelete { items } => {
                    let total_bytes: u64 = items.iter().map(|h| h.size).sum();
                    let desc = if items.len() == 1 {
                        format!(
                            "'{}' ({})",
                            items[0].name,
                            format_size_plain(items[0].size, items[0].is_dir)
                        )
                    } else {
                        format!(
                            "{} items ({})",
                            items.len(),
                            format_size_plain(total_bytes, false)
                        )
                    };
                    let msg = format!(
                        " ⚠ PERMANENTLY DELETE {}? Press 'y' to confirm, any other key to cancel ",
                        desc
                    );
                    frame.push_str(&format!(
                        "{}\x1b[1m{}{}\x1b[0m\x1b[K\r\n",
                        bg(bg_hdr),
                        fg(TN_RED),
                        truncate_chars(&msg, cols)
                    ));
                }
                Overlay::PromptInput {
                    prompt_label,
                    value,
                    ..
                } => {
                    let prefix = format!(" ➜ {} ", prompt_label);
                    let avail = cols.saturating_sub(prefix.chars().count() + 18);
                    let shown_val = truncate_chars(value, avail);
                    let tail = "  [Enter / Esc]";
                    frame.push_str(&format!(
                        "{}\x1b[1m{}{}{}{}{}{}\x1b[0m\x1b[K\r\n",
                        bg(bg_hdr),
                        fg(TN_CYAN),
                        prefix,
                        fg(TN_FG),
                        shown_val,
                        fg(TN_DIM),
                        tail
                    ));
                    let c_col = (prefix.chars().count() + shown_val.chars().count() + 1).min(cols);
                    prompt_cursor_pos = Some((prompt_bar_row, c_col));
                }
                _ => {
                    if let Some(ref job) = bg_job {
                        // Smooth animated Braille spinner + sliding shimmer progress bar
                        const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
                        let ms = job.started.elapsed().as_millis() as usize;
                        let spin = FRAMES[(ms / 75) % FRAMES.len()];
                        let secs = job.started.elapsed().as_secs_f64();
                        let bar_w = 12usize;
                        let pos = (ms / 60) % (bar_w * 2);
                        let head = if pos < bar_w { pos } else { bar_w * 2 - 1 - pos };
                        let mut shimmer = String::with_capacity(bar_w * 3);
                        for i in 0..bar_w {
                            if i == head {
                                shimmer.push('━');
                            } else if i.abs_diff(head) == 1 {
                                shimmer.push('─');
                            } else {
                                shimmer.push('·');
                            }
                        }
                        let msg = format!(" {}  {}  [{}]  {:.1}s", spin, job.label, shimmer, secs);
                        frame.push_str(&format!(
                            "{}\x1b[1m{}{}\x1b[0m\x1b[K\r\n",
                            bg(bg_hdr),
                            fg(TN_CYAN),
                            truncate_chars(&msg, cols)
                        ));
                    } else if let Some(ref toast) = status_msg {
                        // Brief tactile highlight flash pulse for first 220ms
                        let pulse = toast.created.elapsed() < Duration::from_millis(220);
                        let t_bg = if pulse { bg(bg_sel) } else { bg(bg_hdr) };
                        frame.push_str(&format!(
                            "{}\x1b[1m{} {}\x1b[0m\x1b[K\r\n",
                            t_bg,
                            fg(toast.color),
                            truncate_chars(&toast.msg, cols.saturating_sub(1))
                        ));
                    }
                }
            }

            // --- Footer Keybindings ---
            let (foot1, foot2) = match focus {
                Focus::Search => (
                    " ^C:Copy  ^X:Cut  ^V:Paste->cwd  ^Y:Copy Path  ^Z:Zip  Right-Click/Enter:Menu  2x-Click:Open",
                    " ↑↓/Wheel:Navigate  Click Headers:Sort  Tab:Details  Esc:Browse Mode  F5:Reindex  ^Q:Quit",
                ),
                Focus::Browse => (
                    " ^C/c:Copy  ^X/m:Move  ^V:Paste->cwd  ^Y/y:Path  ^Z/z:Zip  x:Extract  F2/r:Rename  Del/d:Del  Space:Mark",
                    " Right-Click/Enter:Menu  2x-Click/o:Open  ^F or /:Search  Tab:Details  ?:Help  ^Q/q/Esc:Quit",
                ),
            };
            frame.push_str(&format!(
                "{}{}{}\x1b[0m\x1b[K\r\n",
                bg(bg_bar),
                fg(if focus == Focus::Browse { TN_GREEN } else { TN_CYAN }),
                truncate_chars(foot1, cols)
            ));
            frame.push_str(&format!(
                "{}{}{}\x1b[0m\x1b[K",
                bg(bg_bar),
                fg(TN_DIM),
                truncate_chars(foot2, cols)
            ));

            // --- Authentic Windows 10 Dark Mode Context Menu, Open With Submenu & Help ---
            match &overlay {
                Overlay::ContextMenu {
                    entries,
                    cursor,
                    rect,
                    opened_at,
                    ..
                } => {
                    let (vis_count, _) = animated_visible_rows(entries.len(), *opened_at);
                    render_win10_context_menu(
                        &mut frame,
                        &entries[..vis_count],
                        *cursor,
                        *rect,
                        cols,
                        rows,
                    );
                }
                Overlay::OpenWithMenu {
                    apps,
                    cursor,
                    rect,
                    opened_at,
                    ..
                } => {
                    let mut sub_entries: Vec<MenuEntry> = Vec::with_capacity(apps.len() + 2);
                    for (idx, app) in apps.iter().enumerate() {
                        let tag = if app.in_terminal { "term" } else { "" };
                        let key_ch = if idx < 9 {
                            (b'1' + idx as u8) as char
                        } else {
                            '\0'
                        };
                        sub_entries.push(MenuEntry::Item {
                            key: key_ch,
                            icon: app.icon,
                            label: app.name.clone(),
                            shortcut: tag,
                            action: FileAction::OpenView,
                            bold: idx == 0,
                            danger: false,
                        });
                    }
                    sub_entries.push(MenuEntry::Separator);
                    sub_entries.push(MenuEntry::Item {
                        key: 'c',
                        icon: "\u{f489}", // 
                        label: "Choose custom command...".to_string(),
                        shortcut: "",
                        action: FileAction::OpenView,
                        bold: false,
                        danger: false,
                    });
                    let (vis_count, _) = animated_visible_rows(sub_entries.len(), *opened_at);
                    render_win10_context_menu(
                        &mut frame,
                        &sub_entries[..vis_count],
                        *cursor,
                        *rect,
                        cols,
                        rows,
                    );
                }
                Overlay::Help => {
                    let help_lines = [
                        ("MOUSE & TOUCHPAD", TN_PURPLE),
                        ("  Right-click file       Open context menu at cursor", TN_GREEN),
                        ("  Click / Double-click   Select file  /  Open & View file", TN_FG),
                        ("  Scroll wheel / 2-fing  Scroll smoothly up & down", TN_FG),
                        ("  Click SIZE / MODIFIED  Sort column (click again to flip)", TN_FG),
                        ("KEYBOARD SHORTCUTS (work everywhere)", TN_PURPLE),
                        ("  Ctrl+C  /  Ctrl+X      Copy path & stage  /  Cut (Move)", TN_GREEN),
                        ("  Ctrl+V                 Paste copied/cut file(s) into cwd", TN_GREEN),
                        ("  Ctrl+Y                 Copy full path(s) to clipboard", TN_FG),
                        ("  Ctrl+Z  /  Ctrl+L      Zip into cwd  /  Symlink (0 MB)", TN_FG),
                        ("  Ctrl+F  /  Ctrl+Q      Focus Search  /  Quit immediately", TN_CYAN),
                        ("  F2 / F5 / Delete       Copy & Rename  /  Reindex  /  Delete", TN_FG),
                        ("  Esc                    Search -> Browse mode -> Quit", TN_FG),
                        ("INLINE OPERATORS:  ext:pdf  size:>50mb  dm:7d  in:/usr  !excl", TN_YELLOW),
                    ];
                    let box_w = cols.saturating_sub(4).min(66).max(46);
                    let box_h = help_lines.len() + 2;
                    let top_row = rows.saturating_sub(box_h) / 2 + 1;
                    let left_col = cols.saturating_sub(box_w) / 2 + 1;

                    let title = " where_? /tui — Quick Guide ";
                    let dashes = box_w.saturating_sub(title.chars().count() + 3);
                    frame.push_str(&format!(
                        "\x1b[{};{}H{}{}╭─\x1b[1m{}{}\x1b[0m{}{}{}╮\x1b[0m",
                        top_row,
                        left_col,
                        bg(bg_popup),
                        fg(TN_CYAN),
                        fg(TN_CYAN),
                        title,
                        bg(bg_popup),
                        fg(TN_CYAN),
                        "─".repeat(dashes)
                    ));
                    let inner_w = box_w.saturating_sub(2);
                    for (i, &(txt, col)) in help_lines.iter().enumerate() {
                        let r = top_row + 1 + i;
                        let clipped = truncate_chars(txt, inner_w);
                        let pad = inner_w.saturating_sub(clipped.chars().count());
                        frame.push_str(&format!(
                            "\x1b[{};{}H{}{}│{}{}{}{}{}│\x1b[0m",
                            r,
                            left_col,
                            bg(bg_popup),
                            fg(TN_CYAN),
                            fg(col),
                            clipped,
                            " ".repeat(pad),
                            bg(bg_popup),
                            fg(TN_CYAN)
                        ));
                    }
                    let bot_row = top_row + 1 + help_lines.len();
                    let hint = " Click or press any key to close ";
                    let bot_dashes = box_w.saturating_sub(hint.chars().count() + 2);
                    frame.push_str(&format!(
                        "\x1b[{};{}H{}{}╰{}{}{}{}╯\x1b[0m",
                        bot_row,
                        left_col,
                        bg(bg_popup),
                        fg(TN_CYAN),
                        "─".repeat(bot_dashes),
                        fg(TN_DIM),
                        hint,
                        fg(TN_CYAN)
                    ));
                }
                _ => {}
            }

            if let Some((r, c)) = prompt_cursor_pos {
                frame.push_str(&format!("\x1b[{};{}H\x1b[?25h", r, c));
            } else if matches!(overlay, Overlay::None) && focus == Focus::Search {
                frame.push_str(&format!("\x1b[3;{}H\x1b[?25h", search_cursor_col));
            }

            let mut stdout = io::stdout();
            let _ = stdout.write_all(frame.as_bytes());
            let _ = stdout.flush();
            need_redraw = false;
        }

        let read_timeout = if animating { 16 } else { -1 };
        let key = match input.read_key(read_timeout) {
            Ok(k) => k,
            Err(_) => break,
        };

        // Hover tracking for ContextMenu and OpenWithMenu (0% CPU when idle!)
        if let Key::MouseMove(mx, my) = key {
            match overlay {
                Overlay::ContextMenu {
                    ref entries,
                    ref mut cursor,
                    rect,
                    ..
                } => {
                    if mx >= rect.left
                        && mx < rect.left + rect.width
                        && my > rect.top
                        && my <= rect.top + entries.len()
                    {
                        let new_cur = my - rect.top - 1;
                        if entries[new_cur].is_selectable() && new_cur != *cursor {
                            *cursor = new_cur;
                            need_redraw = true;
                        }
                    }
                }
                Overlay::OpenWithMenu {
                    ref apps,
                    ref mut cursor,
                    rect,
                    ..
                } => {
                    let total = apps.len() + 2;
                    if mx >= rect.left
                        && mx < rect.left + rect.width
                        && my > rect.top
                        && my <= rect.top + total
                    {
                        let new_cur = my - rect.top - 1;
                        let is_sep = new_cur == apps.len();
                        if !is_sep && new_cur != *cursor {
                            *cursor = new_cur;
                            need_redraw = true;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }

        if matches!(key, Key::None) {
            continue;
        }
        need_redraw = true;

        // Ctrl+Q ALWAYS quits cleanly from anywhere (PC standard!)
        if matches!(key, Key::Ctrl('q')) {
            break;
        }

        // 1. Active modal / overlay handling
        if !matches!(overlay, Overlay::None) {
            let current_overlay = std::mem::replace(&mut overlay, Overlay::None);
            match current_overlay {
                Overlay::Help => {}
                Overlay::OpenWithMenu {
                    item,
                    apps,
                    mut cursor,
                    parent_rect,
                    rect,
                    opened_at,
                } => {
                    let total = apps.len() + 2;
                    let custom_idx = apps.len() + 1;
                    let launch_selected = |idx: usize,
                                           item: &SearchHit,
                                           apps: &[OpenWithApp],
                                           guard: &mut RawTermGuard|
                     -> (Overlay, Option<Toast>) {
                        if idx == apps.len() + 1 {
                            return (
                                Overlay::PromptInput {
                                    kind: InputPromptKind::CustomOpenWith,
                                    items: vec![item.clone()],
                                    prompt_label: format!("Open '{}' with command:", item.name),
                                    value: String::new(),
                                },
                                None,
                            );
                        }
                        if let Some(app) = apps.get(idx) {
                            if app.in_terminal {
                                guard.suspend();
                                let res = launch_app(app, &item.path);
                                let _ = guard.resume();
                                match res {
                                    Ok(m) => return (Overlay::None, Some(Toast::new(m, TN_CYAN))),
                                    Err(e) => return (Overlay::None, Some(Toast::new(e, TN_RED))),
                                }
                            } else {
                                match launch_app(app, &item.path) {
                                    Ok(m) => return (Overlay::None, Some(Toast::new(m, TN_GREEN))),
                                    Err(e) => return (Overlay::None, Some(Toast::new(e, TN_RED))),
                                }
                            }
                        }
                        (Overlay::None, None)
                    };

                    match key {
                        Key::Esc | Key::Left => {
                            // Step back to parent Context Menu cleanly
                            overlay = build_context_menu(
                                vec![item],
                                &staged,
                                Some((parent_rect.left, parent_rect.top)),
                                cols,
                                rows,
                            );
                        }
                        Key::Char('q') => {}
                        Key::Up | Key::Char('k') | Key::MouseScrollUp => {
                            cursor = if cursor == 0 {
                                custom_idx
                            } else if cursor == custom_idx {
                                apps.len().saturating_sub(1)
                            } else {
                                cursor - 1
                            };
                            overlay = Overlay::OpenWithMenu {
                                item,
                                apps,
                                cursor,
                                parent_rect,
                                rect,
                                opened_at,
                            };
                        }
                        Key::Down | Key::Char('j') | Key::MouseScrollDown => {
                            cursor = if cursor + 1 == apps.len() {
                                custom_idx
                            } else if cursor >= custom_idx {
                                0
                            } else {
                                cursor + 1
                            };
                            overlay = Overlay::OpenWithMenu {
                                item,
                                apps,
                                cursor,
                                parent_rect,
                                rect,
                                opened_at,
                            };
                        }
                        Key::Enter => {
                            let (next_ov, toast) = launch_selected(cursor, &item, &apps, &mut guard);
                            overlay = next_ov;
                            status_msg = toast;
                        }
                        Key::MouseLeft(mx, my) => {
                            if mx >= rect.left
                                && mx < rect.left + rect.width
                                && my > rect.top
                                && my <= rect.top + total
                            {
                                let idx = my - rect.top - 1;
                                if idx == apps.len() {
                                    // Separator clicked -> stay open
                                    overlay = Overlay::OpenWithMenu {
                                        item,
                                        apps,
                                        cursor,
                                        parent_rect,
                                        rect,
                                        opened_at,
                                    };
                                } else {
                                    let (next_ov, toast) =
                                        launch_selected(idx, &item, &apps, &mut guard);
                                    overlay = next_ov;
                                    status_msg = toast;
                                }
                            }
                        }
                        Key::Char('c') => {
                            let (next_ov, toast) =
                                launch_selected(custom_idx, &item, &apps, &mut guard);
                            overlay = next_ov;
                            status_msg = toast;
                        }
                        Key::Char(ch) if ch.is_ascii_digit() && ch != '0' => {
                            let idx = (ch as u8 - b'1') as usize;
                            if idx < apps.len() {
                                let (next_ov, toast) =
                                    launch_selected(idx, &item, &apps, &mut guard);
                                overlay = next_ov;
                                status_msg = toast;
                            } else {
                                overlay = Overlay::OpenWithMenu {
                                    item,
                                    apps,
                                    cursor,
                                    parent_rect,
                                    rect,
                                    opened_at,
                                };
                            }
                        }
                        _ => {
                            overlay = Overlay::OpenWithMenu {
                                item,
                                apps,
                                cursor,
                                parent_rect,
                                rect,
                                opened_at,
                            };
                        }
                    }
                }
                Overlay::ContextMenu {
                    items,
                    entries,
                    mut cursor,
                    anchor,
                    rect,
                    opened_at,
                } => match key {
                    Key::Esc | Key::Char('q') => {}
                    Key::MouseLeft(mx, my) => {
                        if mx >= rect.left
                            && mx < rect.left + rect.width
                            && my > rect.top
                            && my <= rect.top + entries.len()
                        {
                            let idx = my - rect.top - 1;
                            if let Some(MenuEntry::Item { action, .. }) = entries.get(idx) {
                                let (next_ov, toast) = trigger_action(
                                    *action,
                                    items,
                                    &mut staged,
                                    cwd,
                                    &mut show_info,
                                    &mut guard,
                                    Some((rect, cols, rows)),
                                );
                                overlay = next_ov;
                                status_msg = toast;
                            } else {
                                overlay = Overlay::ContextMenu {
                                    items,
                                    entries,
                                    cursor,
                                    anchor,
                                    rect,
                                    opened_at,
                                };
                            }
                        }
                    }
                    Key::MouseRight(mx, my) => {
                        if my >= list_start_row && my < list_start_row + list_height {
                            let target = scroll + (my - list_start_row);
                            if target < hits.len() {
                                selected = target;
                                focus = Focus::Browse;
                                let new_items = collect_target_items(&hits, selected, &marked);
                                if !new_items.is_empty() {
                                    overlay = build_context_menu(
                                        new_items,
                                        &staged,
                                        Some((mx, my)),
                                        cols,
                                        rows,
                                    );
                                }
                            }
                        }
                    }
                    Key::Up | Key::Char('k') | Key::MouseScrollUp => {
                        cursor = next_selectable(&entries, cursor, -1);
                        overlay = Overlay::ContextMenu {
                            items,
                            entries,
                            cursor,
                            anchor,
                            rect,
                            opened_at,
                        };
                    }
                    Key::Down | Key::Char('j') | Key::MouseScrollDown => {
                        cursor = next_selectable(&entries, cursor, 1);
                        overlay = Overlay::ContextMenu {
                            items,
                            entries,
                            cursor,
                            anchor,
                            rect,
                            opened_at,
                        };
                    }
                    Key::Right => {
                        if let Some(MenuEntry::Item {
                            action: FileAction::OpenWithMenu,
                            ..
                        }) = entries.get(cursor)
                        {
                            let (next_ov, toast) = trigger_action(
                                FileAction::OpenWithMenu,
                                items,
                                &mut staged,
                                cwd,
                                &mut show_info,
                                &mut guard,
                                Some((rect, cols, rows)),
                            );
                            overlay = next_ov;
                            status_msg = toast;
                        } else {
                            overlay = Overlay::ContextMenu {
                                items,
                                entries,
                                cursor,
                                anchor,
                                rect,
                                opened_at,
                            };
                        }
                    }
                    Key::Enter => {
                        if let Some(MenuEntry::Item { action, .. }) = entries.get(cursor) {
                            let (next_ov, toast) = trigger_action(
                                *action,
                                items,
                                &mut staged,
                                cwd,
                                &mut show_info,
                                &mut guard,
                                Some((rect, cols, rows)),
                            );
                            overlay = next_ov;
                            status_msg = toast;
                        }
                    }
                    Key::Ctrl('c') => {
                        let (next_ov, toast) = trigger_action(
                            FileAction::StageCopy,
                            items,
                            &mut staged,
                            cwd,
                            &mut show_info,
                            &mut guard,
                            None,
                        );
                        overlay = next_ov;
                        status_msg = toast;
                    }
                    Key::Ctrl('x') => {
                        let (next_ov, toast) = trigger_action(
                            FileAction::StageCut,
                            items,
                            &mut staged,
                            cwd,
                            &mut show_info,
                            &mut guard,
                            None,
                        );
                        overlay = next_ov;
                        status_msg = toast;
                    }
                    Key::Ctrl('v') => {
                        let (next_ov, toast) = trigger_action(
                            FileAction::PasteStaged,
                            items,
                            &mut staged,
                            cwd,
                            &mut show_info,
                            &mut guard,
                            None,
                        );
                        overlay = next_ov;
                        status_msg = toast;
                    }
                    Key::Ctrl('y') => {
                        let (next_ov, toast) = trigger_action(
                            FileAction::CopyPath,
                            items,
                            &mut staged,
                            cwd,
                            &mut show_info,
                            &mut guard,
                            None,
                        );
                        overlay = next_ov;
                        status_msg = toast;
                    }
                    Key::Char(ch) => {
                        let matched = entries.iter().find_map(|e| match e {
                            MenuEntry::Item { key, action, .. } if *key == ch => Some(*action),
                            _ => None,
                        });
                        if let Some(action) = matched {
                            let (next_ov, toast) = trigger_action(
                                action,
                                items,
                                &mut staged,
                                cwd,
                                &mut show_info,
                                &mut guard,
                                Some((rect, cols, rows)),
                            );
                            overlay = next_ov;
                            status_msg = toast;
                        } else {
                            overlay = Overlay::ContextMenu {
                                items,
                                entries,
                                cursor,
                                anchor,
                                rect,
                                opened_at,
                            };
                        }
                    }
                    _ => {
                        overlay = Overlay::ContextMenu {
                            items,
                            entries,
                            cursor,
                            anchor,
                            rect,
                            opened_at,
                        };
                    }
                },
                Overlay::ConfirmTransfer {
                    items,
                    mode,
                    has_conflict,
                } => match key {
                    Key::Enter if !has_conflict => {
                        let (m, c) = run_tui_batch(&items, cwd, mode, false);
                        status_msg = Some(Toast::new(m, c));
                        if mode == TransferMode::Move {
                            staged = None;
                        }
                        marked.clear();
                    }
                    Key::Char('y') | Key::Char('Y') => {
                        let (m, c) = run_tui_batch(&items, cwd, mode, true);
                        status_msg = Some(Toast::new(m, c));
                        if mode == TransferMode::Move {
                            staged = None;
                        }
                        marked.clear();
                    }
                    Key::Char('l') | Key::Char('L') => {
                        let (m, c) = run_tui_batch(&items, cwd, TransferMode::Symlink, has_conflict);
                        status_msg = Some(Toast::new(m, c));
                        marked.clear();
                    }
                    Key::Char('m') | Key::Char('M') => {
                        let (m, c) = run_tui_batch(&items, cwd, TransferMode::Move, has_conflict);
                        status_msg = Some(Toast::new(m, c));
                        staged = None;
                        marked.clear();
                    }
                    _ => {
                        status_msg = Some(Toast::new("Cancelled.".to_string(), TN_DIM));
                    }
                },
                Overlay::ConfirmExtract { item } => match key {
                    Key::Enter | Key::Char('y') | Key::Char('Y') => {
                        bg_job = Some(spawn_bg_extract(item, cwd.to_path_buf()));
                    }
                    _ => {
                        status_msg = Some(Toast::new("Extract cancelled.".to_string(), TN_DIM));
                    }
                },
                Overlay::ConfirmDelete { items } => match key {
                    Key::Char('y') | Key::Char('Y') => {
                        let mut deleted = 0usize;
                        let mut last_err = None;
                        let mut removed_paths = HashSet::new();
                        for it in &items {
                            match delete_path(it) {
                                Ok(()) => {
                                    deleted += 1;
                                    removed_paths.insert(it.path.clone());
                                }
                                Err(e) => last_err = Some(e.to_string()),
                            }
                        }
                        hits.retain(|h| !removed_paths.contains(&h.path));
                        marked.retain(|p| !removed_paths.contains(p));
                        if let Some(err) = last_err {
                            status_msg = Some(Toast::new(format!("✗ Delete error: {}", err), TN_RED));
                        } else if deleted == 1 {
                            status_msg = Some(Toast::new(
                                format!("✓ Deleted '{}'", items[0].name),
                                TN_YELLOW,
                            ));
                        } else {
                            status_msg = Some(Toast::new(
                                format!("✓ Deleted {} items", deleted),
                                TN_YELLOW,
                            ));
                        }
                    }
                    _ => {
                        status_msg = Some(Toast::new("Delete cancelled.".to_string(), TN_DIM));
                    }
                },
                Overlay::PromptInput {
                    kind,
                    items,
                    prompt_label,
                    mut value,
                } => match key {
                    Key::Esc => {
                        status_msg = Some(Toast::new("Cancelled.".to_string(), TN_DIM));
                    }
                    Key::Backspace => {
                        value.pop();
                        overlay = Overlay::PromptInput {
                            kind,
                            items,
                            prompt_label,
                            value,
                        };
                    }
                    Key::Ctrl('u') => {
                        value.clear();
                        overlay = Overlay::PromptInput {
                            kind,
                            items,
                            prompt_label,
                            value,
                        };
                    }
                    Key::Enter => {
                        let trimmed = value.trim();
                        if trimmed.is_empty() {
                            status_msg = Some(Toast::new("Cancelled (empty input).".to_string(), TN_DIM));
                        } else {
                            match kind {
                                InputPromptKind::CopyRename => {
                                    let dest = cwd.join(trimmed);
                                    match perform_transfer_silent(
                                        &items[0],
                                        &dest,
                                        TransferMode::Copy,
                                        true,
                                    ) {
                                        Ok(()) => {
                                            status_msg = Some(Toast::new(
                                                format!("✓ Copied as ./{}", trimmed),
                                                TN_GREEN,
                                            ));
                                        }
                                        Err(e) => {
                                            status_msg =
                                                Some(Toast::new(format!("✗ {}", e), TN_RED));
                                        }
                                    }
                                }
                                InputPromptKind::ZipName => {
                                    bg_job = Some(spawn_bg_zip(
                                        items,
                                        cwd.to_path_buf(),
                                        trimmed.to_string(),
                                    ));
                                }
                                InputPromptKind::TarGzName => {
                                    bg_job = Some(spawn_bg_targz(
                                        items,
                                        cwd.to_path_buf(),
                                        trimmed.to_string(),
                                    ));
                                }
                                InputPromptKind::CustomOpenWith => {
                                    let path = items[0].path.clone();
                                    let first_bin = trimmed.split_whitespace().next().unwrap_or("");
                                    let is_gui = matches!(
                                        first_bin,
                                        "code"
                                            | "firefox"
                                            | "brave-browser"
                                            | "google-chrome"
                                            | "vlc"
                                            | "mpv"
                                            | "gimp"
                                            | "evince"
                                            | "loupe"
                                            | "wireshark"
                                            | "nautilus"
                                            | "thunar"
                                            | "xdg-open"
                                            | "gnome-text-editor"
                                            | "mousepad"
                                            | "obsidian"
                                            | "subl"
                                    );
                                    if !is_gui {
                                        guard.suspend();
                                    }
                                    let (_, res) = launch_custom_command(trimmed, &path);
                                    if !is_gui {
                                        let _ = guard.resume();
                                    }
                                    match res {
                                        Ok(m) => {
                                            status_msg = Some(Toast::new(m, TN_GREEN));
                                        }
                                        Err(e) => {
                                            status_msg = Some(Toast::new(format!("✗ {}", e), TN_RED));
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Key::Char(ch) if !ch.is_control() => {
                        value.push(ch);
                        overlay = Overlay::PromptInput {
                            kind,
                            items,
                            prompt_label,
                            value,
                        };
                    }
                    _ => {
                        overlay = Overlay::PromptInput {
                            kind,
                            items,
                            prompt_label,
                            value,
                        };
                    }
                },
                Overlay::None => {}
            }
            continue;
        }

        status_msg = None;

        // 2. Global Mouse & PC Shortcuts (work in BOTH Search & Browse modes!)
        match key {
            Key::Up => {
                selected = selected.saturating_sub(1);
                continue;
            }
            Key::Down => {
                if !hits.is_empty() && selected + 1 < hits.len() {
                    selected += 1;
                }
                continue;
            }
            Key::PageUp => {
                selected = selected.saturating_sub(list_height.saturating_sub(2).max(1));
                continue;
            }
            Key::PageDown => {
                if !hits.is_empty() {
                    selected =
                        (selected + list_height.saturating_sub(2).max(1)).min(hits.len() - 1);
                }
                continue;
            }
            Key::MouseScrollUp => {
                selected = selected.saturating_sub(3);
                continue;
            }
            Key::MouseScrollDown => {
                if !hits.is_empty() {
                    selected = (selected + 3).min(hits.len() - 1);
                }
                continue;
            }
            Key::MouseRight(mx, my) => {
                // Right-click on any file row -> select it & pop up floating Context Menu at mouse cursor!
                if my >= list_start_row && my < list_start_row + list_height {
                    let target = scroll + (my - list_start_row);
                    if target < hits.len() {
                        selected = target;
                        focus = Focus::Browse;
                        let items = collect_target_items(&hits, selected, &marked);
                        if !items.is_empty() {
                            overlay =
                                build_context_menu(items, &staged, Some((mx, my)), cols, rows);
                        }
                    }
                }
                continue;
            }
            Key::MouseLeft(mx, my) => {
                // Row 1 right corner [×] Quit button
                if my == 1 && mx >= cols.saturating_sub(5) {
                    break;
                }
                // Rows 2-4 Bordered Search Box -> focus Search
                if (2..=4).contains(&my) {
                    focus = Focus::Search;
                    continue;
                }
                // Row 5 Clickable pills: [Sort] [Type] [Hidden] [Reindex]
                if my == 5 {
                    if mx <= 17 {
                        sort = sort.next();
                        dirty_search = true;
                    } else if mx <= 31 {
                        kind = kind.next();
                        dirty_search = true;
                    } else if mx <= 45 {
                        include_hidden = !include_hidden;
                        dirty_search = true;
                    } else if mx <= 58 {
                        if bg_job.is_none() {
                            bg_job = Some(spawn_bg_reindex());
                        }
                    } else if mx >= cols.saturating_sub(10) {
                        overlay = Overlay::Help;
                    }
                    continue;
                }
                // Row 6 Clickable column headers (like Voidtools Everything!)
                if my == 6 {
                    let clicked_sort = if mx >= 14 && mx <= 25 {
                        Some(SortBy::Size)
                    } else if mx >= 26 && mx <= 43 {
                        Some(SortBy::Date)
                    } else if mx >= 44 {
                        Some(SortBy::Name)
                    } else {
                        Some(SortBy::Score)
                    };
                    if let Some(s) = clicked_sort {
                        if sort == s {
                            reverse = !reverse;
                        } else {
                            sort = s;
                            reverse = false;
                        }
                        dirty_search = true;
                    }
                    continue;
                }
                // Rows 7.. File list: Single click selects, Double-click opens/views!
                if my >= list_start_row && my < list_start_row + list_height {
                    let target = scroll + (my - list_start_row);
                    if target < hits.len() {
                        let is_double = last_click
                            .map(|(prev, t)| prev == target && t.elapsed() < Duration::from_millis(420))
                            .unwrap_or(false);
                        selected = target;
                        focus = Focus::Browse;
                        if is_double {
                            last_click = None;
                            let item = hits[target].clone();
                            let (m, c) = open_file_externally(&item, &mut guard);
                            status_msg = Some(Toast::new(m, c));
                        } else {
                            last_click = Some((target, Instant::now()));
                        }
                    }
                }
                continue;
            }
            Key::Tab => {
                show_info = !show_info;
                continue;
            }
            Key::Enter => {
                let items = collect_target_items(&hits, selected, &marked);
                if !items.is_empty() {
                    overlay = build_context_menu(items, &staged, None, cols, rows);
                }
                continue;
            }
            // Familiar PC shortcuts!
            Key::Ctrl('c') => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::StageCopy,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('x') => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::StageCut,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('v') => {
                let (next_ov, toast) = trigger_action(
                    FileAction::PasteStaged,
                    Vec::new(),
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('y') => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::CopyPath,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('z') => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::ZipHere,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('l') => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::SymlinkHere,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            Key::Ctrl('f') => {
                focus = Focus::Search;
                continue;
            }
            Key::Ctrl('s') => {
                sort = sort.next();
                dirty_search = true;
                continue;
            }
            Key::Ctrl('o') => {
                reverse = !reverse;
                dirty_search = true;
                continue;
            }
            Key::Ctrl('d') | Key::F3 => {
                kind = kind.next();
                dirty_search = true;
                continue;
            }
            Key::F4 => {
                include_hidden = !include_hidden;
                dirty_search = true;
                continue;
            }
            Key::Ctrl('r') | Key::F5 => {
                if bg_job.is_none() {
                    bg_job = Some(spawn_bg_reindex());
                }
                continue;
            }
            Key::F2 => {
                let items = collect_target_items(&hits, selected, &marked);
                let (next_ov, toast) = trigger_action(
                    FileAction::CopyRename,
                    items,
                    &mut staged,
                    cwd,
                    &mut show_info,
                    &mut guard,
                    None,
                );
                overlay = next_ov;
                status_msg = toast;
                continue;
            }
            _ => {}
        }

        // 3. Focus-specific keys
        match focus {
            Focus::Search => match key {
                Key::Esc => {
                    if !hits.is_empty() {
                        focus = Focus::Browse;
                        status_msg = Some(Toast::new(
                            "Browse mode — Ctrl+C/X/V, right-click, or 1-key ops (/ search, w open-with, Esc/q quit)".to_string(),
                            TN_GREEN,
                        ));
                    } else {
                        break;
                    }
                }
                Key::Left => {
                    cursor_chars = cursor_chars.saturating_sub(1);
                }
                Key::Right => {
                    cursor_chars = (cursor_chars + 1).min(query.chars().count());
                }
                Key::Home => {
                    cursor_chars = 0;
                }
                Key::End => {
                    cursor_chars = query.chars().count();
                }
                Key::Backspace => {
                    if cursor_chars > 0 {
                        let byte_idx = char_to_byte_idx(&query, cursor_chars - 1);
                        let end_idx = char_to_byte_idx(&query, cursor_chars);
                        query.replace_range(byte_idx..end_idx, "");
                        cursor_chars -= 1;
                        dirty_search = true;
                    }
                }
                Key::Delete => {
                    let len = query.chars().count();
                    if cursor_chars < len {
                        let start_idx = char_to_byte_idx(&query, cursor_chars);
                        let end_idx = char_to_byte_idx(&query, cursor_chars + 1);
                        query.replace_range(start_idx..end_idx, "");
                        dirty_search = true;
                    }
                }
                Key::Ctrl('a') => {
                    include_hidden = !include_hidden;
                    dirty_search = true;
                }
                Key::Ctrl('u') => {
                    query.clear();
                    cursor_chars = 0;
                    dirty_search = true;
                }
                Key::Ctrl('w') => {
                    if cursor_chars > 0 {
                        let prefix: String = query.chars().take(cursor_chars).collect();
                        let trimmed = prefix.trim_end();
                        let new_len = match trimmed.rfind(char::is_whitespace) {
                            Some(pos) => prefix[..=pos].chars().count(),
                            None => 0,
                        };
                        let start_b = char_to_byte_idx(&query, new_len);
                        let end_b = char_to_byte_idx(&query, cursor_chars);
                        query.replace_range(start_b..end_b, "");
                        cursor_chars = new_len;
                        dirty_search = true;
                    }
                }
                Key::Char(ch) if !ch.is_control() => {
                    let byte_idx = char_to_byte_idx(&query, cursor_chars);
                    query.insert(byte_idx, ch);
                    cursor_chars += 1;
                    dirty_search = true;
                }
                _ => {}
            },
            Focus::Browse => match key {
                Key::Esc | Key::Char('q') => break,
                Key::Char('/') => {
                    focus = Focus::Search;
                }
                Key::Char('?') => {
                    overlay = Overlay::Help;
                }
                Key::Ctrl('a') => {
                    if marked.len() == hits.len() && !hits.is_empty() {
                        marked.clear();
                        status_msg = Some(Toast::new("Cleared selection.".to_string(), TN_DIM));
                    } else {
                        for h in &hits {
                            marked.insert(h.path.clone());
                        }
                        status_msg = Some(Toast::new(
                            format!("★ Selected all {} visible items", marked.len()),
                            TN_GREEN,
                        ));
                    }
                }
                Key::Delete => {
                    let items = collect_target_items(&hits, selected, &marked);
                    let (next_ov, toast) = trigger_action(
                        FileAction::Delete,
                        items,
                        &mut staged,
                        cwd,
                        &mut show_info,
                        &mut guard,
                        None,
                    );
                    overlay = next_ov;
                    status_msg = toast;
                }
                Key::Char('j') => {
                    if !hits.is_empty() && selected + 1 < hits.len() {
                        selected += 1;
                    }
                }
                Key::Char('k') => {
                    selected = selected.saturating_sub(1);
                }
                Key::Home => {
                    selected = 0;
                }
                Key::End => {
                    if !hits.is_empty() {
                        selected = hits.len() - 1;
                    }
                }
                Key::Char('g') => {
                    let items = collect_target_items(&hits, selected, &marked);
                    let (next_ov, toast) = trigger_action(
                        FileAction::CopyForGuiManager,
                        items,
                        &mut staged,
                        cwd,
                        &mut show_info,
                        &mut guard,
                        None,
                    );
                    overlay = next_ov;
                    status_msg = toast;
                }
                Key::Char(' ') => {
                    if let Some(hit) = hits.get(selected) {
                        if !marked.remove(&hit.path) {
                            marked.insert(hit.path.clone());
                        }
                        if selected + 1 < hits.len() {
                            selected += 1;
                        }
                    }
                }
                Key::Char('s') => {
                    sort = sort.next();
                    dirty_search = true;
                }
                Key::Char('S') => {
                    reverse = !reverse;
                    dirty_search = true;
                }
                Key::Char('f') => {
                    kind = kind.next();
                    dirty_search = true;
                }
                Key::Char('h') => {
                    include_hidden = !include_hidden;
                    dirty_search = true;
                }
                Key::Char('R') => {
                    if bg_job.is_none() {
                        bg_job = Some(spawn_bg_reindex());
                    }
                }
                Key::Char('i') => {
                    show_info = !show_info;
                }
                Key::Char(ch @ ('c' | 'r' | 'm' | 'l' | 'y' | 'z' | 't' | 'x' | 'o' | 'w' | 'p' | 'd')) => {
                    let action = match ch {
                        'c' => FileAction::CopyHere,
                        'r' => FileAction::CopyRename,
                        'm' => FileAction::MoveHere,
                        'l' => FileAction::SymlinkHere,
                        'y' => FileAction::CopyPath,
                        'z' => FileAction::ZipHere,
                        't' => FileAction::TarGzHere,
                        'x' => FileAction::ExtractHere,
                        'o' => FileAction::OpenView,
                        'w' => FileAction::OpenWithMenu,
                        'p' => FileAction::OpenParentFolder,
                        'd' => FileAction::Delete,
                        _ => unreachable!(),
                    };
                    let items = collect_target_items(&hits, selected, &marked);
                    let (next_ov, toast) = trigger_action(
                        action,
                        items,
                        &mut staged,
                        cwd,
                        &mut show_info,
                        &mut guard,
                        None,
                    );
                    overlay = next_ov;
                    status_msg = toast;
                }
                _ => {}
            },
        }
    }

    if !hits.is_empty() {
        let _ = save_results(&query, &hits.iter().take(50).cloned().collect::<Vec<_>>());
    }

    Ok(())
}

fn render_win10_context_menu(
    frame: &mut String,
    entries: &[MenuEntry],
    cursor: usize,
    rect: MenuRect,
    cols: usize,
    rows: usize,
) {
    let w10_bg = (43, 43, 43);        // #2b2b2b Win10 dark context menu surface
    let w10_hover = (65, 65, 65);     // #414141 Win10 hover highlight
    let w10_border = (118, 118, 118); // #767676 crisp 1px Win10 border
    let w10_div = (74, 74, 74);       // #4a4a4a horizontal separator
    let w10_fg = (242, 242, 242);     // #f2f2f2 crisp white text
    let w10_hint = (158, 158, 158);   // #9e9e9e muted right-aligned shortcut
    let w10_icon = (200, 200, 200);   // #c8c8c8 subtle icon
    let w10_shadow = (14, 14, 18);    // drop shadow

    let inner_w = rect.width.saturating_sub(2);
    let has_right_shadow = rect.left + rect.width <= cols;

    frame.push_str(&format!(
        "\x1b[{};{}H{}{}┌{}┐\x1b[0m",
        rect.top,
        rect.left,
        bg(w10_bg),
        fg(w10_border),
        "─".repeat(inner_w)
    ));

    for (i, entry) in entries.iter().enumerate() {
        let r = rect.top + 1 + i;
        let r_shadow = if has_right_shadow {
            format!("{} \x1b[0m", bg(w10_shadow))
        } else {
            String::new()
        };

        match entry {
            MenuEntry::Separator => {
                frame.push_str(&format!(
                    "\x1b[{};{}H{}{}│{}{}│\x1b[0m{}",
                    r,
                    rect.left,
                    bg(w10_bg),
                    fg(w10_border),
                    fg(w10_div),
                    "─".repeat(inner_w),
                    r_shadow
                ));
            }
            MenuEntry::Item {
                icon,
                label,
                shortcut,
                bold,
                danger,
                ..
            } => {
                let is_cur = i == cursor;
                let row_bg = if is_cur { bg(w10_hover) } else { bg(w10_bg) };
                let txt_col = if *danger && is_cur {
                    (255, 130, 145)
                } else {
                    w10_fg
                };
                let ico_col = if *danger {
                    (240, 120, 135)
                } else if is_cur {
                    w10_fg
                } else {
                    w10_icon
                };

                let right_part = if shortcut.is_empty() {
                    "  ".to_string()
                } else {
                    format!("{}  ", shortcut)
                };
                let icon_prefix_w = 5usize;
                let label_budget =
                    inner_w.saturating_sub(icon_prefix_w + right_part.chars().count());
                let clipped_lbl = truncate_chars(label, label_budget);
                let mid_pad = inner_w.saturating_sub(
                    icon_prefix_w + clipped_lbl.chars().count() + right_part.chars().count(),
                );

                frame.push_str(&format!(
                    "\x1b[{};{}H{}{}│{}{}  {}  {}{}{}{}{}{}{}{}{}{}│\x1b[0m{}",
                    r,
                    rect.left,
                    bg(w10_bg),
                    fg(w10_border),
                    row_bg,
                    fg(ico_col),
                    icon,
                    if *bold { "\x1b[1m" } else { "" },
                    fg(txt_col),
                    clipped_lbl,
                    "\x1b[0m",
                    row_bg,
                    " ".repeat(mid_pad),
                    fg(w10_hint),
                    right_part,
                    bg(w10_bg),
                    fg(w10_border),
                    r_shadow
                ));
            }
        }
    }

    let bot_row = rect.top + 1 + entries.len();
    let r_shadow = if has_right_shadow {
        format!("{} \x1b[0m", bg(w10_shadow))
    } else {
        String::new()
    };
    frame.push_str(&format!(
        "\x1b[{};{}H{}{}└{}┘\x1b[0m{}",
        bot_row,
        rect.left,
        bg(w10_bg),
        fg(w10_border),
        "─".repeat(inner_w),
        r_shadow
    ));

    if bot_row + 1 <= rows {
        let sh_left = rect.left + 1;
        let sh_w = rect.width.min(cols.saturating_sub(sh_left) + 1);
        frame.push_str(&format!(
            "\x1b[{};{}H{}{}\x1b[0m",
            bot_row + 1,
            sh_left,
            bg(w10_shadow),
            " ".repeat(sh_w)
        ));
    }
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or_else(|| s.len())
}

fn run_tui_batch(
    items: &[SearchHit],
    cwd: &Path,
    mode: TransferMode,
    overwrite: bool,
) -> (String, (u8, u8, u8)) {
    let mut ok_count = 0usize;
    let mut last_err = None;
    for h in items {
        let dest = cwd.join(&h.name);
        match perform_transfer_silent(h, &dest, mode, overwrite) {
            Ok(()) => ok_count += 1,
            Err(e) => last_err = Some(e.to_string()),
        }
    }
    if let Some(err) = last_err {
        if ok_count == 0 {
            (format!("✗ {}", err), TN_RED)
        } else {
            (
                format!(
                    "⚠ {} {} ({} failed: {})",
                    mode.past_tense(),
                    ok_count,
                    items.len() - ok_count,
                    err
                ),
                TN_YELLOW,
            )
        }
    } else if items.len() == 1 {
        (format!("✓ {} ./{}", mode.past_tense(), items[0].name), TN_GREEN)
    } else {
        (
            format!("✓ {} {} items into cwd", mode.past_tense(), ok_count),
            TN_GREEN,
        )
    }
}

fn render_tui_path(
    hit: &SearchHit,
    full_str: &str,
    max_chars: usize,
    terms: &[String],
    case_sensitive: bool,
    row_bg: &str,
) -> String {
    let total_chars = full_str.chars().count();
    let name_chars = hit.name.chars().count();

    let name_base = if hit.is_dir {
        TN_BLUE
    } else if hit.is_symlink {
        TN_CYAN
    } else if hit.is_exec {
        TN_GREEN
    } else {
        TN_FG
    };

    if total_chars <= max_chars {
        let dir_prefix = if hit.dir == "/" {
            "/".to_string()
        } else {
            format!("{}/", hit.dir)
        };
        let highlighted =
            highlight_name_tui(&hit.name, name_base, hit.is_dir, terms, case_sensitive, row_bg);
        format!("{}{}{}{}", row_bg, fg(TN_DIM), dir_prefix, highlighted)
    } else if name_chars + 2 >= max_chars {
        let short_name = truncate_chars(&hit.name, max_chars);
        format!("{}{}{}", row_bg, fg(name_base), short_name)
    } else {
        let dir_budget = max_chars.saturating_sub(name_chars);
        let dir_prefix = if hit.dir == "/" {
            "/".to_string()
        } else {
            format!("{}/", hit.dir)
        };
        let short_dir = truncate_left_path(&dir_prefix, dir_budget);
        let highlighted =
            highlight_name_tui(&hit.name, name_base, hit.is_dir, terms, case_sensitive, row_bg);
        format!("{}{}{}{}", row_bg, fg(TN_DIM), short_dir, highlighted)
    }
}

fn highlight_name_tui(
    name: &str,
    base_rgb: (u8, u8, u8),
    is_dir: bool,
    terms: &[String],
    case_sensitive: bool,
    row_bg: &str,
) -> String {
    let spans = find_highlight_ranges(name, terms, case_sensitive);
    let base = if is_dir {
        format!("{}\x1b[1m{}", row_bg, fg(base_rgb))
    } else {
        format!("{}{}", row_bg, fg(base_rgb))
    };
    if spans.is_empty() {
        return format!("{}{}", base, name);
    }
    let mut out = String::with_capacity(name.len() + 64);
    let mut cursor = 0usize;
    for (s, e) in spans {
        if s > cursor && name.is_char_boundary(cursor) && name.is_char_boundary(s) {
            out.push_str(&base);
            out.push_str(&name[cursor..s]);
        }
        if name.is_char_boundary(s) && name.is_char_boundary(e) {
            out.push_str(&format!(
                "{}\x1b[1;4m{}{}\x1b[0m{}",
                row_bg,
                fg(TN_PURPLE),
                &name[s..e],
                row_bg
            ));
            cursor = e;
        }
    }
    if cursor < name.len() && name.is_char_boundary(cursor) {
        out.push_str(&base);
        out.push_str(&name[cursor..]);
    }
    out
}
