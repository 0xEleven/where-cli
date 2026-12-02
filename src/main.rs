mod copy;
mod format;
mod icons;
mod index;
mod openwith;
mod search;
mod state;
mod tui;

use copy::{execute_transfer, prompt_line, TransferMode};
use format::{
    format_age, format_date, format_size_plain, print_results_rows, print_results_table, rgb,
    rgb_bold, stdin_is_tty, stdout_is_tty,
};
use icons::{TN_BLUE, TN_CYAN, TN_DIM, TN_FG, TN_GREEN, TN_PURPLE, TN_RED, TN_YELLOW};
use index::{
    build_index, default_roots, format_commas, index_path, load_index, maybe_spawn_bg_reindex,
    now_unix, read_header_only, run_bg_reindex, LoadedIndex,
};
use search::{
    parse_newer_spec, parse_size_spec, search_index, stat_single_path, KindFilter, SearchHit,
    SearchOptions, SortBy,
};
use state::{hydrate_hits, load_results, save_results};

use std::env;
use std::path::{Path, PathBuf};
use std::process;
use std::time::Instant;

const VERSION: &str = "0.2.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ColorMode {
    Auto,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Search,
    Here,
    Tui,
}

#[derive(Debug)]
struct Cli {
    mode: AppMode,
    terms: Vec<String>,
    include_hidden: bool,
    kind: KindFilter,
    ext: Option<String>,
    root: Option<PathBuf>,
    limit: usize,
    sort: SortBy,
    reverse: bool,
    min_size: Option<u64>,
    max_size: Option<u64>,
    newer_than: Option<i64>,
    case_sensitive: Option<bool>,
    reindex: bool,
    bg_reindex: bool,
    transfer: TransferMode,
    rename_to: Option<String>,
    auto_yes: bool,
    plain: bool,
    color_mode: ColorMode,
    show_status: bool,
    show_help: bool,
    show_version: bool,
    init_shell: Option<String>,
}

