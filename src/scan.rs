//! Background "changes below?" scan for one snapshot.
//!
//! One pass walks the snapshot and the live NAS side by side (names, sizes,
//! mtimes only) and records, for every folder present on both sides, whether
//! anything below it differs. Results appear per folder as soon as its subtree
//! is done, so the UI can show markers while the scan is still running.
//! Only one scan runs at a time; results are kept for a while because the
//! snapshot side never changes (the live side can, hence the expiry).

use crate::listing::{self, Status};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirState {
    Same,
    Differs,
    /// One side could not be read.
    Unreadable,
}

impl DirState {
    pub fn as_str(self) -> &'static str {
        match self {
            DirState::Same => "same",
            DirState::Differs => "differs",
            DirState::Unreadable => "unreadable",
        }
    }
}

/// Differences directly inside one folder (not below it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Here {
    pub deleted: usize,
    pub changed: usize,
    pub new: usize,
}

pub struct Scan {
    results: Mutex<HashMap<String, DirState>>,
    /// Folders with differences directly in them: where the changes actually are.
    here: Mutex<HashMap<String, Here>>,
    started: Instant,
    /// Last time a page asked about this scan; it stops when nobody has for a while.
    last_seen: Mutex<Instant>,
    /// Start of the current stretch of work, for pacing.
    slice: Mutex<Instant>,
    finished: Mutex<Option<SystemTime>>,
    /// Set when the scan stopped early (cancelled or over budget).
    incomplete: AtomicBool,
    /// The live side changed after (or while) this scan ran: start a new one on next use.
    stale: AtomicBool,
    cancel: AtomicBool,
    visited: AtomicUsize,
}

#[derive(Debug)]
pub struct Progress {
    pub done: bool,
    pub incomplete: bool,
    pub visited: usize,
    pub finished: Option<SystemTime>,
}

impl Scan {
    pub fn get(&self, path: &str) -> Option<DirState> {
        self.results.lock().unwrap().get(path).copied()
    }

    /// All folders with direct differences found so far, sorted by path.
    pub fn change_list(&self) -> Vec<(String, Here)> {
        let mut v: Vec<_> = self.here.lock().unwrap().iter().map(|(k, v)| (k.clone(), *v)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Differences found directly in `path` (zero if none).
    pub fn here_at(&self, path: &str) -> Here {
        self.here.lock().unwrap().get(path).copied().unwrap_or_default()
    }

    pub fn progress(&self) -> Progress {
        let finished = *self.finished.lock().unwrap();
        Progress {
            done: finished.is_some(),
            incomplete: self.incomplete.load(Ordering::Relaxed),
            visited: self.visited.load(Ordering::Relaxed),
            finished,
        }
    }
}

pub struct Limits {
    pub max_entries: usize,
    pub max_time: Duration,
    /// Fraction of wall time spent working; the rest is paused, so the scan
    /// never hammers the pool (the metadata lives on the special-vdev SSDs).
    pub duty: f64,
    /// Stop (incomplete) when no page has asked about the scan for this long.
    pub idle_cancel: Duration,
    /// How long finished results are reused before a new scan starts.
    pub ttl: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_entries: 5_000_000,
            max_time: Duration::from_secs(30 * 60),
            duty: 0.25,
            idle_cancel: Duration::from_secs(30),
            // A full scan of the NAS takes ~5 s, so results are not kept long:
            // the live side keeps changing.
            ttl: Duration::from_secs(5 * 60),
        }
    }
}

pub struct Scanner {
    scans: Mutex<HashMap<String, Arc<Scan>>>,
    limits: Limits,
}

impl Scanner {
    pub fn new(limits: Limits) -> Self {
        Self { scans: Mutex::new(HashMap::new()), limits }
    }

