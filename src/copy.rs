use crate::format::{format_size_plain, print_item_card, rgb, rgb_bold};
use crate::icons::{TN_CYAN, TN_DIM, TN_FG, TN_GREEN, TN_PURPLE, TN_RED, TN_YELLOW};
use crate::search::SearchHit;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferMode {
    Copy,
    Move,
    Symlink,
}

impl TransferMode {
    pub fn label(&self) -> &'static str {
        match self {
            TransferMode::Copy => "Copy",
            TransferMode::Move => "Move",
            TransferMode::Symlink => "Symlink",
        }
    }

    pub fn past_tense(&self) -> &'static str {
        match self {
            TransferMode::Copy => "Copied",
            TransferMode::Move => "Moved",
            TransferMode::Symlink => "Symlinked",
        }
    }
}

pub fn prompt_line(prompt: &str) -> io::Result<String> {
    print!("{}", prompt);
    io::stdout().flush()?;
    let mut input = String::new();
    let n = io::stdin().read_line(&mut input)?;
    if n == 0 {
        return Ok(String::new());
    }
    Ok(input.trim().to_string())
}

fn confirm(prompt: &str, default_yes: bool) -> io::Result<bool> {
    let ans = prompt_line(prompt)?;
    if ans.is_empty() {
        return Ok(default_yes);
    }
    let lower = ans.to_ascii_lowercase();
    Ok(matches!(lower.as_str(), "y" | "yes"))
}

fn dir_stats(path: &Path) -> (usize, u64) {
    let mut files = 0usize;
    let mut bytes = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if let Ok(entries) = fs::read_dir(&cur) {
            for entry in entries.flatten() {
                if let Ok(ft) = entry.file_type() {
                    if ft.is_dir() {
                        stack.push(entry.path());
                    } else if ft.is_file() {
                        files += 1;
                        if let Ok(m) = entry.metadata() {
                            bytes = bytes.saturating_add(m.len());
                        }
                    } else {
                        files += 1;
                    }
                }
            }
        }
    }
    (files, bytes)
}

fn copy_file_with_progress(src: &Path, dst: &Path, total_bytes: u64, color: bool) -> io::Result<()> {
    let mut reader = File::open(src)?;
    let mut writer = File::create(dst)?;
    let show_bar = total_bytes >= 4 * 1024 * 1024;
    let start = Instant::now();
    let mut last_draw = Instant::now() - Duration::from_secs(1);

    let mut buf = vec![0u8; 256 * 1024];
    let mut copied: u64 = 0;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n])?;
        copied += n as u64;

        if show_bar && last_draw.elapsed() >= Duration::from_millis(60) {
            draw_progress(copied, total_bytes, start.elapsed(), color);
            last_draw = Instant::now();
        }
    }

    writer.flush()?;

    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }

    if show_bar {
        draw_progress(total_bytes, total_bytes, start.elapsed(), color);
        eprintln!();
    }

    Ok(())
}

fn draw_progress(done: u64, total: u64, elapsed: Duration, color: bool) {
    let pct = if total > 0 {
        ((done as f64 / total as f64) * 100.0).min(100.0)
    } else {
        100.0
    };
    let bar_w = 24usize;
    let filled = ((pct / 100.0) * bar_w as f64).round() as usize;
    let bar = format!("{}{}", "█".repeat(filled), "░".repeat(bar_w.saturating_sub(filled)));
    let speed_mb = if elapsed.as_secs_f64() > 0.001 {
        (done as f64 / (1024.0 * 1024.0)) / elapsed.as_secs_f64()
    } else {
        0.0
    };
    eprint!(
        "\r  {} {:5.1}%  {} / {}  {}",
        rgb(TN_CYAN, &bar, color),
        pct,
        rgb(TN_GREEN, &format_size_plain(done, false), color),
        rgb(TN_DIM, &format_size_plain(total, false), color),
        rgb(TN_DIM, &format!("({:.1} MB/s)", speed_mb), color)
    );
    let _ = io::stderr().flush();
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        if ft.is_dir() {
            copy_dir_recursive(&child_src, &child_dst)?;
        } else if ft.is_symlink() {
            let target = fs::read_link(&child_src)?;
            if child_dst.exists() || fs::symlink_metadata(&child_dst).is_ok() {
                let _ = fs::remove_file(&child_dst);
            }
            symlink(&target, &child_dst)?;
        } else {
            fs::copy(&child_src, &child_dst)?;
        }
    }
    Ok(())
}