fn parse_args() -> Result<Cli, String> {
    let mut args: Vec<String> = env::args().collect();
    let argv0 = if !args.is_empty() {
        args.remove(0)
    } else {
        "where".to_string()
    };
    let bin_name = Path::new(&argv0)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("where");

    let mut mode = if bin_name == "here" {
        AppMode::Here
    } else {
        AppMode::Search
    };

    let mut cli = Cli {
        mode,
        terms: Vec::new(),
        include_hidden: false,
        kind: KindFilter::Any,
        ext: None,
        root: None,
        limit: 25,
        sort: SortBy::Score,
        reverse: false,
        min_size: None,
        max_size: None,
        newer_than: None,
        case_sensitive: None,
        reindex: false,
        bg_reindex: false,
        transfer: TransferMode::Copy,
        rename_to: None,
        auto_yes: false,
        plain: false,
        color_mode: ColorMode::Auto,
        show_status: false,
        show_help: false,
        show_version: false,
        init_shell: None,
    };

    // Detect subcommands right at position 0 (when invoked as `where`):
    // `where /tui ...`, `where tui ...`, `where here ...`
    let mut idx = 0usize;
    if mode == AppMode::Search && !args.is_empty() {
        match args[0].as_str() {
            "/tui" | "/TUI" => {
                mode = AppMode::Tui;
                idx = 1;
            }
            "here" => {
                mode = AppMode::Here;
                idx = 1;
            }
            _ => {}
        }
    }
    cli.mode = mode;

    let mut after_double_dash = false;
    while idx < args.len() {
        let arg = args[idx].clone();
        idx += 1;

        if after_double_dash {
            cli.terms.push(arg);
            continue;
        }
        if arg == "--" {
            after_double_dash = true;
            continue;
        }
        if arg == "--bg-reindex" {
            cli.bg_reindex = true;
            continue;
        }
        if arg == "/tui" || arg == "/TUI" || arg == "--tui" || arg == "-t" {
            cli.mode = AppMode::Tui;
            continue;
        }
        if arg == "-h" || arg == "--help" || arg == "/?" {
            cli.show_help = true;
            continue;
        }
        if arg == "-V" || arg == "--version" {
            cli.show_version = true;
            continue;
        }
        if arg == "--status" {
            cli.show_status = true;
            continue;
        }
        if arg == "--plain" || arg == "-p" {
            cli.plain = true;
            continue;
        }
        if arg == "-a" || arg == "--all" {
            cli.include_hidden = true;
            continue;
        }
        if arg == "-f" || arg == "--files" {
            cli.kind = KindFilter::FilesOnly;
            continue;
        }
        if arg == "-d" || arg == "--dirs" {
            cli.kind = KindFilter::DirsOnly;
            continue;
        }
        if arg == "-r" || arg == "--reindex" {
            cli.reindex = true;
            continue;
        }
        if arg == "-i" || arg == "--ignore-case" {
            cli.case_sensitive = Some(false);
            continue;
        }
        if arg == "-C" || arg == "--case-sensitive" {
            cli.case_sensitive = Some(true);
            continue;
        }
        if arg == "--rev" || arg == "--reverse" || arg == "--asc" {
            cli.reverse = true;
            continue;
        }
        if arg == "--size" {
            cli.sort = SortBy::Size;
            continue;
        }
        if arg == "--date" || arg == "--newest" {
            cli.sort = SortBy::Date;
            continue;
        }
        if arg == "--name" {
            cli.sort = SortBy::Name;
            continue;
        }
        if arg == "-m" || arg == "--move" {
            cli.transfer = TransferMode::Move;
            continue;
        }
        if arg == "-l" || arg == "--link" || arg == "--symlink" {
            cli.transfer = TransferMode::Symlink;
            continue;
        }
        if arg == "-y" || arg == "--yes" {
            cli.auto_yes = true;
            continue;
        }
        if arg == "--rename" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing filename after --rename".to_string())?
                .clone();
            idx += 1;
            cli.rename_to = Some(val);
            continue;
        }
        if let Some(val) = arg.strip_prefix("--rename=") {
            cli.rename_to = Some(val.to_string());
            continue;
        }
        if arg == "-e" || arg == "--ext" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing extension after -e/--ext".to_string())?
                .clone();
            idx += 1;
            cli.ext = Some(val);
            continue;
        }
        if let Some(val) = arg.strip_prefix("--ext=") {
            cli.ext = Some(val.to_string());
            continue;
        }
        if arg == "-n" || arg == "--limit" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing number after -n/--limit".to_string())?;
            idx += 1;
            cli.limit = val
                .parse::<usize>()
                .map_err(|_| format!("Invalid limit: '{}'", val))?
                .max(1);
            continue;
        }
        if let Some(val) = arg.strip_prefix("--limit=") {
            cli.limit = val
                .parse::<usize>()
                .map_err(|_| format!("Invalid limit: '{}'", val))?
                .max(1);
            continue;
        }
        if arg == "-s" || arg == "--sort" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing sort key after -s/--sort (score|size|date|name)".to_string())?;
            idx += 1;
            cli.sort = parse_sort(val)?;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--sort=") {
            cli.sort = parse_sort(val)?;
            continue;
        }
        if arg == "--min-size" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing size after --min-size (e.g. 10mb, 1gb)".to_string())?;
            idx += 1;
            cli.min_size = Some(
                parse_size_spec(val)
                    .ok_or_else(|| format!("Invalid size '{}'. Examples: 10mb, 1.5gb", val))?,
            );
            continue;
        }
        if let Some(val) = arg.strip_prefix("--min-size=") {
            cli.min_size = Some(
                parse_size_spec(val)
                    .ok_or_else(|| format!("Invalid size '{}'. Examples: 10mb, 1.5gb", val))?,
            );
            continue;
        }
        if arg == "--max-size" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing size after --max-size (e.g. 50mb)".to_string())?;
            idx += 1;
            cli.max_size = Some(
                parse_size_spec(val)
                    .ok_or_else(|| format!("Invalid size '{}'. Examples: 50mb, 2gb", val))?,
            );
            continue;
        }
        if let Some(val) = arg.strip_prefix("--max-size=") {
            cli.max_size = Some(
                parse_size_spec(val)
                    .ok_or_else(|| format!("Invalid size '{}'. Examples: 50mb, 2gb", val))?,
            );
            continue;
        }
        if arg == "--newer" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing timespan after --newer (e.g. today, 24h, 7d)".to_string())?;
            idx += 1;
            cli.newer_than = Some(
                parse_newer_spec(val)
                    .ok_or_else(|| format!("Invalid timespan '{}'. Examples: today, 24h, 7d", val))?,
            );
            continue;
        }
        if let Some(val) = arg.strip_prefix("--newer=") {
            cli.newer_than = Some(
                parse_newer_spec(val)
                    .ok_or_else(|| format!("Invalid timespan '{}'. Examples: today, 24h, 7d", val))?,
            );
            continue;
        }
        if arg == "--root" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing path after --root".to_string())?;
            idx += 1;
            let pb = PathBuf::from(val);
            let canon = std::fs::canonicalize(&pb).unwrap_or(pb);
            cli.root = Some(canon);
            continue;
        }
        if let Some(val) = arg.strip_prefix("--root=") {
            let pb = PathBuf::from(val);
            let canon = std::fs::canonicalize(&pb).unwrap_or(pb);
            cli.root = Some(canon);
            continue;
        }
        if arg == "--color" {
            let val = args
                .get(idx)
                .ok_or_else(|| "Missing value after --color (auto|always|never)".to_string())?;
            idx += 1;
            cli.color_mode = parse_color(val)?;
            continue;
        }
        if let Some(val) = arg.strip_prefix("--color=") {
            cli.color_mode = parse_color(val)?;
            continue;
        }
        if arg == "--init" {
            let val = args.get(idx).cloned().unwrap_or_else(|| "zsh".to_string());
            if idx < args.len() {
                idx += 1;
            }
            cli.init_shell = Some(val);
            continue;
        }
        if arg.starts_with('-') && arg.len() > 1 {
            return Err(format!("Unknown flag '{}'. Run 'where --help' for usage.", arg));
        }

        cli.terms.push(arg);
    }

    Ok(cli)
}