    /// Returns the scan for `snap`, starting one if there is none, it expired,
    /// or `restart` is set. Starting a scan cancels any other running scan.
    /// `snap` must be a name from a fresh snapshot listing.
    pub fn get_or_start(&self, snap: &str, snap_root: &Path, live_root: &Path, restart: bool) -> Arc<Scan> {
        let mut scans = self.scans.lock().unwrap();
        if let Some(s) = scans.get(snap) {
            let p = s.progress();
            let fresh = match p.finished {
                None => true, // still running
                Some(t) => !p.incomplete && t.elapsed().unwrap_or_default() < self.limits.ttl,
            } && !s.stale.load(Ordering::Relaxed);
            if fresh && !restart {
                *s.last_seen.lock().unwrap() = Instant::now();
                return s.clone();
            }
        }
        for s in scans.values() {
            s.cancel.store(true, Ordering::Relaxed);
        }
        // Keep only finished scans of other snapshots (cheap to hold), drop this one's.
        scans.retain(|k, s| k != snap && s.progress().done);
        let scan = Arc::new(Scan {
            results: Mutex::new(HashMap::new()),
            here: Mutex::new(HashMap::new()),
            started: Instant::now(),
            last_seen: Mutex::new(Instant::now()),
            slice: Mutex::new(Instant::now()),
            finished: Mutex::new(None),
            incomplete: AtomicBool::new(false),
            stale: AtomicBool::new(false),
            cancel: AtomicBool::new(false),
            visited: AtomicUsize::new(0),
        });
        scans.insert(snap.to_owned(), scan.clone());
        let (s, sr, lr) = (scan.clone(), snap_root.to_path_buf(), live_root.to_path_buf());
        let pace = Pace {
            max_entries: self.limits.max_entries,
            max_time: self.limits.max_time,
            duty: self.limits.duty.clamp(0.05, 1.0),
            idle_cancel: self.limits.idle_cancel,
        };
        std::thread::Builder::new()
            .name("change-scan".into())
            .spawn(move || {
                // Background work: lowest CPU priority for this thread. (I/O
                // priority would be ignored by ZFS, hence the pacing in walk.)
                // SAFETY: plain syscalls on the calling thread's own id.
                unsafe {
                    libc::setpriority(libc::PRIO_PROCESS as _, libc::gettid() as _, 19);
                }
                let t = Instant::now();
                *s.slice.lock().unwrap() = Instant::now();
                walk(&s, &sr, &lr, String::new(), &pace);
                *s.finished.lock().unwrap() = Some(SystemTime::now());
                tracing::info!(
                    "change scan of {} done in {:.1}s, {} entries{}",
                    sr.display(),
                    t.elapsed().as_secs_f32(),
                    s.visited.load(Ordering::Relaxed),
                    if s.incomplete.load(Ordering::Relaxed) { " (stopped early)" } else { "" }
                );
            })
            .expect("spawn scan thread");
        scan
    }
}

impl Scanner {
    /// The scan for `snap`, if one exists; never starts one.
    pub fn peek(&self, snap: &str) -> Option<Arc<Scan>> {
        self.scans.lock().unwrap().get(snap).cloned()
    }

    /// The live NAS changed (a restore or delete ran): every scan must be redone.
    pub fn invalidate_all(&self) {
        for s in self.scans.lock().unwrap().values() {
            s.stale.store(true, Ordering::Relaxed);
        }
    }

