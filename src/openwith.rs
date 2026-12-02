use crate::search::SearchHit;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone)]
pub struct OpenWithApp {
    pub name: String,
    pub icon: &'static str,
    pub exec: String,       // binary or shell command template
    pub args: Vec<String>,  // fixed args before path
    pub in_terminal: bool,  // true = suspend TUI & run interactively; false = detach GUI
    pub shell_pipe: bool,   // true = run `sh -c "<exec> \"$1\"" -- <path>`
}

fn find_in_path(bin: &str) -> bool {
    if bin.contains('/') {
        return Path::new(bin).is_file();
    }
    if let Ok(paths) = env::var("PATH") {
        for dir in paths.split(':') {
            if dir.is_empty() {
                continue;
            }
            let cand = Path::new(dir).join(bin);
            if cand.is_file() {
                return true;
            }
        }
    }
    false
}

fn push_if_installed(
    out: &mut Vec<OpenWithApp>,
    seen: &mut HashSet<String>,
    name: &str,
    icon: &'static str,
    bin: &str,
    args: &[&str],
    in_terminal: bool,
) {
    if seen.contains(name) || !find_in_path(bin) {
        return;
    }
    seen.insert(name.to_string());
    out.push(OpenWithApp {
        name: name.to_string(),
        icon,
        exec: bin.to_string(),
        args: args.iter().map(|s| s.to_string()).collect(),
        in_terminal,
        shell_pipe: false,
    });
}

fn push_shell_if_installed(
    out: &mut Vec<OpenWithApp>,
    seen: &mut HashSet<String>,
    name: &str,
    icon: &'static str,
    required_bin: &str,
    shell_cmd: &str,
) {
    if seen.contains(name) || !find_in_path(required_bin) {
        return;
    }
    seen.insert(name.to_string());
    out.push(OpenWithApp {
        name: name.to_string(),
        icon,
        exec: shell_cmd.to_string(),
        args: Vec::new(),
        in_terminal: true,
        shell_pipe: true,
    });
}

fn ext_lower(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default()
}

fn mime_prefix_for_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tiff" => Some("image/"),
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v" | "flv" => Some("video/"),
        "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => Some("audio/"),
        "pdf" => Some("application/pdf"),
        "html" | "htm" => Some("text/html"),
        "pcap" | "pcapng" | "cap" => Some("application/vnd.tcpdump.pcap"),
        "txt" | "md" | "rs" | "py" | "js" | "ts" | "go" | "c" | "cpp" | "h" | "json" | "toml"
        | "yaml" | "yml" | "sh" | "zsh" | "bash" | "conf" | "cfg" | "ini" | "log" | "xml"
        | "css" | "sql" | "csv" => Some("text/plain"),
        _ => None,
    }
}

