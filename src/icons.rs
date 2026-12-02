/// Nerd Font v3 icons & Tokyo Night RGB colors matching `eza --icons=always`

pub struct IconStyle {
    pub icon: &'static str,
    pub rgb: (u8, u8, u8),
}

// Tokyo Night palette
pub const TN_BLUE: (u8, u8, u8) = (122, 162, 247);     // #7aa2f7
pub const TN_CYAN: (u8, u8, u8) = (125, 207, 255);     // #7dcfff
pub const TN_PURPLE: (u8, u8, u8) = (187, 154, 247);   // #bb9af7
pub const TN_GREEN: (u8, u8, u8) = (158, 206, 106);    // #9ece6a
pub const TN_TEAL: (u8, u8, u8) = (115, 218, 202);     // #73daca
pub const TN_YELLOW: (u8, u8, u8) = (224, 175, 104);   // #e0af68
pub const TN_ORANGE: (u8, u8, u8) = (255, 158, 100);   // #ff9e64
pub const TN_RED: (u8, u8, u8) = (247, 118, 142);      // #f7768e
pub const TN_FG: (u8, u8, u8) = (192, 202, 245);       // #c0caf5
pub const TN_DIM: (u8, u8, u8) = (86, 95, 137);        // #565f89

pub fn icon_for(name: &str, is_dir: bool, is_symlink: bool, is_exec: bool) -> IconStyle {
    let lower = name.to_ascii_lowercase();

    if is_symlink {
        return IconStyle {
            icon: "\u{f482}", //  / symlink arrow
            rgb: TN_CYAN,
        };
    }

    if is_dir {
        let icon = match lower.as_str() {
            "desktop" => "\u{f108}",       // 
            "documents" => "\u{f0c82}",    // 󰲂
            "downloads" => "\u{f024d}",    // 󰉍
            "music" => "\u{f1359}",        // 󱍙
            "pictures" | "images" => "\u{f024f}", // 󰉏
            "videos" | "movies" => "\u{f03d}",    // 
            ".git" | "git" => "\u{e5fb}",  // 
            ".github" => "\u{e5fd}",       // 
            ".config" | "config" => "\u{e5fc}", // 
            ".ssh" => "\u{f08c0}",         // 󰣀
            "node_modules" => "\u{e5fa}",  // 
            "src" | "projects" => "\u{e5ff}",
            _ => "\u{e5ff}",               //  (same as eza)
        };
        return IconStyle { icon, rgb: TN_BLUE };
    }

    // Exact filename matches first
    match lower.as_str() {
        "dockerfile" | "docker-compose.yml" | "docker-compose.yaml" | "compose.yml" => {
            return IconStyle { icon: "\u{f308}", rgb: TN_CYAN }; // 
        }
        "makefile" | "cmakelists.txt" | "justfile" => {
            return IconStyle { icon: "\u{e615}", rgb: TN_ORANGE }; // 
        }
        "cargo.toml" | "cargo.lock" => {
            return IconStyle { icon: "\u{e7a8}", rgb: TN_ORANGE }; // 
        }
        "package.json" | "package-lock.json" => {
            return IconStyle { icon: "\u{e71e}", rgb: TN_GREEN }; // 
        }
        "go.mod" | "go.sum" => {
            return IconStyle { icon: "\u{e627}", rgb: TN_CYAN }; // 
        }
        "readme.md" | "readme" | "readme.txt" => {
            return IconStyle { icon: "\u{f48a}", rgb: TN_YELLOW }; // 
        }
        "license" | "license.md" | "license.txt" => {
            return IconStyle { icon: "\u{e60a}", rgb: TN_YELLOW }; // 
        }
        ".gitignore" | ".gitattributes" | ".gitmodules" => {
            return IconStyle { icon: "\u{e702}", rgb: TN_ORANGE }; // 
        }
        ".bashrc" | ".zshrc" | ".profile" | ".zprofile" | ".zshenv" | ".tmux.conf" => {
            return IconStyle { icon: "\u{f489}", rgb: TN_GREEN }; // 
        }
        ".env" | ".env.local" | ".env.example" => {
            return IconStyle { icon: "\u{f462}", rgb: TN_YELLOW }; // 
        }
        _ => {}
    }

    // Extension matching
    if let Some((_, ext)) = lower.rsplit_once('.') {
        let style = match ext {
            // Programming languages
            "rs" => IconStyle { icon: "\u{e7a8}", rgb: TN_ORANGE },           // 
            "py" | "pyw" | "pyi" | "ipynb" => IconStyle { icon: "\u{e73c}", rgb: TN_YELLOW }, // 
            "js" | "mjs" | "cjs" => IconStyle { icon: "\u{e74e}", rgb: TN_YELLOW },           // 
            "ts" | "mts" | "cts" => IconStyle { icon: "\u{e628}", rgb: TN_BLUE },             // 
            "jsx" | "tsx" => IconStyle { icon: "\u{e7ba}", rgb: TN_CYAN },                    // 
            "go" => IconStyle { icon: "\u{e627}", rgb: TN_CYAN },                             // 
            "c" | "h" => IconStyle { icon: "\u{e61e}", rgb: TN_BLUE },                        // 
            "cpp" | "cc" | "cxx" | "hpp" | "hh" => IconStyle { icon: "\u{e61d}", rgb: TN_BLUE }, // 
            "cs" => IconStyle { icon: "\u{f031b}", rgb: TN_PURPLE },                          // 󰌛
            "java" | "jar" | "class" => IconStyle { icon: "\u{e738}", rgb: TN_ORANGE },       // 
            "kt" | "kts" => IconStyle { icon: "\u{e634}", rgb: TN_PURPLE },                   // 
            "rb" | "erb" => IconStyle { icon: "\u{e791}", rgb: TN_RED },                      // 
            "php" => IconStyle { icon: "\u{e73d}", rgb: TN_PURPLE },                          // 
            "lua" => IconStyle { icon: "\u{e620}", rgb: TN_BLUE },                            // 
            "sh" | "bash" | "zsh" | "fish" | "ksh" => IconStyle { icon: "\u{f489}", rgb: TN_GREEN }, // 
            "ps1" | "psm1" => IconStyle { icon: "\u{f489}", rgb: TN_BLUE },
            "html" | "htm" => IconStyle { icon: "\u{e736}", rgb: TN_ORANGE },                 // 
            "css" | "scss" | "sass" | "less" => IconStyle { icon: "\u{e749}", rgb: TN_BLUE }, // 
            "vue" => IconStyle { icon: "\u{f0844}", rgb: TN_GREEN },                          // 󰡄
            "svelte" => IconStyle { icon: "\u{e697}", rgb: TN_ORANGE },                       // 
            "zig" => IconStyle { icon: "\u{e6a9}", rgb: TN_YELLOW },
            "asm" | "s" => IconStyle { icon: "\u{e6ab}", rgb: TN_RED },

            // Config & Data
            "json" | "jsonc" | "jsonl" => IconStyle { icon: "\u{e60b}", rgb: TN_YELLOW },     // 
            "toml" | "ini" | "conf" | "cfg" | "rc" | "service" => IconStyle { icon: "\u{e615}", rgb: TN_DIM }, // 
            "yaml" | "yml" => IconStyle { icon: "\u{e6a8}", rgb: TN_PURPLE },                 // 
            "xml" | "xsd" | "plist" => IconStyle { icon: "\u{f05c0}", rgb: TN_ORANGE },       // 󰗀
            "sql" | "db" | "sqlite" | "sqlite3" | "mdb" => IconStyle { icon: "\u{f1c0}", rgb: TN_CYAN }, // 
            "csv" | "tsv" => IconStyle { icon: "\u{f1c3}", rgb: TN_GREEN },                   // 

            // Docs & Text
            "md" | "markdown" | "mdx" => IconStyle { icon: "\u{f48a}", rgb: TN_CYAN },        // 
            "txt" | "text" | "log" | "out" => IconStyle { icon: "\u{f15c}", rgb: TN_FG },     // 
            "pdf" => IconStyle { icon: "\u{f1c1}", rgb: TN_RED },                             // 
            "doc" | "docx" | "odt" | "rtf" => IconStyle { icon: "\u{f1c2}", rgb: TN_BLUE },   // 
            "xls" | "xlsx" | "ods" => IconStyle { icon: "\u{f1c3}", rgb: TN_GREEN },          // 
            "ppt" | "pptx" | "odp" => IconStyle { icon: "\u{f1c4}", rgb: TN_ORANGE },         // 

            // Archives & Packages
            "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "lz4" => {
                IconStyle { icon: "\u{f410}", rgb: TN_RED } //  (same as eza)
            }
            "deb" => IconStyle { icon: "\u{e77d}", rgb: TN_RED },                             //  (same as eza)
            "rpm" | "apk" | "appimage" | "flatpak" | "pkg" => IconStyle { icon: "\u{f487}", rgb: TN_ORANGE }, // 
            "iso" | "img" | "vdi" | "vmdk" | "qcow2" | "ova" => IconStyle { icon: "\u{e271}", rgb: TN_PURPLE }, // 

            // Media
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "svg" | "tiff" | "avif" => {
                IconStyle { icon: "\u{f1c5}", rgb: TN_PURPLE } // 
            }
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "flv" | "wmv" | "m4v" => {
                IconStyle { icon: "\u{f03d}", rgb: TN_PURPLE } // 
            }
            "mp3" | "wav" | "flac" | "ogg" | "m4a" | "aac" | "opus" => {
                IconStyle { icon: "\u{f001}", rgb: TN_TEAL } // 
            }
            "ttf" | "otf" | "woff" | "woff2" => IconStyle { icon: "\u{f031}", rgb: TN_FG },   // 

            // Security / Keys / Network / Binaries
            "pem" | "key" | "crt" | "cer" | "pub" | "gpg" | "asc" | "kdbx" | "hash" | "hashes" => {
                IconStyle { icon: "\u{f084}", rgb: TN_YELLOW } // 
            }
            "pcap" | "pcapng" | "cap" => IconStyle { icon: "\u{f0e8}", rgb: TN_CYAN },        // 
            "exe" | "dll" | "msi" | "bat" | "cmd" => IconStyle { icon: "\u{f17a}", rgb: TN_CYAN }, // 
            "so" | "o" | "a" | "bin" | "elf" => IconStyle { icon: "\u{f471}", rgb: TN_GREEN }, // 
            "lock" => IconStyle { icon: "\u{f023}", rgb: TN_DIM },                             // 
            "tape" | "cast" => IconStyle { icon: "\u{f03d}", rgb: TN_CYAN },

            _ => {
                if is_exec {
                    IconStyle { icon: "\u{f489}", rgb: TN_GREEN }
                } else {
                    IconStyle { icon: "\u{f15b}", rgb: TN_FG } //  (same as eza)
                }
            }
        };
        return style;
    }

    if is_exec {
        IconStyle {
            icon: "\u{f489}", // 
            rgb: TN_GREEN,
        }
    } else {
        IconStyle {
            icon: "\u{f15b}", // 
            rgb: TN_FG,
        }
    }
}