    /// A live listing of `path` disagrees with what `scan` found directly in it,
    /// so something changed since the scan: mark it stale. Returns true if it
    /// did. Ignores scans that are still running or finished in the last few
    /// seconds, so a busy folder cannot trigger a rescan loop.
    pub fn check_against(&self, scan: &Scan, path: &str, live_here: Here) -> bool {
        let p = scan.progress();
        let Some(done) = p.finished else { return false };
        if p.incomplete || scan.stale.load(Ordering::Relaxed) || done.elapsed().unwrap_or_default() < Duration::from_secs(10) {
            return false;
        }
        if scan.here_at(path) != live_here {
            scan.stale.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }
}

/// Post-order walk of one folder present on both sides. Returns whether
/// anything at or below it differs, and records that for `rel`.
struct Pace {
    max_entries: usize,
    max_time: Duration,
    duty: f64,
    idle_cancel: Duration,
}

/// After each folder: once a stretch of work passes 50 ms, pause long enough
/// that work is only `duty` of the wall time.
fn pace(scan: &Scan, p: &Pace) {
    if p.duty >= 1.0 {
        return;
    }
    let worked = scan.slice.lock().unwrap().elapsed();
    if worked >= Duration::from_millis(50) {
        std::thread::sleep(worked.mul_f64((1.0 - p.duty) / p.duty));
        *scan.slice.lock().unwrap() = Instant::now();
    }
}

fn walk(scan: &Scan, snap: &Path, live: &Path, rel: String, p: &Pace) -> bool {
    if scan.cancel.load(Ordering::Relaxed)
        || scan.visited.load(Ordering::Relaxed) > p.max_entries
        || scan.started.elapsed() > p.max_time
        || scan.last_seen.lock().unwrap().elapsed() > p.idle_cancel
    {
        scan.incomplete.store(true, Ordering::Relaxed);
        return false; // not recorded: the UI keeps showing it as pending/unknown
    }
    let top = rel.is_empty();
    let (sl, ll) = match (listing::list_dir(snap, top), listing::list_dir(live, top)) {
        (Ok(s), Ok(l)) => (s, l),
        _ => {
            scan.results.lock().unwrap().insert(rel, DirState::Unreadable);
            return false;
        }
    };
    scan.visited.fetch_add(sl.entries.len() + ll.entries.len(), Ordering::Relaxed);
    pace(scan, p);
    let mut here = Here::default();
    let mut subdirs: Vec<String> = Vec::new();
    for row in listing::compare(&sl.entries, &ll.entries) {
        match row.status {
            Status::Same if row.is_dir() => subdirs.push(row.name),
            Status::Same => {}
            Status::Deleted => here.deleted += 1,
            Status::Changed => here.changed += 1,
            Status::New => here.new += 1,
        }
    }
    let mut differs = here != Here::default();
    if differs {
        scan.here.lock().unwrap().insert(rel.clone(), here);
    }
    let mut complete = true;
    for name in subdirs {
        let child_rel = if top { name.clone() } else { format!("{rel}/{name}") };
        differs |= walk(scan, &snap.join(&name), &live.join(&name), child_rel.clone(), p);
        if scan.get(&child_rel).is_none() {
            complete = false; // child was cut off
        }
    }
    // A folder whose subtree was cut off is only recorded if we already know it differs.
    if complete || differs {
        let state = if differs { DirState::Differs } else { DirState::Same };
        scan.results.lock().unwrap().insert(rel, state);
    }
    differs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(scan: &Scan) {
        for _ in 0..500 {
            if scan.progress().done {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("scan did not finish");
    }

    #[test]
    fn marks_folders_with_changes_below() {
        let dir = std::env::temp_dir().join(format!("anamnesis-scantest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (s, l) = (dir.join("s"), dir.join("l"));
        for root in [&s, &l] {
            for d in ["a/b/c", "a/quiet", "x/y"] {
                std::fs::create_dir_all(root.join(d)).unwrap();
            }
        }
        // Same file on both sides, same mtime.
        std::fs::write(s.join("a/quiet/f"), "x").unwrap();
        std::fs::write(l.join("a/quiet/f"), "x").unwrap();
        let t = std::fs::metadata(s.join("a/quiet/f")).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(l.join("a/quiet/f")).unwrap().set_modified(t).unwrap();
        // Deep deletion: only in the snapshot.
        std::fs::write(s.join("a/b/c/gone.mkv"), "x").unwrap();

        let scanner = Scanner::new(Limits::default());
        let scan = scanner.get_or_start("snap1", &s, &l, false);
        wait(&scan);
        assert_eq!(scan.get(""), Some(DirState::Differs));
        assert_eq!(scan.get("a"), Some(DirState::Differs));
        assert_eq!(scan.get("a/b"), Some(DirState::Differs));
        assert_eq!(scan.get("a/b/c"), Some(DirState::Differs));
        assert_eq!(scan.get("a/quiet"), Some(DirState::Same));
        assert_eq!(scan.get("x"), Some(DirState::Same));
        assert_eq!(scan.get("x/y"), Some(DirState::Same));
        assert!(!scan.progress().incomplete);
        assert_eq!(scan.change_list(), [("a/b/c".to_owned(), Here { deleted: 1, changed: 0, new: 0 })]);

        // Reused while fresh, replaced on restart.
        let again = scanner.get_or_start("snap1", &s, &l, false);
        assert!(Arc::ptr_eq(&scan, &again));
        let fresh = scanner.get_or_start("snap1", &s, &l, true);
        assert!(!Arc::ptr_eq(&scan, &fresh));
        wait(&fresh);

        // Restores/deletes elsewhere invalidate it.
        scanner.invalidate_all();
        let after = scanner.get_or_start("snap1", &s, &l, false);
        assert!(!Arc::ptr_eq(&fresh, &after));
        wait(&after);

        // A live listing that disagrees marks it stale (once it is >10 s old).
        let live_now = Here { deleted: 2, changed: 0, new: 0 };
        assert!(!scanner.check_against(&after, "a/b/c", live_now), "too fresh to second-guess");
        *after.finished.lock().unwrap() = Some(SystemTime::now() - Duration::from_secs(30));
        assert!(!scanner.check_against(&after, "a/b/c", Here { deleted: 1, changed: 0, new: 0 }), "agrees");
        assert!(scanner.check_against(&after, "a/b/c", live_now));
        assert!(!Arc::ptr_eq(&after, &scanner.get_or_start("snap1", &s, &l, false)));

        // Nobody watching: stops early (and is redone on the next request).
        let idle = Scanner::new(Limits { idle_cancel: Duration::ZERO, ..Limits::default() });
        let gone = idle.get_or_start("snap1", &s, &l, false);
        wait(&gone);
        assert!(gone.progress().incomplete);
        assert!(!Arc::ptr_eq(&gone, &idle.get_or_start("snap1", &s, &l, false)));

        // Over budget: stops early, never claims "same" for unvisited folders.
        let tiny = Scanner::new(Limits { max_entries: 0, ..Limits::default() });
        let cut = tiny.get_or_start("snap1", &s, &l, false);
        wait(&cut);
        assert!(cut.progress().incomplete);
        assert_ne!(cut.get("x"), Some(DirState::Same));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