fn parse_sort(s: &str) -> Result<SortBy, String> {
    match s.to_ascii_lowercase().as_str() {
        "score" | "rank" | "best" => Ok(SortBy::Score),
        "size" | "sz" => Ok(SortBy::Size),
        "date" | "time" | "day" | "mtime" => Ok(SortBy::Date),
        "name" | "alpha" => Ok(SortBy::Name),
        _ => Err(format!(
            "Invalid sort '{}'. Use: score, size, date, or name",
            s
        )),
    }
}

fn parse_color(s: &str) -> Result<ColorMode, String> {
    match s.to_ascii_lowercase().as_str() {
        "auto" => Ok(ColorMode::Auto),
        "always" | "on" | "yes" => Ok(ColorMode::Always),
        "never" | "off" | "no" => Ok(ColorMode::Never),
        _ => Err(format!("Invalid color mode '{}'. Use: auto, always, never", s)),
    }
}

fn should_color(mode: ColorMode) -> bool {
    match mode {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => env::var_os("NO_COLOR").is_none() && stdout_is_tty(),
    }
}

fn print_help(color: bool) {
    println!(
        "{}",
        rgb_bold(
            TN_CYAN,
            "where_? — Fast terminal file search & TUI for lazy people who hate find",
            color
        )
    );
    println!(
        "{}",
        rgb(
            TN_DIM,
            "Instant sharded mmap index across your filesystem with icons, perms, dates, and MB/GB sizes.",
            color
        )
    );
    println!();
    println!("{}", rgb_bold(TN_PURPLE, "CORE COMMANDS", color));
    println!(
        "  {}            {}",
        rgb_bold(TN_GREEN, "where \"nc64.exe\"", color),
        rgb(TN_DIM, "Instant recursive search (full path, perms, MB/GB size, date)", color)
    );
    println!(
        "  {}     {}",
        rgb_bold(TN_GREEN, "where here /path/to/file", color),
        rgb(TN_DIM, "Inspect & copy/move/link a path into your cwd", color)
    );
    println!(
        "  {}       {}",
        rgb_bold(TN_GREEN, "where here [1 | 1 3]", color),
        rgb(TN_DIM, "Bring result(s) from your last 'where' into cwd (or 'here')", color)
    );
    println!(
        "  {}        {}",
        rgb_bold(TN_GREEN, "where /tui [query]", color),
        rgb(TN_DIM, "Launch the interactive terminal TUI", color)
    );
    println!();
    println!("{}", rgb_bold(TN_PURPLE, "SORT & FILTER FLAGS", color));
    println!("  -s, --sort <KEY>         Sort by: score (default), size, date/day, name");
    println!("      --size / --date      Shortcuts for --sort size / --sort date");
    println!("      --rev / --asc        Reverse sort order");
    println!("      --min-size <N>MB|GB  Only files >= size (e.g. --min-size 100mb)");
    println!("      --max-size <N>MB|GB  Only files <= size");
    println!("      --newer <SPAN>       Modified within span (today, 24h, 7d, 30d)");
    println!("  -e, --ext <EXT>          Filter by extension (e.g. -e pdf)");
    println!("  -f, --files              Files only");
    println!("  -d, --dirs               Directories only");
    println!("  -a, --all                Include hidden dotfiles & dotdirs");
    println!("      --root <DIR>         Restrict search under a directory");
    println!("  -n, --limit <N>          Max results to display (default: 25)");
    println!("  -p, --plain              Print raw full paths only (great for piping)");
    println!("  -r, --reindex            Force rebuild the index immediately");
    println!("      --status             Show index statistics");
    println!();
    println!("{}", rgb_bold(TN_PURPLE, "BRING-HERE FLAGS (where here / here)", color));
    println!("  -m, --move               Move into cwd instead of copying");
    println!("  -l, --link               Create symlink in cwd (instant, 0 MB copied)");
    println!("      --rename <NAME>      Save under a different filename in cwd");
    println!("  -y, --yes                Skip confirmation prompt");
    println!();
    println!("{}", rgb_bold(TN_PURPLE, "INLINE SEARCH OPERATORS (CLI & /tui)", color));
    println!("  ext:pdf      size:>100mb     dm:7d      type:dir     in:/usr/share     !target");
    println!();
    println!("{}", rgb_bold(TN_PURPLE, "EXAMPLES", color));
    println!("  where hello.txt");
    println!("  where here /path/to/hello.txt");
    println!("  where /tui                              # live interactive TUI");
    println!("  where /tui ext:pdf                      # open TUI filtered to .pdf");
    println!("  where --size --min-size 100mb           # largest files (>= 100 MB)");
    println!("  where --date --newer 24h                # files modified in the last 24h");
    println!("  where report !archive                   # exclude paths containing 'archive'");
}

