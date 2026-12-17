//! The restore engine (HANDOFF section 4). Blocking code, run on the job worker.
//!
//! Rules enforced here:
//! 1. Never overwrite. A taken name gets "<stem> (restored YYYY-MM-DD HH.MM)<.ext>"
//!    next to it; files are created with O_EXCL and moves use RENAME_NOREPLACE,
//!    so even a file appearing mid-restore is not overwritten. Folders merge:
//!    the rule applies per file, and a file that is already there with the same
//!    size and mtime is left alone ("already there").
//! 2. No symlinks are followed: sources and targets are inspected with lstat,
//!    symlinks are recreated as symlinks.
//! 4. Snapshot restore copies, keeps mode and mtime, then checks the size.
//!    Recycle-bin restore renames; across filesystems it copies, verifies,
//!    and only then removes the bin copy.

use crate::paths::RelPath;
use serde::Serialize;
use std::{
    ffi::{CString, OsStr, OsString},
    fs::{self, File, FileTimes, Metadata, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
};

/// Shared with the HTTP side for the progress display.
#[derive(Default)]
pub struct Progress {
    pub bytes_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub files_total: AtomicUsize,
    pub files_done: AtomicUsize,
    pub current: Mutex<String>,
    pub cancel: AtomicBool,
}

const MAX_NOTES: usize = 50;

/// What happened while restoring one selected item (a file or a whole folder).
#[derive(Debug, Default, Clone, Serialize)]
pub struct Tally {
    /// Files and links written (including those written alongside).
    pub restored: usize,
    /// Of those, written next to an existing item under a "(restored …)" name.
    pub alongside: usize,
    /// Already present with the same size and mtime: left alone.
    pub already: usize,
    /// Special files (devices, sockets, fifos) not restored.
    pub skipped: usize,
    pub failed: usize,
    /// Folders re-created on the live side.
    pub folders_created: usize,
    /// Recycle-bin items permanently deleted (delete jobs only).
    pub deleted: usize,
    pub bytes: u64,
    /// Human-readable details: names used alongside, failures. Capped.
    pub notes: Vec<String>,
}

impl Tally {
    fn note(&mut self, s: String) {
        if self.notes.len() < MAX_NOTES {
            self.notes.push(s);
        } else if self.notes.len() == MAX_NOTES {
            self.notes.push("… more not shown".into());
        }
    }
}

fn cancelled() -> io::Error {
    io::Error::other("cancelled")
}

/// `<stem> (restored <stamp>)<.ext>`, plus " #2", " #3"… if that is taken too.
/// Folders and dot-files keep the whole name as the stem.
pub fn alongside_name(target: &Path, stamp: &str, is_dir: bool) -> io::Result<PathBuf> {
    let name = target.file_name().ok_or_else(|| io::Error::other("no file name"))?.as_bytes();
    let dot = if is_dir { None } else { name.iter().rposition(|&b| b == b'.').filter(|&i| i > 0) };
    let (stem, ext) = match dot {
        Some(i) => (&name[..i], &name[i..]),
        None => (name, &b""[..]),
    };
    for n in 1..1000 {
        let tag = if n == 1 { format!(" (restored {stamp})") } else { format!(" (restored {stamp} #{n})") };
        let mut cand = stem.to_vec();
        cand.extend_from_slice(tag.as_bytes());
        cand.extend_from_slice(ext);
        let p = target.with_file_name(OsString::from_vec(cand));
        match fs::symlink_metadata(&p) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(p),
            Err(e) => return Err(e),
            Ok(_) => continue,
        }
    }
    Err(io::Error::other("could not find a free name to restore alongside"))
}