pub fn perform_transfer_silent(
    hit: &SearchHit,
    dest: &Path,
    mode: TransferMode,
    overwrite: bool,
) -> io::Result<()> {
    if let (Ok(c_src), Ok(c_dst)) = (fs::canonicalize(&hit.path), fs::canonicalize(dest)) {
        if c_src == c_dst {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "Already in current directory",
            ));
        }
    }

    let dest_exists = fs::symlink_metadata(dest).is_ok();
    if dest_exists {
        if !overwrite {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("'./{}' already exists in cwd", hit.name),
            ));
        }
        let m = fs::symlink_metadata(dest)?;
        if m.is_dir() && !m.file_type().is_symlink() {
            fs::remove_dir_all(dest)?;
        } else {
            fs::remove_file(dest)?;
        }
    }

    match mode {
        TransferMode::Symlink => {
            symlink(&hit.path, dest)?;
        }
        TransferMode::Move => {
            if fs::rename(&hit.path, dest).is_err() {
                if hit.is_dir {
                    copy_dir_recursive(&hit.path, dest)?;
                    fs::remove_dir_all(&hit.path)?;
                } else if hit.is_symlink {
                    let target = fs::read_link(&hit.path)?;
                    symlink(&target, dest)?;
                    fs::remove_file(&hit.path)?;
                } else {
                    fs::copy(&hit.path, dest)?;
                    fs::remove_file(&hit.path)?;
                }
            }
        }
        TransferMode::Copy => {
            if hit.is_dir {
                copy_dir_recursive(&hit.path, dest)?;
            } else if hit.is_symlink {
                let target = fs::read_link(&hit.path)?;
                symlink(&target, dest)?;
            } else {
                fs::copy(&hit.path, dest)?;
            }
        }
    }
    Ok(())
}

pub fn is_archive_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".zip")
        || l.ends_with(".tar.gz")
        || l.ends_with(".tgz")
        || l.ends_with(".tar.bz2")
        || l.ends_with(".tbz2")
        || l.ends_with(".tar.xz")
        || l.ends_with(".txz")
        || l.ends_with(".tar.zst")
        || l.ends_with(".tar")
        || l.ends_with(".gz")
        || l.ends_with(".7z")
        || l.ends_with(".rar")
}

/// Zip one or more selected items into `cwd/<archive_name>` cleanly without absolute parent dirs.
pub fn zip_items_to_cwd(items: &[SearchHit], cwd: &Path, archive_name: &str) -> io::Result<PathBuf> {
    let final_name = if archive_name.to_ascii_lowercase().ends_with(".zip") {
        archive_name.to_string()
    } else {
        format!("{}.zip", archive_name)
    };
    let dest = cwd.join(&final_name);
    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }

    if items.len() == 1 {
        let item = &items[0];
        let parent = item.path.parent().unwrap_or_else(|| Path::new("/"));
        let status = Command::new("zip")
            .arg("-r")
            .arg("-q")
            .arg(&dest)
            .arg(&item.name)
            .current_dir(parent)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "'zip' not found — install the 'zip' package",
                    )
                } else {
                    e
                }
            })?;
        if !status.status.success() {
            let err = String::from_utf8_lossy(&status.stderr);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("zip failed: {}", err.trim()),
            ));
        }
    } else {
        // Add each item relative to its own parent so zip stays clean
        for item in items {
            let parent = item.path.parent().unwrap_or_else(|| Path::new("/"));
            let output = Command::new("zip")
                .arg("-r")
                .arg("-q")
                .arg(&dest)
                .arg(&item.name)
                .current_dir(parent)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .output()?;
            if !output.status.success() {
                let err = String::from_utf8_lossy(&output.stderr);
                return Err(io::Error::new(
                    io::ErrorKind::Other,
                    format!("zip failed on {}: {}", item.name, err.trim()),
                ));
            }
        }
    }
    Ok(dest)
}

