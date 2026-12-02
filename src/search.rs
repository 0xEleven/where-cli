use crate::index::{now_unix, LoadedIndex, KIND_DIR, KIND_FILE, KIND_SYMLINK};
use std::ffi::OsStr;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::thread;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindFilter {
    Any,
    FilesOnly,
    DirsOnly,
}

impl KindFilter {
    pub fn next(self) -> Self {
        match self {
            KindFilter::Any => KindFilter::FilesOnly,
            KindFilter::FilesOnly => KindFilter::DirsOnly,
            KindFilter::DirsOnly => KindFilter::Any,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            KindFilter::Any => "All",
            KindFilter::FilesOnly => "Files",
            KindFilter::DirsOnly => "Dirs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortBy {
    Score,
    Size,
    Date,
    Name,
}

impl SortBy {
    pub fn next(self) -> Self {
        match self {
            SortBy::Score => SortBy::Size,
            SortBy::Size => SortBy::Date,
            SortBy::Date => SortBy::Name,
            SortBy::Name => SortBy::Score,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SortBy::Score => "Best",
            SortBy::Size => "Size",
            SortBy::Date => "Date",
            SortBy::Name => "Name",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub terms: Vec<String>,
    pub case_sensitive: Option<bool>,
    pub kind: KindFilter,
    pub ext: Option<String>,
    pub root: Option<PathBuf>,
    pub limit: usize,
    pub sort: SortBy,
    pub reverse: bool,
    pub include_hidden: bool,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    pub newer_than_secs: Option<i64>, // unix timestamp cutoff
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            terms: Vec::new(),
            case_sensitive: None,
            kind: KindFilter::Any,
            ext: None,
            root: None,
            limit: 30,
            sort: SortBy::Score,
            reverse: false,
            include_hidden: false,
            min_size: None,
            max_size: None,
            newer_than_secs: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: PathBuf,
    pub name: String,
    pub dir: String,
    pub mode: u32,
    pub size: u64,
    pub mtime: i64,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub is_exec: bool,
    pub symlink_target: Option<String>,
    pub score: i32,
}

#[derive(Debug)]
pub struct SearchOutput {
    pub hits: Vec<SearchHit>,
    pub total_matches: usize,
    pub highlight_terms: Vec<String>,
    pub effective_case_sensitive: bool,
}

struct CompiledTerm {
    bytes: Vec<u8>,
    lower: Vec<u8>,
    has_slash: bool,
    is_glob: bool,
    negated: bool,
}

const LOWER_LUT: [u8; 256] = {
    let mut lut = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        lut[i] = if i >= b'A' as usize && i <= b'Z' as usize {
            (i as u8) + 32
        } else {
            i as u8
        };
        i += 1;
    }
    lut
};

#[inline(always)]
fn to_ascii_lower(s: &[u8]) -> Vec<u8> {
    s.iter().map(|&b| LOWER_LUT[b as usize]).collect()
}

#[inline(always)]
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    let nlen = needle.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle[0];
    let last_start = haystack.len() - nlen;
    let mut i = 0;
    while i <= last_start {
        if haystack[i] == first && &haystack[i..i + nlen] == needle {
            return true;
        }
        i += 1;
    }
    false
}

#[inline(always)]
fn contains_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let nlen = needle_lower.len();
    if nlen == 0 {
        return true;
    }
    if nlen > haystack.len() {
        return false;
    }
    let first = needle_lower[0];
    let last_start = haystack.len() - nlen;
    let mut i = 0;
    while i <= last_start {
        if LOWER_LUT[haystack[i] as usize] == first {
            let mut j = 1;
            while j < nlen && LOWER_LUT[haystack[i + j] as usize] == needle_lower[j] {
                j += 1;
            }
            if j == nlen {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[inline(always)]
fn starts_with_ascii_ci(haystack: &[u8], prefix_lower: &[u8]) -> bool {
    if prefix_lower.len() > haystack.len() {
        return false;
    }
    for i in 0..prefix_lower.len() {
        if LOWER_LUT[haystack[i] as usize] != prefix_lower[i] {
            return false;
        }
    }
    true
}

#[inline(always)]
fn eq_ascii_ci(a: &[u8], b_lower: &[u8]) -> bool {
    if a.len() != b_lower.len() {
        return false;
    }
    for i in 0..a.len() {
        if LOWER_LUT[a[i] as usize] != b_lower[i] {
            return false;
        }
    }
    true
}

fn glob_match(pattern: &[u8], text: &[u8], case_sensitive: bool) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while t < text.len() {
        let tc = if case_sensitive {
            text[t]
        } else {
            LOWER_LUT[text[t] as usize]
        };
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == tc) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star_p = Some(p);
            p += 1;
            star_t = t;
        } else if let Some(sp) = star_p {
            p = sp + 1;
            star_t += 1;
            t = star_t;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

#[inline]
fn is_noisy_path(path: &[u8]) -> bool {
    const NOISY: &[&[u8]] = &[
        b"/.cache/",
        b"/node_modules/",
        b"/.git/",
        b"/__pycache__/",
        b"/target/debug/",
        b"/target/release/deps/",
        b"/.local/share/Trash/",
        b"/.cargo/registry/",
        b"/.npm/",
        b"/.mozilla/",
    ];
    for pat in NOISY {
        if contains_bytes(path, pat) {
            return true;
        }
    }
    false
}

#[inline]
fn has_hidden_segment(slice: &[u8]) -> bool {
    if slice.starts_with(b".") {
        return true;
    }
    contains_bytes(slice, b"/.")
}

/// Parse human size strings like `10mb`, `1.5gb`, `500m`, `2g` (defaults to MB if bare number!)
pub fn parse_size_spec(s: &str) -> Option<u64> {
    let lower = s.trim().to_ascii_lowercase();
    let (num_str, mult) = if let Some(n) = lower.strip_suffix("gb") {
        (n, 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = lower.strip_suffix('g') {
        (n, 1024.0 * 1024.0 * 1024.0)
    } else if let Some(n) = lower.strip_suffix("mb") {
        (n, 1024.0 * 1024.0)
    } else if let Some(n) = lower.strip_suffix('m') {
        (n, 1024.0 * 1024.0)
    } else if let Some(n) = lower.strip_suffix("kb") {
        (n, 1024.0)
    } else if let Some(n) = lower.strip_suffix('k') {
        (n, 1024.0)
    } else if let Some(n) = lower.strip_suffix('b') {
        (n, 1.0)
    } else {
        (lower.as_str(), 1024.0 * 1024.0) // default MB
    };
    let val: f64 = num_str.trim().parse().ok()?;
    if val < 0.0 {
        return None;
    }
    Some((val * mult) as u64)
}

/// Parse date-modified specs like `today`, `24h`, `7d`, `2w`, `1m` -> unix timestamp cutoff.
pub fn parse_newer_spec(s: &str) -> Option<i64> {
    let now = now_unix();
    let lower = s.trim().to_ascii_lowercase();
    if lower == "today" || lower == "1d" {
        return Some(now - 86_400);
    }
    if lower == "week" || lower == "7d" {
        return Some(now - 7 * 86_400);
    }
    if lower == "month" || lower == "30d" {
        return Some(now - 30 * 86_400);
    }
    if let Some(n) = lower.strip_suffix('h') {
        let h: i64 = n.parse().ok()?;
        return Some(now - h * 3600);
    }
    if let Some(n) = lower.strip_suffix('d') {
        let d: i64 = n.parse().ok()?;
        return Some(now - d * 86_400);
    }
    if let Some(n) = lower.strip_suffix('w') {
        let w: i64 = n.parse().ok()?;
        return Some(now - w * 7 * 86_400);
    }
    if let Some(n) = lower.strip_suffix('m') {
        let m: i64 = n.parse().ok()?;
        return Some(now - m * 60);
    }
    None
}

struct EffectiveQuery {
    terms: Vec<CompiledTerm>,
    highlight_terms: Vec<String>,
    case_sensitive: bool,
    kind: KindFilter,
    ext_dot_lower: Option<Vec<u8>>,
    root_bytes: Option<Vec<u8>>,
    min_size: Option<u64>,
    max_size: Option<u64>,
    newer_than: Option<i64>,
    include_hidden: bool,
    user_wants_dot: bool,
}

fn compile_query(opts: &SearchOptions, home: &str) -> EffectiveQuery {
    let mut raw_terms = Vec::new();
    let mut highlight_terms = Vec::new();
    let mut kind = opts.kind;
    let mut ext = opts.ext.clone();
    let mut root = opts.root.clone();
    let mut min_size = opts.min_size;
    let mut max_size = opts.max_size;
    let mut newer_than = opts.newer_than_secs;

    // Parse Everything-style inline operators!
    // e.g. `ext:exe`, `size:>100mb`, `dm:7d`, `type:dir`, `in:/usr`, `!target`
    for tok in &opts.terms {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let lower = t.to_ascii_lowercase();
        if let Some(val) = lower.strip_prefix("ext:") {
            if !val.is_empty() {
                ext = Some(val.to_string());
                continue;
            }
        }
        if let Some(val) = lower.strip_prefix("type:") {
            match val {
                "f" | "file" | "files" => {
                    kind = KindFilter::FilesOnly;
                    continue;
                }
                "d" | "dir" | "dirs" | "folder" => {
                    kind = KindFilter::DirsOnly;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(val) = lower.strip_prefix("size:") {
            if let Some(rest) = val.strip_prefix(">=").or_else(|| val.strip_prefix('>')) {
                if let Some(bytes) = parse_size_spec(rest) {
                    min_size = Some(bytes);
                    continue;
                }
            } else if let Some(rest) = val.strip_prefix("<=").or_else(|| val.strip_prefix('<')) {
                if let Some(bytes) = parse_size_spec(rest) {
                    max_size = Some(bytes);
                    continue;
                }
            }
        }
        if let Some(val) = lower.strip_prefix("dm:").or_else(|| lower.strip_prefix("date:")) {
            if let Some(cutoff) = parse_newer_spec(val) {
                newer_than = Some(cutoff);
                continue;
            }
        }
        if t.len() > 3 && lower.starts_with("in:") {
            let raw_dir = &t[3..];
            let expanded = if let Some(rest) = raw_dir.strip_prefix("~/") {
                format!("{}/{}", home, rest)
            } else if raw_dir == "~" {
                home.to_string()
            } else {
                raw_dir.to_string()
            };
            root = Some(PathBuf::from(expanded));
            continue;
        }
        raw_terms.push(t.to_string());
    }

    let case_sensitive = match opts.case_sensitive {
        Some(v) => v,
        None => raw_terms
            .iter()
            .any(|t| t.trim_start_matches('!').bytes().any(|b| b.is_ascii_uppercase())),
    };

    let mut compiled = Vec::with_capacity(raw_terms.len());
    for t in raw_terms {
        let (negated, actual) = if let Some(rest) = t.strip_prefix('!') {
            if !rest.is_empty() {
                (true, rest.to_string())
            } else {
                (false, t)
            }
        } else {
            (false, t)
        };
        if !negated {
            highlight_terms.push(actual.clone());
        }
        let bytes = actual.into_bytes();
        let lower = to_ascii_lower(&bytes);
        let has_slash = bytes.contains(&b'/');
        let is_glob = bytes.contains(&b'*') || bytes.contains(&b'?');
        compiled.push(CompiledTerm {
            bytes,
            lower,
            has_slash,
            is_glob,
            negated,
        });
    }

    let ext_dot_lower = ext.map(|e| {
        let trimmed = e.trim_start_matches('.');
        let mut v = Vec::with_capacity(trimmed.len() + 1);
        v.push(b'.');
        v.extend(trimmed.bytes().map(|b| LOWER_LUT[b as usize]));
        v
    });

    let root_bytes = root.map(|r| {
        let mut s = r.as_os_str().as_bytes().to_vec();
        while s.len() > 1 && s.ends_with(b"/") {
            s.pop();
        }
        s
    });

    let user_wants_dot = !opts.include_hidden
        && compiled
            .iter()
            .any(|t| !t.negated && (t.bytes.starts_with(b".") || contains_bytes(&t.bytes, b"/.")));

    EffectiveQuery {
        terms: compiled,
        highlight_terms,
        case_sensitive,
        kind,
        ext_dot_lower,
        root_bytes,
        min_size,
        max_size,
        newer_than,
        include_hidden: opts.include_hidden,
        user_wants_dot,
    }
}

fn scan_shard(
    data: &[u8],
    start: usize,
    end: usize,
    q: &EffectiveQuery,
    home_bytes: &[u8],
    cap_per_shard: usize,
) -> (Vec<(i32, usize, usize)>, usize) {
    let mut pos = start;
    let mut out: Vec<(i32, usize, usize)> = Vec::with_capacity(64);
    let mut total_matched = 0usize;

    while pos + 5 <= end {
        let kind = data[pos];
        let name_off = u16::from_le_bytes([data[pos + 1], data[pos + 2]]) as usize;
        let path_len = u16::from_le_bytes([data[pos + 3], data[pos + 4]]) as usize;
        let p_start = pos + 5;
        let p_end = p_start + path_len;
        if p_end > end {
            break;
        }
        pos = p_end;

        match q.kind {
            KindFilter::Any => {}
            KindFilter::FilesOnly => {
                if kind != KIND_FILE && kind != KIND_SYMLINK {
                    continue;
                }
            }
            KindFilter::DirsOnly => {
                if kind != KIND_DIR {
                    continue;
                }
            }
        }

        let path = &data[p_start..p_end];
        let name = if name_off < path.len() {
            &path[name_off..]
        } else {
            path
        };

        if let Some(ref rb) = q.root_bytes {
            if rb.as_slice() != b"/" {
                if !path.starts_with(rb.as_slice()) {
                    continue;
                }
                if path.len() > rb.len() && path[rb.len()] != b'/' {
                    continue;
                }
            }
        }

        if let Some(ref ext) = q.ext_dot_lower {
            if name.len() < ext.len() || !eq_ascii_ci(&name[name.len() - ext.len()..], ext) {
                continue;
            }
        }

        if !q.include_hidden && !q.user_wants_dot && name.starts_with(b".") {
            continue;
        }

        let mut all_matched = true;
        let mut all_in_name = true;
        let mut score: i32 = 0;

        for term in &q.terms {
            let pat = if q.case_sensitive {
                term.bytes.as_slice()
            } else {
                term.lower.as_slice()
            };

            if term.negated {
                let hit = if term.is_glob {
                    glob_match(pat, if term.has_slash { path } else { name }, q.case_sensitive)
                } else if q.case_sensitive {
                    contains_bytes(path, pat)
                } else {
                    contains_ascii_ci(path, pat)
                };
                if hit {
                    all_matched = false;
                    break;
                }
                continue;
            }

            if term.is_glob {
                let target = if term.has_slash { path } else { name };
                if glob_match(pat, target, q.case_sensitive) {
                    score += if term.has_slash { 400 } else { 750 };
                } else {
                    all_matched = false;
                    break;
                }
            } else if term.has_slash {
                all_in_name = false;
                let ok = if q.case_sensitive {
                    contains_bytes(path, pat)
                } else {
                    contains_ascii_ci(path, pat)
                };
                if ok {
                    score += 350;
                } else {
                    all_matched = false;
                    break;
                }
            } else {
                let in_name = if q.case_sensitive {
                    contains_bytes(name, pat)
                } else {
                    contains_ascii_ci(name, pat)
                };
                if in_name {
                    if name == term.bytes.as_slice() {
                        score += 1200;
                    } else if !q.case_sensitive && eq_ascii_ci(name, &term.lower) {
                        score += 1050;
                    } else if (q.case_sensitive && name.starts_with(&term.bytes))
                        || (!q.case_sensitive && starts_with_ascii_ci(name, &term.lower))
                    {
                        score += 780;
                    } else {
                        score += 520;
                    }
                    let ratio = (term.bytes.len() * 150) / name.len().max(1);
                    score += ratio as i32;
                } else {
                    all_in_name = false;
                    let in_path = if q.case_sensitive {
                        contains_bytes(path, pat)
                    } else {
                        contains_ascii_ci(path, pat)
                    };
                    if in_path {
                        score += 180;
                    } else {
                        all_matched = false;
                        break;
                    }
                }
            }
        }

        if !all_matched {
            continue;
        }

        if !q.include_hidden && !q.user_wants_dot {
            let check_slice = if !home_bytes.is_empty() && path.starts_with(home_bytes) {
                &path[home_bytes.len()..]
            } else {
                path
            };
            if has_hidden_segment(check_slice) {
                continue;
            }
        }

        if all_in_name && !q.terms.is_empty() {
            score += 120;
        }

        if !home_bytes.is_empty() && path.starts_with(home_bytes) {
            score += 140;
            if !has_hidden_segment(&path[home_bytes.len()..]) {
                score += 80;
            }
        }
        if is_noisy_path(path) {
            score -= 220;
        }

        let depth = path.iter().filter(|&&b| b == b'/').count() as i32;
        score -= depth * 4;
        if kind == KIND_FILE {
            score += 10;
        }

        total_matched += 1;
        if out.len() < cap_per_shard {
            out.push((score, p_start, p_end));
        } else if score > out[0].0 {
            // Keep higher-scoring items when shard hits cap
            out.push((score, p_start, p_end));
        }
    }

    (out, total_matched)
}

pub fn search_index(index: &LoadedIndex, opts: &SearchOptions) -> SearchOutput {
    let home_str = std::env::var("HOME").unwrap_or_default();
    let home_bytes = home_str.as_bytes();
    let q = compile_query(opts, &home_str);
    let data = index.as_bytes();

    let needs_stat_filter =
        q.min_size.is_some() || q.max_size.is_some() || q.newer_than.is_some();
    let cap_per_shard = if needs_stat_filter || opts.sort != SortBy::Score {
        4000
    } else {
        (opts.limit * 4).max(200)
    };

    let shards = &index.header.shards;
    let mut raw_matches: Vec<(i32, usize, usize)> = Vec::with_capacity(512);
    let mut total_matches = 0usize;

    if shards.len() <= 1 {
        if let Some(&(s, e)) = shards.first() {
            let (m, tot) = scan_shard(data, s, e, &q, home_bytes, cap_per_shard);
            raw_matches = m;
            total_matches = tot;
        }
    } else {
        thread::scope(|scope| {
            let mut handles = Vec::with_capacity(shards.len());
            for &(s, e) in shards {
                let q_ref = &q;
                handles.push(scope.spawn(move || {
                    scan_shard(data, s, e, q_ref, home_bytes, cap_per_shard)
                }));
            }
            for h in handles {
                if let Ok((m, tot)) = h.join() {
                    total_matches += tot;
                    raw_matches.extend(m);
                }
            }
        });
    }

    raw_matches
        .sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| (a.2 - a.1).cmp(&(b.2 - b.1))));

    let stat_cap = if needs_stat_filter {
        raw_matches.len().min(8000)
    } else {
        match opts.sort {
            SortBy::Score => (opts.limit * 3).max(80),
            SortBy::Size | SortBy::Date | SortBy::Name => (opts.limit * 25).max(2000),
        }
    };

    let mut hits = Vec::with_capacity(opts.limit.min(raw_matches.len()));
    let mut stat_filtered_count = 0usize;

    for &(score, p_start, p_end) in raw_matches.iter().take(stat_cap) {
        let path_bytes = &data[p_start..p_end];
        let path = PathBuf::from(OsStr::from_bytes(path_bytes));
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };

        let mode = meta.mode();
        let ft = meta.file_type();
        let is_dir = ft.is_dir();
        let is_symlink = ft.is_symlink();
        let is_exec = !is_dir && !is_symlink && (mode & 0o111 != 0);
        let size = if is_dir { 0 } else { meta.size() };
        let mtime = meta.mtime();

        if let Some(min) = q.min_size {
            if is_dir || size < min {
                continue;
            }
        }
        if let Some(max) = q.max_size {
            if is_dir || size > max {
                continue;
            }
        }
        if let Some(cutoff) = q.newer_than {
            if mtime < cutoff {
                continue;
            }
        }

        stat_filtered_count += 1;

        let symlink_target = if is_symlink {
            fs::read_link(&path)
                .ok()
                .map(|t| t.to_string_lossy().into_owned())
        } else {
            None
        };

        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let dir = path
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_string());

        hits.push(SearchHit {
            path,
            name,
            dir,
            mode,
            size,
            mtime,
            is_dir,
            is_symlink,
            is_exec,
            symlink_target,
            score,
        });

        if !needs_stat_filter && opts.sort == SortBy::Score && !opts.reverse && hits.len() >= opts.limit {
            break;
        }
    }

    match opts.sort {
        SortBy::Score => {
            if opts.reverse {
                hits.reverse();
            }
            hits.truncate(opts.limit);
        }
        SortBy::Size => {
            hits.sort_unstable_by(|a, b| {
                let cmp = b.size.cmp(&a.size).then_with(|| b.score.cmp(&a.score));
                if opts.reverse { cmp.reverse() } else { cmp }
            });
            hits.truncate(opts.limit);
        }
        SortBy::Date => {
            hits.sort_unstable_by(|a, b| {
                let cmp = b.mtime.cmp(&a.mtime).then_with(|| b.score.cmp(&a.score));
                if opts.reverse { cmp.reverse() } else { cmp }
            });
            hits.truncate(opts.limit);
        }
        SortBy::Name => {
            hits.sort_unstable_by(|a, b| {
                let cmp = a.name.to_lowercase().cmp(&b.name.to_lowercase());
                if opts.reverse { cmp.reverse() } else { cmp }
            });
            hits.truncate(opts.limit);
        }
    }

    let final_total = if needs_stat_filter {
        stat_filtered_count
    } else {
        total_matches
    };

    SearchOutput {
        hits,
        total_matches: final_total,
        highlight_terms: q.highlight_terms,
        effective_case_sensitive: q.case_sensitive,
    }
}

pub fn stat_single_path(path: &Path) -> Option<SearchHit> {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = fs::symlink_metadata(&canon).ok()?;
    let mode = meta.mode();
    let ft = meta.file_type();
    let is_dir = ft.is_dir();
    let is_symlink = ft.is_symlink();
    let is_exec = !is_dir && !is_symlink && (mode & 0o111 != 0);
    let symlink_target = if is_symlink {
        fs::read_link(&canon)
            .ok()
            .map(|t| t.to_string_lossy().into_owned())
    } else {
        None
    };
    let name = canon
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| canon.to_string_lossy().into_owned());
    let dir = canon
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());

    Some(SearchHit {
        path: canon,
        name,
        dir,
        mode,
        size: if is_dir { 0 } else { meta.size() },
        mtime: meta.mtime(),
        is_dir,
        is_symlink,
        is_exec,
        symlink_target,
        score: 0,
    })
}

pub fn find_highlight_ranges(
    text: &str,
    terms: &[String],
    case_sensitive: bool,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let t_bytes = text.as_bytes();
    for term in terms {
        if term.is_empty() || term.contains('*') || term.contains('?') || term.contains('/') {
            continue;
        }
        let needle = if case_sensitive {
            term.as_bytes().to_vec()
        } else {
            to_ascii_lower(term.as_bytes())
        };
        if needle.len() > t_bytes.len() {
            continue;
        }
        let mut i = 0;
        while i + needle.len() <= t_bytes.len() {
            let ok = if case_sensitive {
                &t_bytes[i..i + needle.len()] == needle.as_slice()
            } else {
                eq_ascii_ci(&t_bytes[i..i + needle.len()], &needle)
            };
            if ok {
                ranges.push((i, i + needle.len()));
                i += needle.len();
            } else {
                i += 1;
            }
        }
    }
    ranges.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in ranges {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }
    merged
}

pub fn is_in_dir(path: &Path, dir: &Path) -> bool {
    path.parent().map(|p| p == dir).unwrap_or(false)
}