fn print_status(color: bool) {
    match read_header_only() {
        Ok((hdr, bytes)) => {
            let age = now_unix().saturating_sub(hdr.built_at);
            println!("{}", rgb_bold(TN_CYAN, "where / here index status", color));
            println!(
                "  {}  {}",
                rgb(TN_DIM, "Index file :", color),
                rgb(TN_FG, &index_path().to_string_lossy(), color)
            );
            println!(
                "  {}  {} ({} parallel shards)",
                rgb(TN_DIM, "Entries    :", color),
                rgb_bold(TN_GREEN, &format_commas(hdr.count as usize), color),
                hdr.shards.len()
            );
            println!(
                "  {}  {}",
                rgb(TN_DIM, "Index size :", color),
                rgb(TN_YELLOW, &format_size_plain(bytes, false), color)
            );
            println!(
                "  {}  {} ({})",
                rgb(TN_DIM, "Built at   :", color),
                rgb(TN_BLUE, &format_date(hdr.built_at), color),
                rgb(TN_DIM, &format_age(age), color)
            );
        }
        Err(_) => {
            println!(
                "{} No v2 index built yet. Run {} or any {} query to build it automatically.",
                rgb_bold(TN_YELLOW, "•", color),
                rgb_bold(TN_GREEN, "where --reindex", color),
                rgb_bold(TN_CYAN, "where", color)
            );
        }
    }
}

