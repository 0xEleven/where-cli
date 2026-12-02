use crate::index::{cache_dir, now_unix};
use crate::search::SearchHit;
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

pub struct SavedSearch {
    pub query: String,
    pub saved_at: i64,
    pub paths: Vec<PathBuf>,
}

fn state_path() -> PathBuf {
    cache_dir().join("last_results.txt")
}

pub fn save_results(query: &str, hits: &[SearchHit]) -> io::Result<()> {
    let dir = cache_dir();
    fs::create_dir_all(&dir)?;
    let mut out = String::new();
    out.push_str(&format!("{}\t{}\n", now_unix(), query.replace('\n', " ")));
    for h in hits {
        out.push_str(&h.path.to_string_lossy());
        out.push('\n');
    }
    let tmp = dir.join(format!("last_results.{}.tmp", std::process::id()));
    fs::write(&tmp, out)?;
    fs::rename(&tmp, state_path())?;
    Ok(())
}

pub fn load_results() -> io::Result<SavedSearch> {
    let text = fs::read_to_string(state_path())?;
    let mut lines = text.lines();
    let header = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Empty saved state"))?;
    let (ts_str, query) = header.split_once('\t').unwrap_or(("0", ""));
    let saved_at = ts_str.parse::<i64>().unwrap_or(0);
    let paths: Vec<PathBuf> = lines
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    Ok(SavedSearch {
        query: query.to_string(),
        saved_at,
        paths,
    })
}

/// Re-stat saved paths so permissions, size, and mtime are always fresh right before copying.
pub fn hydrate_hits(paths: &[PathBuf]) -> Vec<SearchHit> {
    let mut hits = Vec::with_capacity(paths.len());
    for path in paths {
        let Ok(meta) = fs::symlink_metadata(path) else {
            continue;
        };
        let mode = meta.mode();
        let ft = meta.file_type();
        let is_dir = ft.is_dir();
        let is_symlink = ft.is_symlink();
        let is_exec = !is_dir && !is_symlink && (mode & 0o111 != 0);
        let symlink_target = if is_symlink {
            fs::read_link(path)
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
            path: path.clone(),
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
        });
    }
    hits
}