/// Create a `.tar.gz` archive of selected item(s) in CWD.
pub fn targz_items_to_cwd(
    items: &[SearchHit],
    cwd: &Path,
    archive_name: &str,
) -> io::Result<PathBuf> {
    let final_name = if archive_name.to_ascii_lowercase().ends_with(".tar.gz")
        || archive_name.to_ascii_lowercase().ends_with(".tgz")
    {
        archive_name.to_string()
    } else {
        format!("{}.tar.gz", archive_name)
    };
    let dest = cwd.join(&final_name);

    let mut cmd = Command::new("tar");
    cmd.arg("-czf").arg(&dest);
    for item in items {
        let parent = item.path.parent().unwrap_or_else(|| Path::new("/"));
        cmd.arg("-C").arg(parent).arg(&item.name);
    }
    let output = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("tar failed: {}", err.trim()),
        ));
    }
    Ok(dest)
}

/// Extract an archive into CWD.
pub fn extract_to_cwd(item: &SearchHit, cwd: &Path) -> io::Result<()> {
    let l = item.name.to_ascii_lowercase();
    let output = if l.ends_with(".zip") {
        Command::new("unzip")
            .arg("-q")
            .arg("-o")
            .arg(&item.path)
            .arg("-d")
            .arg(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?
    } else if l.ends_with(".tar.gz")
        || l.ends_with(".tgz")
        || l.ends_with(".tar.bz2")
        || l.ends_with(".tbz2")
        || l.ends_with(".tar.xz")
        || l.ends_with(".txz")
        || l.ends_with(".tar.zst")
        || l.ends_with(".tar")
    {
        Command::new("tar")
            .arg("-xf")
            .arg(&item.path)
            .arg("-C")
            .arg(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?
    } else if l.ends_with(".7z") {
        Command::new("7z")
            .arg("x")
            .arg("-y")
            .arg(format!("-o{}", cwd.to_string_lossy()))
            .arg(&item.path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()?
    } else if l.ends_with(".gz") {
        let out_name = item.name.strip_suffix(".gz").unwrap_or(&item.name);
        let out_path = cwd.join(out_name);
        let output = Command::new("gzip")
            .arg("-dc")
            .arg(&item.path)
            .stdin(Stdio::null())
            .stderr(Stdio::piped())
            .output()?;
        if !output.status.success() {
            let err = String::from_utf8_lossy(&output.stderr);
            return Err(io::Error::new(
                io::ErrorKind::Other,
                format!("gzip failed: {}", err.trim()),
            ));
        }
        fs::write(&out_path, &output.stdout)?;
        return Ok(());
    } else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unsupported archive format",
        ));
    };

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!("Extract failed: {}", err.trim()),
        ));
    }
    Ok(())
}

pub fn delete_path(item: &SearchHit) -> io::Result<()> {
    if item.is_dir && !item.is_symlink {
        fs::remove_dir_all(&item.path)
    } else {
        fs::remove_file(&item.path)
    }
}