/// rename(2) that fails with AlreadyExists instead of replacing the target.
pub fn rename_noreplace(src: &Path, dst: &Path) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(|_| io::Error::other("NUL in path"));
    let (s, d) = (c(src)?, c(dst)?);
    // SAFETY: valid NUL-terminated paths; renameat2 has no other memory effects.
    let r = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            s.as_ptr(),
            libc::AT_FDCWD,
            d.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if r == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        // Filesystem or kernel without RENAME_NOREPLACE: for non-folders, link()
        // also refuses an existing target; then drop the old name.
        Some(libc::EINVAL) | Some(libc::ENOSYS) => {
            let m = fs::symlink_metadata(src)?;
            if m.is_dir() {
                if fs::symlink_metadata(dst).is_ok() {
                    return Err(io::Error::from(io::ErrorKind::AlreadyExists));
                }
                fs::rename(src, dst)
            } else {
                fs::hard_link(src, dst)?;
                fs::remove_file(src)
            }
        }
        _ => Err(err),
    }
}

/// (files, bytes) below `path`, not following symlinks. For progress totals.
pub fn count(path: &Path, cancel: &AtomicBool) -> (usize, u64) {
    let Ok(m) = fs::symlink_metadata(path) else { return (0, 0) };
    if !m.is_dir() {
        return (1, if m.is_file() { m.len() } else { 0 });
    }
    let mut acc = (0, 0);
    if let Ok(rd) = fs::read_dir(path) {
        for e in rd.flatten() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let (f, b) = count(&e.path(), cancel);
            acc.0 += f;
            acc.1 += b;
        }
    }
    acc
}

pub struct Restorer<'a> {
    progress: &'a Progress,
    /// "2026-12-16 14.05": local time, no colons (Samba clients can't show them).
    stamp: String,
    pub tally: Tally,
}

impl<'a> Restorer<'a> {
    pub fn new(progress: &'a Progress, stamp: String) -> Self {
        Self { progress, stamp, tally: Tally::default() }
    }

    fn check_cancel(&self) -> io::Result<()> {
        if self.progress.cancel.load(Ordering::Relaxed) { Err(cancelled()) } else { Ok(()) }
    }

    fn set_current(&self, p: &Path) {
        *self.progress.current.lock().unwrap() = p.display().to_string();
    }

    fn file_done(&self, bytes_not_copied: u64) {
        self.progress.files_done.fetch_add(1, Ordering::Relaxed);
        self.progress.bytes_done.fetch_add(bytes_not_copied, Ordering::Relaxed);
    }

