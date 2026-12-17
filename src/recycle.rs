//! The Samba recycle bin: `<recycle_dir>/<user>/<original path>` (keeptree),
//! with `Copy #N of <name>` for repeat deletes (versions) and atime = deletion
//! time (recycle:touch).

use crate::{listing::Kind, paths::RelPath};
use regex::Regex;
use std::{
    fs,
    path::Path,
    sync::LazyLock,
    time::SystemTime,
};

static COPY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^Copy #(\d+) of (.+)$").unwrap());

/// "Copy #2 of notes.txt" -> ("notes.txt", Some(2)); "notes.txt" -> ("notes.txt", None).
pub fn parse_copy_name(name: &str) -> (&str, Option<u32>) {
    match COPY_RE.captures(name) {
        Some(c) => match c[1].parse() {
            Ok(n) => (c.get(2).unwrap().as_str(), Some(n)),
            Err(_) => (name, None),
        },
        None => (name, None),
    }
}

/// Maps a bin path relative to `recycle_dir` ("<user>/a/b/Copy #1 of f") to the
/// user and the original path relative to the NAS root ("a/b/f").
pub fn original_of(bin_rel: &RelPath) -> Option<(String, RelPath)> {
    let comps: Vec<&str> = bin_rel.components().collect();
    if comps.len() < 2 {
        return None;
    }
    let user = comps[0].to_owned();
    let mut rest: Vec<&str> = comps[1..].to_vec();
    let last = rest.pop()?;
    let (base, _) = parse_copy_name(last);
    rest.push(base);
    let original = RelPath::parse(&rest.join("/"), true).ok()?;
    Some((user, original))
}

#[derive(Debug, Clone)]
pub struct BinItem {
    /// Relative to recycle_dir, starting with the user folder.
    pub bin_path: String,
    pub user: String,
    /// Original location relative to the NAS root.
    pub original: String,
    pub version: Option<u32>,
    pub kind: Kind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    /// atime, set by Samba when the item went into the bin.
    pub deleted: Option<SystemTime>,
}

/// Lists everything in the bin (files, links; folders only as structure).
/// Stops after `max` items and reports truncation.
pub fn list(recycle_dir: &Path, max: usize) -> std::io::Result<(Vec<BinItem>, bool)> {
    let mut out = Vec::new();
    let mut truncated = false;
    let mut users: Vec<_> = fs::read_dir(recycle_dir)?.flatten().collect();
    users.sort_by_key(|e| e.file_name());
    for u in users {
        let Ok(user) = u.file_name().into_string() else { continue };
        if !u.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let mut stack = vec![(u.path(), user.clone())];
        while let Some((dir, rel)) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let Ok(name) = e.file_name().into_string() else { continue };
                let Ok(m) = e.metadata() else { continue }; // lstat
                let child_rel = format!("{rel}/{name}");
                let ft = m.file_type();
                if ft.is_dir() {
                    stack.push((e.path(), child_rel));
                    continue;
                }
                if out.len() >= max {
                    truncated = true;
                    break;
                }
                let Ok(bin_rel) = RelPath::parse(&child_rel, false) else { continue };
                let Some((user, original)) = original_of(&bin_rel) else { continue };
                let kind = if ft.is_symlink() {
                    Kind::Symlink
                } else if ft.is_file() {
                    Kind::File
                } else {
                    Kind::Other
                };
                out.push(BinItem {
                    bin_path: child_rel,
                    user,
                    original: original.as_str().to_owned(),
                    version: parse_copy_name(&name).1,
                    kind,
                    size: if ft.is_file() { m.len() } else { 0 },
                    mtime: m.modified().ok(),
                    deleted: m.accessed().ok(),
                });
            }
        }
    }
    out.sort_by(|a, b| b.deleted.cmp(&a.deleted).then_with(|| a.bin_path.cmp(&b.bin_path)));
    Ok((out, truncated))
}

/// Refuses to treat a misconfigured `recycle_dir` as a bin to delete from: it
/// must not be the NAS root, an ancestor of it, or contain the snapshots.
pub fn deletable_bin(recycle_dir: &Path, nas_root: &Path, snapshot_dir: &Path) -> Result<(), String> {
    if recycle_dir.parent().is_none() || nas_root.starts_with(recycle_dir) || snapshot_dir.starts_with(recycle_dir) {
        return Err(format!(
            "recycle_dir {} contains the NAS or its snapshots; refusing to delete anything from it",
            recycle_dir.display()
        ));
    }
    Ok(())
}