/// Scans `/usr/share/applications` & `~/.local/share/applications` for matching desktop apps.
fn discover_desktop_apps(mime_hint: &str, out: &mut Vec<OpenWithApp>, seen: &mut HashSet<String>) {
    let mut dirs = vec![std::path::PathBuf::from("/usr/share/applications")];
    if let Ok(home) = env::var("HOME") {
        dirs.push(std::path::PathBuf::from(home).join(".local/share/applications"));
    }

    let mut added = 0usize;
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if added >= 6 {
                return;
            }
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&p) else {
                continue;
            };
            let mut in_main = false;
            let mut name = None;
            let mut exec = None;
            let mut mimes = None;
            let mut no_display = false;
            let mut terminal = false;

            for line in content.lines() {
                let l = line.trim();
                if l.starts_with('[') {
                    in_main = l == "[Desktop Entry]";
                    continue;
                }
                if !in_main {
                    continue;
                }
                if l == "NoDisplay=true" || l == "Hidden=true" {
                    no_display = true;
                } else if l == "Terminal=true" {
                    terminal = true;
                } else if let Some(v) = l.strip_prefix("Name=") {
                    if name.is_none() {
                        name = Some(v.to_string());
                    }
                } else if let Some(v) = l.strip_prefix("Exec=") {
                    exec = Some(v.to_string());
                } else if let Some(v) = l.strip_prefix("MimeType=") {
                    mimes = Some(v.to_string());
                }
            }

            if no_display {
                continue;
            }
            let (Some(app_name), Some(exec_raw), Some(mime_str)) = (name, exec, mimes) else {
                continue;
            };
            if !mime_str.contains(mime_hint) || seen.contains(&app_name) {
                continue;
            }

            // Parse Exec= stripping field codes (%f, %F, %u, %U)
            let tokens: Vec<String> = exec_raw
                .split_whitespace()
                .filter(|t| !t.starts_with('%'))
                .map(|t| t.trim_matches('"').to_string())
                .collect();
            if tokens.is_empty() {
                continue;
            }
            let bin = &tokens[0];
            if !find_in_path(bin) {
                continue;
            }
            // Avoid duplicates by binary name if already listed under curated name
            if out.iter().any(|existing| existing.exec == *bin) {
                continue;
            }

            seen.insert(app_name.clone());
            out.push(OpenWithApp {
                name: app_name,
                icon: "\u{f03cc}",
                exec: bin.clone(),
                args: tokens[1..].to_vec(),
                in_terminal: terminal,
                shell_pipe: false,
            });
            added += 1;
        }
    }
}

