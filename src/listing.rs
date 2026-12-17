//! One-level directory listings and the snapshot-vs-live compare.

use std::{collections::BTreeMap, path::Path, time::SystemTime};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    Symlink,
    Other,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Dir => "dir",
            Kind::Symlink => "link",
            Kind::Other => "other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    pub mtime: Option<SystemTime>,
}

#[derive(Debug, Default)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// Entries skipped because their names are not UTF-8.
    pub skipped: usize,
}

/// Lists one directory level without following symlinks. `hide_top` drops
/// `.zfs` / `.recycle` (used at the top of the NAS and of snapshots).
pub fn list_dir(dir: &Path, hide_top: bool) -> std::io::Result<Listing> {
    let mut out = Listing::default();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let Ok(name) = e.file_name().into_string() else {
            out.skipped += 1;
            continue;
        };
        if hide_top && crate::paths::HIDDEN_TOP.contains(&name.as_str()) {
            continue;
        }
        // DirEntry::metadata does not follow symlinks.
        let Ok(m) = e.metadata() else {
            out.skipped += 1;
            continue;
        };
        let ft = m.file_type();
        let kind = if ft.is_symlink() {
            Kind::Symlink
        } else if ft.is_dir() {
            Kind::Dir
        } else if ft.is_file() {
            Kind::File
        } else {
            Kind::Other
        };
        out.entries.push(Entry { name, kind, size: m.len(), mtime: m.modified().ok() });
    }
    out.entries.sort_by(|a, b| {
        (b.kind == Kind::Dir)
            .cmp(&(a.kind == Kind::Dir))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// In the snapshot, missing now. The main use.
    Deleted,
    Changed,
    New,
    Same,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Deleted => "deleted",
            Status::Changed => "changed",
            Status::New => "new",
            Status::Same => "same",
        }
    }
}

#[derive(Debug)]
pub struct DiffRow {
    pub name: String,
    pub status: Status,
    pub snap: Option<Entry>,
    pub live: Option<Entry>,
}

impl DiffRow {
    /// Folder on whichever side has it (both sides, for "same"/"changed" dirs).
    pub fn is_dir(&self) -> bool {
        self.snap.as_ref().or(self.live.as_ref()).is_some_and(|e| e.kind == Kind::Dir)
    }
}

fn entry_differs(s: &Entry, l: &Entry) -> bool {
    if s.kind != l.kind {
        return true;
    }
    match s.kind {
        // Folder mtimes are ignored; differences below are found lazily.
        Kind::Dir => false,
        _ => s.size != l.size || s.mtime != l.mtime,
    }
}

/// Compares one folder level by name.
pub fn compare(snap: &[Entry], live: &[Entry]) -> Vec<DiffRow> {
    let mut map: BTreeMap<&str, (Option<&Entry>, Option<&Entry>)> = BTreeMap::new();
    for e in snap {
        map.entry(&e.name).or_default().0 = Some(e);
    }
    for e in live {
        map.entry(&e.name).or_default().1 = Some(e);
    }
    let mut rows: Vec<DiffRow> = map
        .into_iter()
        .map(|(name, (s, l))| {
            let status = match (s, l) {
                (Some(_), None) => Status::Deleted,
                (None, Some(_)) => Status::New,
                (Some(s), Some(l)) if entry_differs(s, l) => Status::Changed,
                _ => Status::Same,
            };
            DiffRow { name: name.to_owned(), status, snap: s.cloned(), live: l.cloned() }
        })
        .collect();
    rows.sort_by(|a, b| {
        a.status
            .cmp(&b.status)
            .then_with(|| b.is_dir().cmp(&a.is_dir()))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn e(name: &str, kind: Kind, size: u64, t: u64) -> Entry {
        Entry {
            name: name.into(),
            kind,
            size,
            mtime: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(t)),
        }
    }

    #[test]
    fn compare_classifies() {
        let snap = [
            e("gone.mkv", Kind::File, 10, 1),
            e("same.mkv", Kind::File, 10, 1),
            e("resized.srt", Kind::File, 10, 1),
            e("touched.txt", Kind::File, 10, 1),
            e("dir", Kind::Dir, 4096, 1),
            e("was-file", Kind::File, 1, 1),
        ];
        let live = [
            e("same.mkv", Kind::File, 10, 1),
            e("resized.srt", Kind::File, 11, 1),
            e("touched.txt", Kind::File, 10, 2),
            e("dir", Kind::Dir, 4096, 999), // folder mtime ignored
            e("was-file", Kind::Dir, 4096, 1),
            e("fresh.mkv", Kind::File, 5, 5),
        ];
        let got: Vec<_> = compare(&snap, &live).into_iter().map(|r| (r.name, r.status)).collect();
        assert_eq!(
            got,
            [
                ("gone.mkv".into(), Status::Deleted),
                ("resized.srt".into(), Status::Changed),
                ("touched.txt".into(), Status::Changed),
                ("was-file".into(), Status::Changed),
                ("fresh.mkv".into(), Status::New),
                ("dir".into(), Status::Same),
                ("same.mkv".into(), Status::Same),
            ]
        );
    }
}
