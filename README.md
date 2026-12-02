# where_?

Fast terminal file search and TUI for lazy people who hate `find` and `locate` but live in the terminal.

One zero-dependency Rust binary. Indexes ~1M files in ~2.5s into a sharded `mmap` cache and searches them in milliseconds — with file icons, permissions, modified dates, and sizes in **MB/GB** (never KB).

## Usage

```sh
# Search anywhere on your system
where hello.txt
where --size --min-size 100mb      # largest files
where --date --newer 24h           # modified in the last 24h
where -e pdf report                # filter by extension
where "ext:rs size:>1mb !target"   # inline operators

# Bring a file straight into your current directory
where here /path/to/hello.txt      # inspect size/perms/date, then copy here
where here                         # pick from your last `where` results
where here 2                       # bring result #2 from your last `where`
where here -l 1                    # symlink instead of copying (0 MB)
where here -m 1                    # move into cwd

# Live interactive TUI
where /tui
where /tui ext:pdf
```

`here` is also symlinked as a shortcut for `where here`.

## TUI Controls (`where /tui`)

- **Mouse / Touchpad**: click to select, double-click to open, **right-click** for context menu, scroll wheel to move, click column headers (`SIZE`, `MODIFIED`, `FULL PATH`) to sort.
- **Keyboard**: `↑`/`↓` navigate, `Enter` context menu, `Esc` toggle Search/Browse mode, `/` search, `Tab` file preview, `?` help, `Ctrl+Q` quit.
- **File ops**: `Ctrl+C` copy path & stage, `Ctrl+X` cut, `Ctrl+V` paste into cwd, `Ctrl+Y` copy full path, `Ctrl+Z` zip into cwd, `Ctrl+L` symlink, `F2` copy & rename, `Del` delete, `F5` reindex, `w` open with app picker.

## Install (All Linux Distros)

```sh
git clone https://github.com/0xEleven/where-cli.git
cd where-cli
./install.sh
```

`install.sh` compiles the release binary, installs `where` and `here` to `~/.local/bin`, and configures shell integration (including an alias for Zsh so Zsh's builtin `where` doesn't shadow it).

## Dependencies

**Build (required):**
- Rust & Cargo (`rustc` + `cargo`, zero external crates — compiles offline)

**Runtime (all optional — gracefully skipped if absent):**
- **Icons**: any [Nerd Font](https://www.nerdfonts.com/) in your terminal
- **Clipboard**: `wl-clipboard` (Wayland) or `xclip` / `xsel` (X11) — OSC 52 works out of the box too
- **Archives**: `zip`, `unzip`, `tar`, `gzip`, `p7zip` (`7z`)
- **Open / Preview**: `bat` (or `batcat` / `less`), `xdg-utils` (`xdg-open`)

<details>
<summary>Quick install optional deps by distro</summary>

```sh
# Debian / Ubuntu / Kali
sudo apt install zip unzip tar p7zip-full wl-clipboard xclip bat xdg-utils

# Arch / Manjaro / EndeavourOS
sudo pacman -S zip unzip tar p7zip wl-clipboard xclip bat xdg-utils

# Fedora
sudo dnf install zip unzip tar p7zip wl-clipboard xclip bat xdg-utils

# openSUSE
sudo zypper install zip unzip tar p7zip wl-clipboard xclip bat xdg-utils

# Alpine
sudo apk add zip unzip tar 7zip wl-clipboard xclip bat xdg-utils
```

</details>

## License

GPL-3.0