/// Returns smart, deduplicated list of installed apps suitable for opening `hit`.
pub fn apps_for_hit(hit: &SearchHit) -> Vec<OpenWithApp> {
    let mut apps = Vec::new();
    let mut seen = HashSet::new();

    if hit.is_dir {
        push_if_installed(&mut apps, &mut seen, "GNOME Files (Nautilus)", "\u{e5ff}", "nautilus", &[], false);
        push_if_installed(&mut apps, &mut seen, "Dolphin File Manager", "\u{e5ff}", "dolphin", &[], false);
        push_if_installed(&mut apps, &mut seen, "Thunar File Manager", "\u{e5ff}", "thunar", &[], false);
        push_if_installed(&mut apps, &mut seen, "Nemo File Manager", "\u{e5ff}", "nemo", &[], false);
        push_if_installed(&mut apps, &mut seen, "PCManFM", "\u{e5ff}", "pcmanfm", &[], false);
        push_if_installed(&mut apps, &mut seen, "VS Code", "\u{e70c}", "code", &[], false);
        push_if_installed(&mut apps, &mut seen, "Yazi (Terminal)", "\u{e5ff}", "yazi", &[], true);
        push_if_installed(&mut apps, &mut seen, "Ranger (Terminal)", "\u{e5ff}", "ranger", &[], true);
        push_if_installed(&mut apps, &mut seen, "Kitty Terminal Here", "\u{f489}", "kitty", &["--directory"], false);
        push_if_installed(&mut apps, &mut seen, "Ghostty Terminal Here", "\u{f489}", "ghostty", &["--working-directory"], false);
        push_if_installed(&mut apps, &mut seen, "Alacritty Terminal Here", "\u{f489}", "alacritty", &["--working-directory"], false);
        push_if_installed(&mut apps, &mut seen, "Default App (xdg-open)", "\u{f03cc}", "xdg-open", &[], false);
        return apps;
    }

    let ext = ext_lower(&hit.name);

    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "tiff" => {
            push_if_installed(&mut apps, &mut seen, "Image Viewer (Loupe)", "\u{f1c5}", "loupe", &[], false);
            push_if_installed(&mut apps, &mut seen, "Eye of GNOME (eog)", "\u{f1c5}", "eog", &[], false);
            push_if_installed(&mut apps, &mut seen, "Gwenview", "\u{f1c5}", "gwenview", &[], false);
            push_if_installed(&mut apps, &mut seen, "imv", "\u{f1c5}", "imv", &[], false);
            push_if_installed(&mut apps, &mut seen, "feh", "\u{f1c5}", "feh", &[], false);
            push_if_installed(&mut apps, &mut seen, "GIMP", "\u{f1c5}", "gimp", &[], false);
            push_if_installed(&mut apps, &mut seen, "Firefox", "\u{f269}", "firefox", &[], false);
            push_if_installed(&mut apps, &mut seen, "Brave Browser", "\u{f268}", "brave-browser", &[], false);
            push_if_installed(&mut apps, &mut seen, "Chromium", "\u{f268}", "chromium", &[], false);
            push_if_installed(&mut apps, &mut seen, "VS Code", "\u{e70c}", "code", &[], false);
        }
        "mp4" | "mkv" | "mov" | "avi" | "webm" | "mp3" | "wav" | "flac" | "ogg" | "m4a" => {
            push_if_installed(&mut apps, &mut seen, "VLC Media Player", "\u{f03d}", "vlc", &[], false);
            push_if_installed(&mut apps, &mut seen, "MPV Player", "\u{f03d}", "mpv", &[], false);
            push_if_installed(&mut apps, &mut seen, "Celluloid", "\u{f03d}", "celluloid", &[], false);
            push_if_installed(&mut apps, &mut seen, "Firefox", "\u{f269}", "firefox", &[], false);
        }
        "pdf" | "html" | "htm" => {
            push_if_installed(&mut apps, &mut seen, "Evince Document Viewer", "\u{f1c1}", "evince", &[], false);
            push_if_installed(&mut apps, &mut seen, "Okular", "\u{f1c1}", "okular", &[], false);
            push_if_installed(&mut apps, &mut seen, "Zathura", "\u{f1c1}", "zathura", &[], false);
            push_if_installed(&mut apps, &mut seen, "Firefox", "\u{f269}", "firefox", &[], false);
            push_if_installed(&mut apps, &mut seen, "Brave Browser", "\u{f268}", "brave-browser", &[], false);
            push_if_installed(&mut apps, &mut seen, "Chromium", "\u{f268}", "chromium", &[], false);
            push_if_installed(&mut apps, &mut seen, "VS Code", "\u{e70c}", "code", &[], false);
        }
        "pcap" | "pcapng" | "cap" => {
            push_if_installed(&mut apps, &mut seen, "Wireshark", "\u{f0e8}", "wireshark", &[], false);
            push_shell_if_installed(&mut apps, &mut seen, "Hex Dump (xxd | less)", "\u{f471}", "xxd", "xxd \"$1\" | less -R");
            push_shell_if_installed(&mut apps, &mut seen, "Strings (strings | less)", "\u{f489}", "strings", "strings \"$1\" | less -R");
        }
        "exe" | "dll" | "elf" | "so" | "bin" | "o" | "deb" | "rpm" | "iso" | "img" => {
            push_shell_if_installed(&mut apps, &mut seen, "Strings (strings | less)", "\u{f489}", "strings", "strings -n 5 \"$1\" | less -R");
            push_shell_if_installed(&mut apps, &mut seen, "Hex Dump (xxd | less)", "\u{f471}", "xxd", "xxd \"$1\" | less -R");
            push_shell_if_installed(&mut apps, &mut seen, "File Info (file)", "\u{f05a}", "file", "file \"$1\" && echo '' && read -n 1 -p 'Press any key...'");
            push_if_installed(&mut apps, &mut seen, "VS Code", "\u{e70c}", "code", &[], false);
        }
        _ => {
            // Code / text / general files across all distros
            push_if_installed(&mut apps, &mut seen, "VS Code", "\u{e70c}", "code", &[], false);
            push_if_installed(&mut apps, &mut seen, "bat (Syntax Pager)", "\u{f489}", "bat", &["--paging=always"], true);
            push_if_installed(&mut apps, &mut seen, "bat (Syntax Pager)", "\u{f489}", "batcat", &["--paging=always"], true);
            push_if_installed(&mut apps, &mut seen, "Neovim (nvim)", "\u{e62b}", "nvim", &[], true);
            push_if_installed(&mut apps, &mut seen, "Helix (hx)", "\u{e62b}", "hx", &[], true);
            push_if_installed(&mut apps, &mut seen, "Vim", "\u{e62b}", "vim", &[], true);
            push_if_installed(&mut apps, &mut seen, "Micro", "\u{f044}", "micro", &[], true);
            push_if_installed(&mut apps, &mut seen, "Nano", "\u{f044}", "nano", &[], true);
            push_if_installed(&mut apps, &mut seen, "GNOME Text Editor", "\u{f15c}", "gnome-text-editor", &[], false);
            push_if_installed(&mut apps, &mut seen, "Kate", "\u{f15c}", "kate", &[], false);
            push_if_installed(&mut apps, &mut seen, "Mousepad", "\u{f15c}", "mousepad", &[], false);
            push_if_installed(&mut apps, &mut seen, "gedit", "\u{f15c}", "gedit", &[], false);
            push_if_installed(&mut apps, &mut seen, "less Pager", "\u{f489}", "less", &["-R"], true);
            if ext == "md" || ext == "markdown" {
                push_if_installed(&mut apps, &mut seen, "Obsidian", "\u{f48a}", "obsidian", &[], false);
            }
        }
    }

    // Supplement with matching installed .desktop apps
    if let Some(mime) = mime_prefix_for_ext(&ext) {
        discover_desktop_apps(mime, &mut apps, &mut seen);
    }

    push_if_installed(&mut apps, &mut seen, "Default App (xdg-open)", "\u{f03cc}", "xdg-open", &[], false);

    apps
}