    /// Makes sure every folder of `parent` exists under `live_root` as a real
    /// folder (not a symlink or file), creating missing ones with the mode of
    /// the matching folder under `mode_root` when there is one.
    fn ensure_parents(&mut self, mode_root: &Path, live_root: &Path, parent: &RelPath) -> io::Result<PathBuf> {
        let mut live = live_root.to_path_buf();
        let mut src = mode_root.to_path_buf();
        for c in parent.components() {
            live.push(c);
            src.push(c);
            match fs::symlink_metadata(&live) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(io::Error::other(format!(
                        "{} exists but is not a folder; restore it elsewhere first",
                        live.display()
                    )));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    match fs::create_dir(&live) {
                        Ok(()) => {
                            self.tally.folders_created += 1;
                            self.tally.note(format!("re-created folder {}", live.display()));
                            if let Ok(sm) = fs::symlink_metadata(&src)
                                && sm.is_dir()
                            {
                                let _ = fs::set_permissions(&live, Permissions::from_mode(sm.mode() & 0o7777));
                            }
                        }
                        // Someone made it meanwhile: fine if it is a folder.
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                            if !fs::symlink_metadata(&live)?.is_dir() {
                                return Err(io::Error::other(format!("{} is not a folder", live.display())));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(live)
    }

    /// Restores `rel` from a snapshot root to the same place under `nas_root`.
    /// Returns where the top-level item ended up.
    pub fn from_snapshot(&mut self, snap_root: &Path, nas_root: &Path, rel: &RelPath) -> io::Result<PathBuf> {
        let parent = rel.parent().ok_or_else(|| io::Error::other("cannot restore the whole NAS"))?;
        let name = rel.file_name().unwrap_or_default();
        // Source chain must not pass through symlinks (the item itself may be one).
        let src_parent = crate::paths::resolve(snap_root, &parent).map_err(io::Error::other)?;
        if !src_parent.exists {
            return Err(io::Error::other("not in this snapshot"));
        }
        let src = src_parent.path.join(name);
        let sm = fs::symlink_metadata(&src)?;
        let live_parent = self.ensure_parents(snap_root, nas_root, &parent)?;
        self.copy_any(&src, &sm, &live_parent.join(name))
    }

    /// Restores one recycle-bin entry (`bin_root` = the `.recycle/<user>` folder)
    /// to `original` under `nas_root`, by moving it.
    pub fn from_recycle(
        &mut self,
        bin_root: &Path,
        bin_rel: &RelPath,
        nas_root: &Path,
        original: &RelPath,
    ) -> io::Result<PathBuf> {
        let src = crate::paths::resolve(bin_root, bin_rel).or_else(|e| match e {
            // The bin entry itself may be a symlink; its folders may not.
            crate::paths::PathError::Symlink(p) if p == bin_rel.as_str() => {
                Ok(crate::paths::Resolved { path: bin_root.join(bin_rel.as_str()), exists: true })
            }
            e => Err(e),
        });
        let src = src.map_err(io::Error::other)?;
        let sm = fs::symlink_metadata(&src.path)?;
        let parent = original.parent().ok_or_else(|| io::Error::other("bad original path"))?;
        // keeptree: the bin mirrors the NAS folders, so missing live folders take their modes from it.
        let live_parent = self.ensure_parents(bin_root, nas_root, &parent)?;
        let target = live_parent.join(original.file_name().unwrap_or_default());
        self.set_current(&src.path);
        let size = if sm.is_file() { sm.len() } else if sm.is_dir() { count(&src.path, &self.progress.cancel).1 } else { 0 };
        let mut dst = target.clone();
        for attempt in 0..3 {
            if fs::symlink_metadata(&dst).is_ok() {
                dst = alongside_name(&target, &self.stamp, sm.is_dir())?;
            }
            match rename_noreplace(&src.path, &dst) {
                Ok(()) => {
                    self.count_restored(&target, &dst);
                    self.tally.bytes += size;
                    self.file_done(size);
                    return Ok(dst);
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempt < 2 => continue,
                Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                    // Different filesystem: copy, verify, then remove the bin copy.
                    let out = self.copy_any(&src.path, &sm, &target)?;
                    if self.tally.failed == 0 {
                        if sm.is_dir() { fs::remove_dir_all(&src.path)? } else { fs::remove_file(&src.path)? }
                    }
                    return Ok(out);
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("target name kept being taken"))
    }

    fn count_restored(&mut self, wanted: &Path, used: &Path) {
        self.tally.restored += 1;
        if wanted != used {
            self.tally.alongside += 1;
            self.tally.note(format!(
                "{} already exists; restored as \"{}\"",
                wanted.display(),
                used.file_name().unwrap_or(OsStr::new("")).to_string_lossy()
            ));
        }
    }

    fn copy_any(&mut self, src: &Path, sm: &Metadata, target: &Path) -> io::Result<PathBuf> {
        self.check_cancel()?;
        let ft = sm.file_type();
        if ft.is_dir() {
            self.copy_dir(src, sm, target)
        } else if ft.is_file() {
            self.copy_file(src, sm, target)
        } else if ft.is_symlink() {
            self.copy_symlink(src, target)
        } else {
            self.tally.skipped += 1;
            self.tally.note(format!("{} is a special file; not restored", src.display()));
            self.file_done(0);
            Ok(target.to_path_buf())
        }
    }

    fn copy_file(&mut self, src: &Path, sm: &Metadata, target: &Path) -> io::Result<PathBuf> {
        self.set_current(src);
        let mut dst = match fs::symlink_metadata(target) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => target.to_path_buf(),
            Err(e) => return Err(e),
            Ok(tm) => {
                if tm.is_file() && tm.len() == sm.len() && tm.modified().ok() == sm.modified().ok() {
                    self.tally.already += 1;
                    self.file_done(sm.len());
                    return Ok(target.to_path_buf());
                }
                alongside_name(target, &self.stamp, false)?
            }
        };
        let mut tries = 0;
        loop {
            match self.copy_contents(src, sm, &dst) {
                Ok(n) => {
                    self.count_restored(target, &dst);
                    self.tally.bytes += n;
                    self.progress.files_done.fetch_add(1, Ordering::Relaxed);
                    return Ok(dst);
                }
                // The name was taken between our check and create: pick another.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 3 => {
                    tries += 1;
                    dst = alongside_name(target, &self.stamp, false)?;
                }
                Err(e) => {
                    if e.kind() != io::ErrorKind::AlreadyExists {
                        // Our own partial file: created with O_EXCL, so it is ours to remove.
                        let _ = fs::remove_file(&dst);
                    }
                    if self.progress.cancel.load(Ordering::Relaxed) {
                        return Err(cancelled());
                    }
                    self.tally.failed += 1;
                    self.tally.note(format!("failed: {}: {e}", src.display()));
                    self.progress.files_done.fetch_add(1, Ordering::Relaxed);
                    return Ok(dst);
                }
            }
        }
    }

    /// Copies bytes into a newly created `dst` (O_EXCL), then mode, times, size check.
    fn copy_contents(&self, src: &Path, sm: &Metadata, dst: &Path) -> io::Result<u64> {
        let mut input = File::open(src)?;
        let mut out = OpenOptions::new().write(true).create_new(true).mode(0o600).open(dst)?;
        let mut buf = vec![0u8; 1 << 20];
        let mut n: u64 = 0;
        loop {
            self.check_cancel()?;
            let r = input.read(&mut buf)?;
            if r == 0 {
                break;
            }
            out.write_all(&buf[..r])?;
            n += r as u64;
            self.progress.bytes_done.fetch_add(r as u64, Ordering::Relaxed);
        }
        out.sync_all()?;
        out.set_permissions(Permissions::from_mode(sm.mode() & 0o7777))?;
        out.set_times(FileTimes::new().set_modified(sm.modified()?).set_accessed(sm.accessed()?))?;
        drop(out);
        let written = fs::symlink_metadata(dst)?.len();
        if n != sm.len() || written != sm.len() {
            return Err(io::Error::other(format!(
                "size check failed (expected {}, wrote {written})",
                sm.len()
            )));
        }
        Ok(n)
    }

    fn copy_symlink(&mut self, src: &Path, target: &Path) -> io::Result<PathBuf> {
        let link = fs::read_link(src)?;
        let dst = if fs::symlink_metadata(target).is_ok() {
            if fs::read_link(target).ok().as_deref() == Some(link.as_path()) {
                self.tally.already += 1;
                self.file_done(0);
                return Ok(target.to_path_buf());
            }
            alongside_name(target, &self.stamp, false)?
        } else {
            target.to_path_buf()
        };
        match symlink(&link, &dst) {
            Ok(()) => {
                self.count_restored(target, &dst);
            }
            Err(e) => {
                self.tally.failed += 1;
                self.tally.note(format!("failed: {}: {e}", src.display()));
            }
        }
        self.file_done(0);
        Ok(dst)
    }

    fn copy_dir(&mut self, src: &Path, sm: &Metadata, target: &Path) -> io::Result<PathBuf> {
        let (dst, created) = match fs::symlink_metadata(target) {
            Ok(m) if m.is_dir() => (target.to_path_buf(), false),
            Ok(_) => {
                let alt = alongside_name(target, &self.stamp, true)?;
                fs::create_dir(&alt)?;
                self.tally.note(format!(
                    "{} exists and is not a folder; folder restored as \"{}\"",
                    target.display(),
                    alt.file_name().unwrap_or_default().to_string_lossy()
                ));
                (alt, true)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => match fs::create_dir(target) {
                Ok(()) => (target.to_path_buf(), true),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(target)?.is_dir() => {
                    (target.to_path_buf(), false)
                }
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
        };
        if created {
            self.tally.folders_created += 1;
        }
        let mut entries: Vec<_> = fs::read_dir(src)?.collect::<Result<_, _>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            self.check_cancel()?;
            let m = e.metadata()?; // does not follow symlinks
            self.copy_any(&e.path(), &m, &dst.join(e.file_name()))?;
        }
        if created {
            let _ = fs::set_permissions(&dst, Permissions::from_mode(sm.mode() & 0o7777));
            if let (Ok(f), Ok(mt)) = (File::open(&dst), sm.modified()) {
                let _ = f.set_times(FileTimes::new().set_modified(mt));
            }
        }
        Ok(dst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("anamnesis-restore-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&p);
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write(p: &Path, s: &str, age_secs: u64) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, s).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
    }

    fn rel(s: &str) -> RelPath {
        RelPath::parse(s, true).unwrap()
    }

    #[test]
    fn alongside_names() {
        let t = TempDir::new("names");
        let f = t.0.join("The Expanse - S02E04.mkv");
        let a = alongside_name(&f, "2026-12-16 14.05", false).unwrap();
        assert_eq!(a.file_name().unwrap(), "The Expanse - S02E04 (restored 2026-12-16 14.05).mkv");
        fs::write(&a, "").unwrap();
        let b = alongside_name(&f, "2026-12-16 14.05", false).unwrap();
        assert_eq!(b.file_name().unwrap(), "The Expanse - S02E04 (restored 2026-12-16 14.05 #2).mkv");
        let d = alongside_name(&t.0.join("Season 02"), "X", true).unwrap();
        assert_eq!(d.file_name().unwrap(), "Season 02 (restored X)");
        let dot = alongside_name(&t.0.join(".bashrc"), "X", false).unwrap();
        assert_eq!(dot.file_name().unwrap(), ".bashrc (restored X)");
        let dotdir = alongside_name(&t.0.join("v1.2"), "X", true).unwrap();
        assert_eq!(dotdir.file_name().unwrap(), "v1.2 (restored X)");
    }

    #[test]
    fn snapshot_file_restore_never_overwrites() {
        let t = TempDir::new("snapfile");
        let (snap, nas) = (t.0.join("snap"), t.0.join("nas"));
        write(&snap.join("a/b/ep.mkv"), "old episode", 1000);
        fs::create_dir_all(&nas).unwrap();
        let p = Progress::default();

        // Deleted (and its folders too): restored in place, folders re-created, mtime kept.
        let mut r = Restorer::new(&p, "S".into());
        let out = r.from_snapshot(&snap, &nas, &rel("a/b/ep.mkv")).unwrap();
        assert_eq!(out, nas.join("a/b/ep.mkv"));
        assert_eq!(fs::read_to_string(&out).unwrap(), "old episode");
        assert_eq!(
            fs::metadata(&out).unwrap().modified().unwrap(),
            fs::metadata(snap.join("a/b/ep.mkv")).unwrap().modified().unwrap()
        );
        assert_eq!((r.tally.restored, r.tally.folders_created), (1, 2));

        // Same again: already there, untouched.
        let mut r = Restorer::new(&p, "S".into());
        r.from_snapshot(&snap, &nas, &rel("a/b/ep.mkv")).unwrap();
        assert_eq!((r.tally.restored, r.tally.already), (0, 1));

        // Live file changed: snapshot version lands alongside, live one untouched.
        write(&nas.join("a/b/ep.mkv"), "new edit", 10);
        let mut r = Restorer::new(&p, "S".into());
        let out = r.from_snapshot(&snap, &nas, &rel("a/b/ep.mkv")).unwrap();
        assert_eq!(out.file_name().unwrap(), "ep (restored S).mkv");
        assert_eq!(fs::read_to_string(nas.join("a/b/ep.mkv")).unwrap(), "new edit");
        assert_eq!(fs::read_to_string(&out).unwrap(), "old episode");
        assert_eq!(r.tally.alongside, 1);
    }

    #[test]
    fn folder_restore_merges() {
        let t = TempDir::new("snapdir");
        let (snap, nas) = (t.0.join("snap"), t.0.join("nas"));
        write(&snap.join("S2/e1.mkv"), "e1", 1000);
        write(&snap.join("S2/e2.mkv"), "e2", 1000);
        write(&snap.join("S2/sub/x.txt"), "x", 1000);
        symlink("e1.mkv", snap.join("S2/latest")).unwrap();
        // Live: e1 identical (copy mtime), e2 changed, sub missing.
        fs::create_dir_all(nas.join("S2")).unwrap();
        fs::copy(snap.join("S2/e1.mkv"), nas.join("S2/e1.mkv")).unwrap();
        let mt = fs::metadata(snap.join("S2/e1.mkv")).unwrap().modified().unwrap();
        File::options().write(true).open(nas.join("S2/e1.mkv")).unwrap().set_modified(mt).unwrap();
        write(&nas.join("S2/e2.mkv"), "e2 edited", 5);

        let p = Progress::default();
        let mut r = Restorer::new(&p, "S".into());
        let out = r.from_snapshot(&snap, &nas, &rel("S2")).unwrap();
        assert_eq!(out, nas.join("S2"));
        assert_eq!(r.tally.already, 1); // e1
        assert_eq!(r.tally.restored, 3); // e2 alongside, sub/x.txt, latest symlink
        assert_eq!(r.tally.alongside, 1);
        assert_eq!(fs::read_to_string(nas.join("S2/e2.mkv")).unwrap(), "e2 edited");
        assert_eq!(fs::read_to_string(nas.join("S2/e2 (restored S).mkv")).unwrap(), "e2");
        assert_eq!(fs::read_to_string(nas.join("S2/sub/x.txt")).unwrap(), "x");
        assert_eq!(fs::read_link(nas.join("S2/latest")).unwrap(), PathBuf::from("e1.mkv"));
    }

    #[test]
    fn refuses_parent_that_is_a_symlink_or_file() {
        let t = TempDir::new("blocked");
        let (snap, nas, outside) = (t.0.join("snap"), t.0.join("nas"), t.0.join("outside"));
        write(&snap.join("d/f.txt"), "f", 100);
        fs::create_dir_all(&nas).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, nas.join("d")).unwrap();
        let p = Progress::default();
        let mut r = Restorer::new(&p, "S".into());
        assert!(r.from_snapshot(&snap, &nas, &rel("d/f.txt")).is_err());
        assert!(fs::read_dir(&outside).unwrap().next().is_none(), "nothing written through the symlink");
    }

    #[test]
    fn recycle_restore_moves_without_overwrite() {
        let t = TempDir::new("bin");
        let (bin, nas) = (t.0.join("bin/user"), t.0.join("nas"));
        write(&bin.join("docs/notes.txt"), "first", 100);
        write(&bin.join("docs/Copy #1 of notes.txt"), "second", 50);
        fs::create_dir_all(&nas).unwrap();
        let p = Progress::default();

        let mut r = Restorer::new(&p, "S".into());
        let out = r.from_recycle(&bin, &rel("docs/notes.txt"), &nas, &rel("docs/notes.txt")).unwrap();
        assert_eq!(out, nas.join("docs/notes.txt"));
        assert!(!bin.join("docs/notes.txt").exists());

        let mut r = Restorer::new(&p, "S".into());
        let out = r.from_recycle(&bin, &rel("docs/Copy #1 of notes.txt"), &nas, &rel("docs/notes.txt")).unwrap();
        assert_eq!(out.file_name().unwrap(), "notes (restored S).txt");
        assert_eq!(fs::read_to_string(nas.join("docs/notes.txt")).unwrap(), "first");
        assert_eq!(fs::read_to_string(&out).unwrap(), "second");
        assert_eq!(r.tally.alongside, 1);
    }

    #[test]
    fn noreplace_rename_refuses_existing() {
        let t = TempDir::new("rn");
        fs::write(t.0.join("a"), "a").unwrap();
        fs::write(t.0.join("b"), "b").unwrap();
        let e = rename_noreplace(&t.0.join("a"), &t.0.join("b")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(t.0.join("b")).unwrap(), "b");
        rename_noreplace(&t.0.join("a"), &t.0.join("c")).unwrap();
        assert!(!t.0.join("a").exists());
    }
}