pub fn execute_transfer(
    hit: &SearchHit,
    cwd: &Path,
    mode: TransferMode,
    rename_to: Option<&str>,
    auto_yes: bool,
    color: bool,
) -> io::Result<bool> {
    let target_name = rename_to.unwrap_or(&hit.name);
    let dest: PathBuf = cwd.join(target_name);

    // Check if source is already the exact same location
    if let (Ok(c_src), Ok(c_dst)) = (fs::canonicalize(&hit.path), fs::canonicalize(&dest)) {
        if c_src == c_dst {
            println!(
                "  {} {}",
                rgb_bold(TN_YELLOW, "•", color),
                rgb(
                    TN_YELLOW,
                    &format!("'{}' is already in your current directory.", hit.name),
                    color
                )
            );
            return Ok(false);
        }
    }

    print_item_card(hit, &dest, mode.label(), color);

    // If it's a directory and we're copying/moving, show total folder size before asking!
    if hit.is_dir && mode != TransferMode::Symlink {
        let (file_count, total_bytes) = dir_stats(&hit.path);
        println!(
            "  {}  {} ({} files)",
            rgb(TN_DIM, "Dir  :", color),
            rgb_bold(TN_YELLOW, &format_size_plain(total_bytes, false), color),
            file_count
        );
    }

    // Overwrite check
    let dest_exists = fs::symlink_metadata(&dest).is_ok();
    if dest_exists {
        let existing_info = fs::symlink_metadata(&dest)
            .map(|m| {
                if m.is_dir() {
                    "directory".to_string()
                } else {
                    format_size_plain(m.len(), false)
                }
            })
            .unwrap_or_else(|_| "exists".to_string());
        println!(
            "  {} {}",
            rgb_bold(TN_RED, "⚠", color),
            rgb(
                TN_RED,
                &format!(
                    "'./{}' already exists in cwd ({})!",
                    hit.name, existing_info
                ),
                color
            )
        );
        if !auto_yes {
            let prompt = format!(
                "\n  {} {} ",
                rgb_bold(TN_RED, "Overwrite existing file/folder?", color),
                rgb(TN_DIM, "[y/N]", color)
            );
            if !confirm(&prompt, false)? {
                println!("  {}", rgb(TN_DIM, "Skipped.", color));
                return Ok(false);
            }
        }
    } else if !auto_yes {
        let action_word = format!("{} to current directory?", mode.label());
        let prompt = format!(
            "\n  {} {} {} ",
            rgb_bold(TN_PURPLE, "➜", color),
            rgb_bold(TN_FG, &action_word, color),
            rgb(TN_DIM, "[Y/n]", color)
        );
        if !confirm(&prompt, true)? {
            println!("  {}", rgb(TN_DIM, "Cancelled.", color));
            return Ok(false);
        }
    }

    // Remove existing dest if overwriting
    if dest_exists {
        let m = fs::symlink_metadata(&dest)?;
        if m.is_dir() && !m.file_type().is_symlink() {
            fs::remove_dir_all(&dest)?;
        } else {
            fs::remove_file(&dest)?;
        }
    }

    let start = Instant::now();
    match mode {
        TransferMode::Symlink => {
            symlink(&hit.path, &dest)?;
        }
        TransferMode::Move => {
            if fs::rename(&hit.path, &dest).is_err() {
                // Cross-device fallback
                if hit.is_dir {
                    copy_dir_recursive(&hit.path, &dest)?;
                    fs::remove_dir_all(&hit.path)?;
                } else if hit.is_symlink {
                    let target = fs::read_link(&hit.path)?;
                    symlink(&target, &dest)?;
                    fs::remove_file(&hit.path)?;
                } else {
                    copy_file_with_progress(&hit.path, &dest, hit.size, color)?;
                    fs::remove_file(&hit.path)?;
                }
            }
        }
        TransferMode::Copy => {
            if hit.is_dir {
                copy_dir_recursive(&hit.path, &dest)?;
            } else if hit.is_symlink {
                let target = fs::read_link(&hit.path)?;
                symlink(&target, &dest)?;
            } else {
                copy_file_with_progress(&hit.path, &dest, hit.size, color)?;
            }
        }
    }

    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let time_str = if ms >= 1000.0 {
        format!("{:.2}s", ms / 1000.0)
    } else {
        format!("{:.1} ms", ms)
    };

    println!(
        "  {} {} {} {}",
        rgb_bold(TN_GREEN, "✓", color),
        rgb_bold(TN_GREEN, mode.past_tense(), color),
        rgb_bold(TN_FG, &format!("./{}", target_name), color),
        rgb(TN_DIM, &format!("in {}", time_str), color)
    );
    Ok(true)
}