pub fn launch_app(app: &OpenWithApp, path: &Path) -> Result<String, String> {
    if app.shell_pipe {
        let status = Command::new("sh")
            .arg("-c")
            .arg(&app.exec)
            .arg("--")
            .arg(path)
            .status()
            .map_err(|e| format!("Failed to run {}: {}", app.name, e))?;
        if status.success() {
            Ok(format!("Finished {}", app.name))
        } else {
            Ok(format!("Closed {}", app.name))
        }
    } else if app.in_terminal {
        let mut cmd = Command::new(&app.exec);
        for a in &app.args {
            cmd.arg(a);
        }
        cmd.arg(path);
        cmd.status()
            .map_err(|e| format!("Failed to run {}: {}", app.name, e))?;
        Ok(format!("Closed {}", app.name))
    } else {
        let mut cmd = Command::new(&app.exec);
        for a in &app.args {
            cmd.arg(a);
        }
        cmd.arg(path);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Failed to launch {}: {}", app.name, e))?;
        Ok(format!("✓ Opened with {}", app.name))
    }
}

/// Runs a user-typed custom command (e.g. `nvim`, `strings`, `vlc`, `python3`) on `path`.
/// Interactive terminal commands run in foreground; GUI commands detach cleanly if known GUI.
pub fn launch_custom_command(cmd_line: &str, path: &Path) -> (bool, Result<String, String>) {
    let tokens: Vec<&str> = cmd_line.split_whitespace().collect();
    if tokens.is_empty() {
        return (false, Err("Empty command".to_string()));
    }
    let bin = tokens[0];
    let is_gui = matches!(
        bin,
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

    let mut cmd = Command::new(bin);
    for a in &tokens[1..] {
        cmd.arg(a);
    }
    cmd.arg(path);

    if is_gui {
        let res = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(|_| format!("✓ Opened with {}", bin))
            .map_err(|e| format!("Failed to launch '{}': {}", bin, e));
        (false, res)
    } else {
        let res = cmd
            .status()
            .map(|_| format!("Finished '{}'", cmd_line))
            .map_err(|e| format!("Failed to run '{}': {}", bin, e));
        (true, res)
    }
}