fn ensure_index(force_reindex: bool, color: bool) -> Result<LoadedIndex, String> {
    if force_reindex {
        let stats = build_index(&default_roots(), stdout_is_tty())
            .map_err(|e| format!("Failed to build index: {}", e))?;
        println!(
            " {} Indexed {} entries in {:.2}s ({})",
            rgb_bold(TN_GREEN, "✓", color),
            rgb_bold(TN_FG, &format_commas(stats.count), color),
            stats.elapsed.as_secs_f64(),
            rgb(
                TN_DIM,
                &format_size_plain(stats.bytes_written as u64, false),
                color
            )
        );
        return load_index().map_err(|e| format!("Failed to load new index: {}", e));
    }

    match load_index() {
        Ok(idx) => Ok(idx),
        Err(_) => {
            let stats = build_index(&default_roots(), stdout_is_tty())
                .map_err(|e| format!("Failed to build index: {}", e))?;
            eprintln!(
                " {} Built sharded search index: {} entries in {:.2}s ({})",
                rgb_bold(TN_GREEN, "✓", color),
                rgb_bold(TN_FG, &format_commas(stats.count), color),
                stats.elapsed.as_secs_f64(),
                rgb(
                    TN_DIM,
                    &format_size_plain(stats.bytes_written as u64, false),
                    color
                )
            );
            load_index().map_err(|e| format!("Failed to load index: {}", e))
        }
    }
}

fn parse_selection(input: &str, max: usize) -> Result<Vec<usize>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("q")
        || trimmed.eq_ignore_ascii_case("quit")
        || trimmed.eq_ignore_ascii_case("n")
    {
        return Ok(Vec::new());
    }
    if trimmed.eq_ignore_ascii_case("all") || trimmed == "*" {
        return Ok((0..max).collect());
    }

    let mut out = Vec::new();
    for token in trimmed.split(|c: char| c == ',' || c.is_whitespace()) {
        if token.is_empty() {
            continue;
        }
        if let Some((a, b)) = token.split_once('-') {
            let start: usize = a
                .parse()
                .map_err(|_| format!("Invalid range '{}'", token))?;
            let end: usize = b
                .parse()
                .map_err(|_| format!("Invalid range '{}'", token))?;
            if start == 0 || end == 0 || start > max || end > max || start > end {
                return Err(format!("Range '{}' out of bounds (1-{})", token, max));
            }
            for n in start..=end {
                if !out.contains(&(n - 1)) {
                    out.push(n - 1);
                }
            }
        } else {
            let n: usize = token
                .parse()
                .map_err(|_| format!("Invalid number '{}'", token))?;
            if n == 0 || n > max {
                return Err(format!("Selection #{} out of bounds (1-{})", n, max));
            }
            if !out.contains(&(n - 1)) {
                out.push(n - 1);
            }
        }
    }
    Ok(out)
}

fn all_terms_are_indices(terms: &[String]) -> Option<Vec<usize>> {
    if terms.is_empty() {
        return None;
    }
    let mut nums = Vec::with_capacity(terms.len());
    for t in terms {
        let n = t.parse::<usize>().ok()?;
        if n == 0 {
            return None;
        }
        nums.push(n);
    }
    Some(nums)
}