/// Permanently deletes one bin item (a file or symlink, never a folder) and
/// then removes the folders it leaves empty, up to but not including the user
/// folder. `bin_rel` must be `<user>/<path>`. Never follows symlinks.
/// Returns the size freed.
pub fn delete_item(recycle_dir: &Path, bin_rel: &RelPath) -> std::io::Result<u64> {
    let bad = |m: &str| std::io::Error::other(m.to_owned());
    if bin_rel.components().count() < 2 {
        return Err(bad("not a recycle-bin item"));
    }
    let parent_rel = bin_rel.parent().ok_or_else(|| bad("not a recycle-bin item"))?;
    let parent = crate::paths::resolve(recycle_dir, &parent_rel).map_err(|e| bad(&e.to_string()))?;
    if !parent.exists {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "no longer in the recycle bin"));
    }
    let path = parent.path.join(bin_rel.file_name().unwrap_or_default());
    let m = fs::symlink_metadata(&path)?;
    if m.is_dir() {
        return Err(bad("folders are not deleted directly; delete the files in them"));
    }
    let size = if m.is_file() { m.len() } else { 0 };
    fs::remove_file(&path)?;
    // Tidy up, like recycle-clean does: drop now-empty folders below the user folder.
    let mut dir = parent_rel;
    while dir.components().count() >= 2 {
        if fs::remove_dir(recycle_dir.join(dir.as_str())).is_err() {
            break; // not empty (or gone): stop
        }
        dir = match dir.parent() {
            Some(p) => p,
            None => break,
        };
    }
    Ok(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_names() {
        assert_eq!(parse_copy_name("Copy #1 of notes.txt"), ("notes.txt", Some(1)));
        assert_eq!(parse_copy_name("Copy #12 of a b.mkv"), ("a b.mkv", Some(12)));
        assert_eq!(parse_copy_name("notes.txt"), ("notes.txt", None));
        assert_eq!(parse_copy_name("Copy #x of y"), ("Copy #x of y", None));
        assert_eq!(parse_copy_name("Copy #99999999999 of y"), ("Copy #99999999999 of y", None));
    }

    #[test]
    fn original_paths() {
        let r = |s| RelPath::parse(s, false).unwrap();
        let (u, o) = original_of(&r("pthompson13/Projects/Archive/Copy #1 of notes.txt")).unwrap();
        assert_eq!((u.as_str(), o.as_str()), ("pthompson13", "Projects/Archive/notes.txt"));
        let (_, o) = original_of(&r("pthompson13/README-WINDOWS.txt")).unwrap();
        assert_eq!(o.as_str(), "README-WINDOWS.txt");
        assert!(original_of(&r("pthompson13")).is_none());
        // Never maps into the hidden folders.
        assert!(original_of(&r("pthompson13/.zfs/x")).is_none());
    }

    #[test]
    fn lists_fixture_like_bin() {
        let dir = std::env::temp_dir().join(format!("anamnesis-bintest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pat/a")).unwrap();
        fs::write(dir.join("pat/a/f.txt"), "1").unwrap();
        fs::write(dir.join("pat/a/Copy #1 of f.txt"), "22").unwrap();
        fs::write(dir.join("stray-file"), "").unwrap(); // not a user folder: ignored
        let (items, trunc) = list(&dir, 100).unwrap();
        assert!(!trunc);
        let mut got: Vec<_> = items.iter().map(|i| (i.bin_path.as_str(), i.original.as_str(), i.version)).collect();
        got.sort();
        assert_eq!(got, [("pat/a/Copy #1 of f.txt", "a/f.txt", Some(1)), ("pat/a/f.txt", "a/f.txt", None)]);
        let (items, trunc) = list(&dir, 1).unwrap();
        assert_eq!((items.len(), trunc), (1, true));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn delete_items_safely() {
        let dir = std::env::temp_dir().join(format!("anamnesis-bindel-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        fs::create_dir_all(bin.join("pat/a/b")).unwrap();
        fs::create_dir_all(bin.join("pat/keep")).unwrap();
        fs::write(bin.join("pat/a/b/big.mkv"), "12345").unwrap();
        fs::write(bin.join("pat/keep/x"), "1").unwrap();
        fs::create_dir_all(dir.join("outside")).unwrap();
        fs::write(dir.join("outside/precious"), "p").unwrap();
        std::os::unix::fs::symlink(dir.join("outside"), bin.join("pat/link")).unwrap();
        let r = |s: &str| RelPath::parse(s, false).unwrap();

        assert_eq!(delete_item(&bin, &r("pat/a/b/big.mkv")).unwrap(), 5);
        assert!(!bin.join("pat/a").exists(), "empty folders are tidied away");
        assert!(bin.join("pat").is_dir(), "the user folder stays");
        // A symlink item is removed itself; what it points at is untouched.
        assert_eq!(delete_item(&bin, &r("pat/link")).unwrap(), 0);
        assert!(dir.join("outside/precious").exists());
        // Never through a symlink, never a folder, never the user folder.
        std::os::unix::fs::symlink(dir.join("outside"), bin.join("pat/link2")).unwrap();
        assert!(delete_item(&bin, &r("pat/link2/precious")).is_err());
        assert!(dir.join("outside/precious").exists());
        assert!(delete_item(&bin, &r("pat/keep")).is_err());
        assert!(delete_item(&bin, &r("pat")).is_err());
        assert!(bin.join("pat/keep/x").exists());

        assert!(deletable_bin(&bin, &dir.join("nas"), &dir.join("nas/.zfs/snapshot")).is_ok());
        assert!(deletable_bin(Path::new("/NAS"), Path::new("/NAS"), Path::new("/NAS/.zfs/snapshot")).is_err());
        assert!(deletable_bin(Path::new("/"), Path::new("/NAS"), Path::new("/NAS/.zfs/snapshot")).is_err());
        assert!(deletable_bin(Path::new("/NAS/.zfs"), Path::new("/x"), Path::new("/NAS/.zfs/snapshot")).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
