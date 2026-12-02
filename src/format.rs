use crate::icons::{
    icon_for, TN_BLUE, TN_CYAN, TN_DIM, TN_FG, TN_GREEN, TN_ORANGE, TN_PURPLE, TN_RED, TN_TEAL,
    TN_YELLOW,
};
use crate::index::format_commas;
use crate::search::{find_highlight_ranges, is_in_dir, SearchHit};
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    tm_gmtoff: i64,
    tm_zone: *const i8,
}

#[repr(C)]
struct WinSize {
    ws_row: u16,
    ws_col: u16,
    ws_xpixel: u16,
    ws_ypixel: u16,
}

extern "C" {
    fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    fn isatty(fd: i32) -> i32;
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

pub fn stdout_is_tty() -> bool {
    unsafe { isatty(1) != 0 }
}

pub fn stdin_is_tty() -> bool {
    unsafe { isatty(0) != 0 }
}

pub fn term_width() -> usize {
    let mut ws = WinSize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // TIOCGWINSZ on Linux x86_64 = 0x5413
    let ret = unsafe { ioctl(1, 0x5413, &mut ws as *mut WinSize) };
    if ret == 0 && ws.ws_col >= 60 {
        ws.ws_col as usize
    } else {
        120
    }
}

pub fn rgb(c: (u8, u8, u8), text: &str, color: bool) -> String {
    if !color {
        return text.to_string();
    }
    format!("\x1b[38;2;{};{};{}m{}\x1b[0m", c.0, c.1, c.2, text)
}

pub fn rgb_bold(c: (u8, u8, u8), text: &str, color: bool) -> String {
    if !color {
        return text.to_string();
    }
    format!("\x1b[1;38;2;{};{};{}m{}\x1b[0m", c.0, c.1, c.2, text)
}

pub fn format_date(ts: i64) -> String {
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 1,
        tm_mon: 0,
        tm_year: 70,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    let ptr = unsafe { localtime_r(&ts as *const i64, &mut tm as *mut Tm) };
    if ptr.is_null() {
        return "---- -- -- --:--".to_string();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    )
}

/// Format file size strictly in MB or GB (never KB or B).
pub fn format_size_mb_gb(bytes: u64, is_dir: bool) -> (String, (u8, u8, u8), bool) {
    if is_dir {
        return ("-".to_string(), TN_DIM, false);
    }
    if bytes == 0 {
        return ("0.00 MB".to_string(), TN_DIM, false);
    }
    let b = bytes as f64;
    if b >= GIB {
        let gb = b / GIB;
        let s = if gb >= 100.0 {
            format!("{:.1} GB", gb)
        } else {
            format!("{:.2} GB", gb)
        };
        (s, TN_RED, true)
    } else {
        let mb = b / MIB;
        if mb < 0.01 {
            ("<0.01 MB".to_string(), TN_TEAL, false)
        } else if mb >= 100.0 {
            (format!("{:.2} MB", mb), TN_YELLOW, true)
        } else {
            (format!("{:.2} MB", mb), TN_GREEN, false)
        }
    }
}

/// Plain string version of MB/GB size for prompts & cards.
pub fn format_size_plain(bytes: u64, is_dir: bool) -> String {
    format_size_mb_gb(bytes, is_dir).0
}

pub fn format_perms(mode: u32, color: bool) -> String {
    let ft = mode & 0o170000;
    let file_char = match ft {
        0o040000 => 'd',
        0o120000 => 'l',
        0o020000 => 'c',
        0o060000 => 'b',
        0o010000 => 'p',
        0o140000 => 's',
        _ => '.',
    };

    let bits = [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ];

    let mut chars = [
        file_char, '-', '-', '-', '-', '-', '-', '-', '-', '-',
    ];
    for (i, &(mask, ch)) in bits.iter().enumerate() {
        if mode & mask != 0 {
            chars[i + 1] = ch;
        }
    }
    // Special bits (setuid, setgid, sticky)
    if mode & 0o4000 != 0 {
        chars[3] = if chars[3] == 'x' { 's' } else { 'S' };
    }
    if mode & 0o2000 != 0 {
        chars[6] = if chars[6] == 'x' { 's' } else { 'S' };
    }
    if mode & 0o1000 != 0 {
        chars[9] = if chars[9] == 'x' { 't' } else { 'T' };
    }

    if !color {
        return chars.iter().collect();
    }

    let mut out = String::with_capacity(160);
    for (idx, &ch) in chars.iter().enumerate() {
        let c = if idx == 0 {
            match ch {
                'd' => TN_BLUE,
                'l' => TN_CYAN,
                '.' => TN_DIM,
                _ => TN_YELLOW,
            }
        } else {
            match ch {
                'r' => TN_YELLOW,
                'w' => TN_RED,
                'x' => TN_GREEN,
                's' | 'S' | 't' | 'T' => TN_PURPLE,
                _ => TN_DIM,
            }
        };
        out.push_str(&format!("\x1b[38;2;{};{};{}m{}", c.0, c.1, c.2, ch));
    }
    out.push_str("\x1b[0m");
    out
}

#[allow(dead_code)]
pub fn shorten_home(dir: &str, home: &str) -> String {
    if !home.is_empty() {
        if dir == home {
            return "~".to_string();
        }
        if let Some(rest) = dir.strip_prefix(home) {
            if rest.starts_with('/') {
                return format!("~{}", rest);
            }
        }
    }
    dir.to_string()
}

fn highlight_name(
    name: &str,
    base_rgb: (u8, u8, u8),
    is_dir: bool,
    terms: &[String],
    case_sensitive: bool,
    color: bool,
) -> String {
    if !color {
        return name.to_string();
    }
    let spans = find_highlight_ranges(name, terms, case_sensitive);
    let base_prefix = if is_dir {
        format!("\x1b[1;38;2;{};{};{}m", base_rgb.0, base_rgb.1, base_rgb.2)
    } else {
        format!("\x1b[38;2;{};{};{}m", base_rgb.0, base_rgb.1, base_rgb.2)
    };

    if spans.is_empty() {
        return format!("{}{}\x1b[0m", base_prefix, name);
    }

    let mut out = String::with_capacity(name.len() + 64);
    let mut cursor = 0usize;
    for (s, e) in spans {
        if s > cursor && name.is_char_boundary(cursor) && name.is_char_boundary(s) {
            out.push_str(&base_prefix);
            out.push_str(&name[cursor..s]);
        }
        if name.is_char_boundary(s) && name.is_char_boundary(e) {
            // Bright Tokyo Night purple/magenta underline highlight for matched text
            out.push_str(&format!(
                "\x1b[1;4;38;2;{};{};{}m{}\x1b[0m",
                TN_PURPLE.0, TN_PURPLE.1, TN_PURPLE.2, &name[s..e]
            ));
            cursor = e;
        }
    }
    if cursor < name.len() && name.is_char_boundary(cursor) {
        out.push_str(&base_prefix);
        out.push_str(&name[cursor..]);
    }
    out.push_str("\x1b[0m");
    out
}

pub fn format_age(age_secs: i64) -> String {
    if age_secs < 5 {
        "just now".to_string()
    } else if age_secs < 60 {
        format!("{}s ago", age_secs)
    } else if age_secs < 3600 {
        format!("{}m ago", age_secs / 60)
    } else if age_secs < 86400 {
        format!("{}h ago", age_secs / 3600)
    } else {
        format!("{}d ago", age_secs / 86400)
    }
}

pub fn format_full_path_styled(
    hit: &SearchHit,
    terms: &[String],
    case_sensitive: bool,
    color: bool,
) -> String {
    let icon = icon_for(&hit.name, hit.is_dir, hit.is_symlink, hit.is_exec);
    let icon_styled = rgb(icon.rgb, icon.icon, color);

    let name_base_rgb = if hit.is_dir {
        TN_BLUE
    } else if hit.is_symlink {
        TN_CYAN
    } else if hit.is_exec {
        TN_GREEN
    } else {
        TN_FG
    };
    let name_styled = highlight_name(
        &hit.name,
        name_base_rgb,
        hit.is_dir,
        terms,
        case_sensitive,
        color,
    );

    let dir_prefix = if hit.dir == "/" {
        "/".to_string()
    } else {
        format!("{}/", hit.dir)
    };
    let dir_styled = rgb(TN_DIM, &dir_prefix, color);

    // Full copy-pasteable path with dimmed dir and bright highlighted filename!
    format!("{} {}{}", icon_styled, dir_styled, name_styled)
}

pub fn print_results_rows(
    hits: &[SearchHit],
    terms: &[String],
    case_sensitive: bool,
    cwd: &Path,
    color: bool,
) -> usize {
    let idx_width = hits.len().to_string().len().max(2);
    let width = term_width();

    // Header
    let hdr_idx = format!("{:>w$}", "#", w = idx_width);
    let hdr_line = format!(
        " {}  {:<10}  {:>10}  {:<16}  {}",
        hdr_idx, "PERMS", "SIZE", "MODIFIED", "PATH"
    );
    println!("{}", rgb_bold(TN_DIM, &hdr_line, color));
    let rule_len = width.min(108);
    println!("{}", rgb(TN_DIM, &"─".repeat(rule_len), color));

    let animate = color && stdout_is_tty() && hits.len() > 1;
    let per_row_delay = if animate {
        // Total cascade capped at ~65ms so it feels crisp & buttery, never slow
        let ms = (65 / hits.len().max(1)).clamp(2, 9) as u64;
        Duration::from_millis(ms)
    } else {
        Duration::from_millis(0)
    };

    for (i, hit) in hits.iter().enumerate() {
        let num = i + 1;
        let idx_str = format!("{:>w$}", num, w = idx_width);
        let idx_styled = rgb_bold(TN_CYAN, &idx_str, color);

        let perms_styled = format_perms(hit.mode, color);

        let (size_txt, size_rgb, size_bold) = format_size_mb_gb(hit.size, hit.is_dir);
        let size_padded = format!("{:>10}", size_txt);
        let size_styled = if size_bold {
            rgb_bold(size_rgb, &size_padded, color)
        } else {
            rgb(size_rgb, &size_padded, color)
        };

        let date_str = format_date(hit.mtime);
        let date_styled = rgb(TN_BLUE, &date_str, color);

        let full_path_styled = format_full_path_styled(hit, terms, case_sensitive, color);

        let mut extra = String::new();
        if let Some(ref target) = hit.symlink_target {
            extra.push_str(&format!(
                " {} {}",
                rgb(TN_DIM, "→", color),
                rgb(TN_CYAN, target, color)
            ));
        }
        if is_in_dir(&hit.path, cwd) {
            extra.push_str(&format!(" {}", rgb(TN_TEAL, "[cwd]", color)));
        }

        println!(
            " {}  {}  {}  {}  {}{}",
            idx_styled,
            perms_styled,
            size_styled,
            date_styled,
            full_path_styled,
            extra
        );
        if animate {
            let _ = io::stdout().flush();
            thread::sleep(per_row_delay);
        }
    }

    println!("{}", rgb(TN_DIM, &"─".repeat(rule_len), color));
    rule_len
}

pub fn print_results_table(
    hits: &[SearchHit],
    total_matches: usize,
    terms: &[String],
    case_sensitive: bool,
    elapsed: Duration,
    indexed_count: usize,
    index_age_secs: i64,
    cwd: &Path,
    show_here_hint: bool,
    color: bool,
) {
    let _ = print_results_rows(hits, terms, case_sensitive, cwd, color);

    let ms = elapsed.as_secs_f64() * 1000.0;
    let shown_note = if total_matches > hits.len() {
        format!(
            "showing {} of {} matches",
            hits.len(),
            format_commas(total_matches)
        )
    } else if hits.len() == 1 {
        "1 match".to_string()
    } else {
        format!("{} matches", hits.len())
    };

    let speed_str = if ms < 1.0 {
        format!("{:.2} ms", ms)
    } else {
        format!("{:.1} ms", ms)
    };

    println!(
        " {} {} {} {} {}",
        rgb_bold(TN_YELLOW, "⚡", color),
        rgb_bold(TN_FG, &shown_note, color),
        rgb(TN_DIM, "in", color),
        rgb_bold(TN_GREEN, &speed_str, color),
        rgb(
            TN_DIM,
            &format!(
                "(indexed {} entries • {})",
                format_commas(indexed_count),
                format_age(index_age_secs)
            ),
            color
        )
    );

    if show_here_hint && !hits.is_empty() {
        let hint = if hits.len() == 1 {
            "Bring it here: 'where here'  •  Open live TUI: 'where /tui'"
        } else {
            "Bring here: 'where here <num|path>' (e.g. 'where here 1')  •  Live TUI: 'where /tui'"
        };
        println!(
            " {} {}",
            rgb(TN_PURPLE, "➜", color),
            rgb(TN_DIM, hint, color)
        );
    }
}

pub fn print_item_card(hit: &SearchHit, dest: &Path, mode_label: &str, color: bool) {
    let icon = icon_for(&hit.name, hit.is_dir, hit.is_symlink, hit.is_exec);
    let (size_txt, size_rgb, size_bold) = format_size_mb_gb(hit.size, hit.is_dir);
    let size_styled = if size_bold {
        rgb_bold(size_rgb, &size_txt, color)
    } else {
        rgb(size_rgb, &size_txt, color)
    };

    let src_disp = hit.path.to_string_lossy();
    let dst_disp = dest.to_string_lossy();

    println!();
    println!(
        "  {} {}",
        rgb(icon.rgb, icon.icon, color),
        rgb_bold(TN_FG, &hit.name, color)
    );
    println!(
        "  {}  {}",
        rgb(TN_DIM, "From :", color),
        rgb(TN_CYAN, &src_disp, color)
    );
    println!(
        "  {}  {}",
        rgb(TN_DIM, "To   :", color),
        rgb(TN_GREEN, &dst_disp, color)
    );
    println!(
        "  {}  {}  {}  {}  {}  {}",
        rgb(TN_DIM, "Info :", color),
        format_perms(hit.mode, color),
        rgb(TN_DIM, "•", color),
        size_styled,
        rgb(TN_DIM, "•", color),
        rgb(TN_BLUE, &format_date(hit.mtime), color)
    );
    if !hit.is_dir && hit.size >= 100 * 1024 * 1024 && mode_label == "Copy" {
        println!(
            "  {}  {}",
            rgb_bold(TN_ORANGE, "⚠", color),
            rgb(
                TN_ORANGE,
                &format!(
                    "Large file ({}) — tip: use 'where here -l' to symlink instead of copying",
                    size_txt
                ),
                color
            )
        );
    }
}