fn expand_tilde(raw: &str) -> PathBuf {
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Ok(home) = env::var("HOME") {
            return PathBuf::from(home).join(rest);
        }
    } else if raw == "~" {
        if let Ok(home) = env::var("HOME") {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(raw)
}

/// Checks if arguments passed to `where here <args>` are explicit filesystem paths (e.g. `/usr/share/.../nc64.exe`).
fn resolve_explicit_paths(terms: &[String]) -> Option<Vec<SearchHit>> {
    if terms.is_empty() {
        return None;
    }
    let mut resolved = Vec::with_capacity(terms.len());
    for t in terms {
        let p = expand_tilde(t);
        if std::fs::symlink_metadata(&p).is_ok() {
            if let Some(hit) = stat_single_path(&p) {
                resolved.push(hit);
                continue;
            }
        }
        // If any token looks like an absolute/relative path that doesn't exist, let caller know cleanly?
        // Otherwise fall back to search mode!
        return None;
    }
    Some(resolved)
}

fn run_search_flow(
    cli: &Cli,
    cwd: &Path,
    show_here_hint: bool,
    color: bool,
) -> Result<Vec<SearchHit>, String> {
    let mut index = ensure_index(cli.reindex, color)?;
    let search_start = Instant::now();

    let opts = SearchOptions {
        terms: cli.terms.clone(),
        case_sensitive: cli.case_sensitive,
        kind: cli.kind,
        ext: cli.ext.clone(),
        root: cli.root.clone(),
        limit: cli.limit,
        sort: cli.sort,
        reverse: cli.reverse,
        include_hidden: cli.include_hidden,
        min_size: cli.min_size,
        max_size: cli.max_size,
        newer_than_secs: cli.newer_than,
    };

    let mut result = search_index(&index, &opts);

    let age = now_unix().saturating_sub(index.header.built_at);
    if result.hits.is_empty() && !cli.reindex && age > 5 {
        if build_index(&default_roots(), stdout_is_tty()).is_ok() {
            if let Ok(fresh) = load_index() {
                index = fresh;
                result = search_index(&index, &opts);
            }
        }
    } else {
        maybe_spawn_bg_reindex(index.header.built_at);
    }

    let elapsed = search_start.elapsed();
    let final_age = now_unix().saturating_sub(index.header.built_at);

    if cli.plain {
        for hit in &result.hits {
            println!("{}", hit.path.to_string_lossy());
        }
        return Ok(result.hits);
    }

    if result.hits.is_empty() {
        let query_disp = cli.terms.join(" ");
        println!(
            " {} No matches for {} {}",
            rgb_bold(TN_YELLOW, "•", color),
            rgb_bold(TN_FG, &format!("'{}'", query_disp), color),
            rgb(
                TN_DIM,
                &format!(
                    "(searched {} entries in {:.1} ms)",
                    format_commas(index.header.count as usize),
                    elapsed.as_secs_f64() * 1000.0
                ),
                color
            )
        );
        if !cli.include_hidden {
            println!(
                " {} {}",
                rgb(TN_DIM, "Tip:", color),
                rgb(
                    TN_DIM,
                    "Try '-a' for hidden dotfiles, '-r' to reindex, or 'where /tui' to browse live.",
                    color
                )
            );
        }
        return Ok(Vec::new());
    }

    print_results_table(
        &result.hits,
        result.total_matches,
        &result.highlight_terms,
        result.effective_case_sensitive,
        elapsed,
        index.header.count as usize,
        final_age,
        cwd,
        show_here_hint,
        color,
    );

    let query_str = cli.terms.join(" ");
    let _ = save_results(&query_str, &result.hits);

    Ok(result.hits)
}

fn prompt_and_transfer(
    hits: &[SearchHit],
    preselected: Option<Vec<usize>>,
    cwd: &Path,
    mode: TransferMode,
    rename_to: Option<&str>,
    auto_yes: bool,
    color: bool,
) -> Result<(), String> {
    if hits.is_empty() {
        return Ok(());
    }

    let chosen_indices: Vec<usize> = if let Some(nums) = preselected {
        let mut idx = Vec::new();
        for n in nums {
            if n == 0 || n > hits.len() {
                return Err(format!(
                    "Result #{} does not exist (last search had {} result{})",
                    n,
                    hits.len(),
                    if hits.len() == 1 { "" } else { "s" }
                ));
            }
            if !idx.contains(&(n - 1)) {
                idx.push(n - 1);
            }
        }
        idx
    } else if hits.len() == 1 {
        vec![0]
    } else {
        if !stdin_is_tty() && !auto_yes {
            return Err("Multiple matches found in non-interactive mode. Specify an index (e.g. 'where here 1') or full path.".to_string());
        }
        if auto_yes {
            vec![0]
        } else {
            println!();
            let prompt = format!(
                " {} {} {} ",
                rgb_bold(TN_PURPLE, "➜", color),
                rgb_bold(
                    TN_FG,
                    &format!("Pick number(s) to {} here", mode.label().to_ascii_lowercase()),
                    color
                ),
                rgb(
                    TN_DIM,
                    &format!("[1-{}, e.g. 1 or 1,3, or q to cancel]:", hits.len()),
                    color
                )
            );
            loop {
                let line = prompt_line(&prompt).map_err(|e| e.to_string())?;
                match parse_selection(&line, hits.len()) {
                    Ok(v) if v.is_empty() => {
                        println!("  {}", rgb(TN_DIM, "Cancelled.", color));
                        return Ok(());
                    }
                    Ok(v) => break v,
                    Err(msg) => {
                        println!(
                            "  {} {}",
                            rgb_bold(TN_RED, "!", color),
                            rgb(TN_RED, &msg, color)
                        );
                    }
                }
            }
        }
    };

    let only_one = chosen_indices.len() == 1;
    for i in chosen_indices {
        let rename = if only_one { rename_to } else { None };
        execute_transfer(&hits[i], cwd, mode, rename, auto_yes, color)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

fn main() {
    let cli = match parse_args() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("\x1b[1;38;2;247;118;142merror:\x1b[0m {}", e);
            process::exit(2);
        }
    };

    if cli.bg_reindex {
        run_bg_reindex();
        return;
    }

    let color = should_color(cli.color_mode);

    if cli.show_version {
        println!("where/here {}", VERSION);
        return;
    }

    if let Some(ref shell) = cli.init_shell {
        match shell.as_str() {
            "zsh" => {
                println!("# where_? — fast CLI & TUI file search");
                println!("alias where=\"$HOME/.local/bin/where\"");
            }
            "fish" => {
                println!("# where_? — fast CLI & TUI file search");
                println!("fish_add_path $HOME/.local/bin");
            }
            _ => {
                println!("export PATH=\"$HOME/.local/bin:$PATH\"");
            }
        }
        return;
    }

    if cli.show_help {
        print_help(color);
        return;
    }

    if cli.show_status {
        print_status(color);
        return;
    }

    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));

    // Pure reindex with no query
    if cli.reindex
        && cli.mode != AppMode::Tui
        && cli.terms.is_empty()
        && cli.ext.is_none()
        && cli.min_size.is_none()
        && cli.max_size.is_none()
        && cli.newer_than.is_none()
    {
        if let Err(e) = ensure_index(true, color) {
            eprintln!("{} {}", rgb_bold(TN_RED, "error:", color), e);
            process::exit(1);
        }
        return;
    }

    let res: Result<(), String> = match cli.mode {
        AppMode::Tui => {
            if !stdin_is_tty() || !stdout_is_tty() {
                Err("TUI mode ('where /tui') requires an interactive terminal.".to_string())
            } else {
                match ensure_index(cli.reindex, color) {
                    Ok(idx) => {
                        maybe_spawn_bg_reindex(idx.header.built_at);
                        let initial_q = cli.terms.join(" ");
                        tui::run_tui(
                            idx,
                            initial_q,
                            cli.sort,
                            cli.kind,
                            cli.include_hidden,
                            &cwd,
                        )
                    }
                    Err(e) => Err(e),
                }
            }
        }
        AppMode::Search => {
            let has_filter = !cli.terms.is_empty()
                || cli.ext.is_some()
                || cli.kind != KindFilter::Any
                || cli.min_size.is_some()
                || cli.max_size.is_some()
                || cli.newer_than.is_some()
                || cli.root.is_some();
            if !has_filter {
                print_help(color);
                Ok(())
            } else {
                run_search_flow(&cli, &cwd, true, color).map(|_| ())
            }
        }
        AppMode::Here => {
            if cli.terms.is_empty() && cli.ext.is_none() {
                // Use last `where` search
                match load_results() {
                    Ok(saved) => {
                        let hits = hydrate_hits(&saved.paths);
                        if hits.is_empty() {
                            Err("Last 'where' search has no valid remaining files. Run 'where <name>' first!".to_string())
                        } else {
                            let age = now_unix().saturating_sub(saved.saved_at);
                            println!(
                                " {} {} {} {}",
                                rgb_bold(TN_CYAN, "↺", color),
                                rgb(TN_DIM, "From last search:", color),
                                rgb_bold(TN_FG, &format!("where {}", saved.query), color),
                                rgb(TN_DIM, &format!("({})", format_age(age)), color)
                            );
                            if hits.len() > 1 {
                                println!();
                                let saved_terms: Vec<String> = saved
                                    .query
                                    .split_whitespace()
                                    .map(|s| s.to_string())
                                    .collect();
                                let _ = print_results_rows(&hits, &saved_terms, false, &cwd, color);
                            }
                            prompt_and_transfer(
                                &hits,
                                None,
                                &cwd,
                                cli.transfer,
                                cli.rename_to.as_deref(),
                                cli.auto_yes,
                                color,
                            )
                        }
                    }
                    Err(_) => {
                        println!(
                            " {} No recent {} search found.",
                            rgb_bold(TN_YELLOW, "•", color),
                            rgb_bold(TN_CYAN, "where", color)
                        );
                        println!(
                            "   Try {}, {}, or {}!",
                            rgb_bold(TN_GREEN, "where nc64.exe", color),
                            rgb_bold(TN_GREEN, "where here /path/to/file", color),
                            rgb_bold(TN_GREEN, "where /tui", color)
                        );
                        Ok(())
                    }
                }
            } else if let Some(explicit_hits) = resolve_explicit_paths(&cli.terms) {
                // `where here /usr/share/windows-resources/binaries/nc64.exe` (1 or more explicit paths!)
                let all_indices: Vec<usize> = (1..=explicit_hits.len()).collect();
                prompt_and_transfer(
                    &explicit_hits,
                    Some(all_indices),
                    &cwd,
                    cli.transfer,
                    cli.rename_to.as_deref(),
                    cli.auto_yes,
                    color,
                )
            } else if cli
                .terms
                .iter()
                .all(|t| t.starts_with('/') || t.starts_with("./") || t.starts_with("../") || t.starts_with("~/"))
            {
                // Looks like an explicit path that does NOT exist -> give a clear error instead of confusing search
                Err(format!(
                    "Path not found: '{}'. Run 'where {}' to locate it first.",
                    cli.terms[0],
                    Path::new(&cli.terms[0])
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&cli.terms[0])
                ))
            } else if let Some(indices) = all_terms_are_indices(&cli.terms) {
                // `where here 2` or `where here 1 3` -> pick from last `where` results
                match load_results() {
                    Ok(saved) => {
                        let hits = hydrate_hits(&saved.paths);
                        if hits.is_empty() {
                            Err("Last 'where' search has no valid files. Run 'where <name>' first.".to_string())
                        } else {
                            prompt_and_transfer(
                                &hits,
                                Some(indices),
                                &cwd,
                                cli.transfer,
                                cli.rename_to.as_deref(),
                                cli.auto_yes,
                                color,
                            )
                        }
                    }
                    Err(_) => Err("No recent 'where' results to pick from. Run 'where <name>' first.".to_string()),
                }
            } else {
                // One-shot `where here nc64.exe` -> search AND immediately prompt to bring here!
                match run_search_flow(&cli, &cwd, false, color) {
                    Ok(hits) => prompt_and_transfer(
                        &hits,
                        None,
                        &cwd,
                        cli.transfer,
                        cli.rename_to.as_deref(),
                        cli.auto_yes,
                        color,
                    ),
                    Err(e) => Err(e),
                }
            }
        }
    };

    if let Err(e) = res {
        eprintln!("{} {}", rgb_bold(TN_RED, "error:", color), e);
        process::exit(1);
    }
}
