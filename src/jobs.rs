//! Restore jobs: queued, run one at a time on a worker thread (never on the
//! HTTP request), with progress, cancel, and the write-ahead restore log
//! (`<state_dir>/restores.log`, one JSON object per line).

use crate::{
    paths::RelPath,
    restore::{self, Progress, Restorer, Tally},
};
use chrono::Local;
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::SystemTime,
};

/// Who asked for a restore (recorded in the log and shown on the Activity tab).
#[derive(Debug, Clone, Serialize)]
pub struct Who {
    pub user: String,
    pub ip: String,
    pub host: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Source {
    /// `snap` is an exact name from a snapshot listing.
    Snapshot { snap: String, rel: RelPath },
    /// `bin_rel` is relative to the recycle dir and starts with the user folder.
    Recycle { bin_rel: RelPath, user: String, original: RelPath },
    /// Permanently delete this recycle-bin item (relative to the recycle dir).
    BinDelete { bin_rel: RelPath },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Queued,
    Preparing,
    Running,
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct ItemResult {
    pub source: String,
    pub target: Option<String>,
    pub ok: bool,
    pub error: Option<String>,
    pub tally: Tally,
}

pub struct Job {
    pub id: u64,
    pub kind: &'static str,
    pub who: Who,
    pub created: SystemTime,
    pub items: Vec<Source>,
    pub progress: Progress,
    state: Mutex<State>,
    results: Mutex<Vec<ItemResult>>,
}

#[derive(Serialize)]
pub struct JobView {
    pub id: u64,
    pub kind: &'static str,
    pub state: State,
    pub created: String,
    pub who: Who,
    pub items: usize,
    pub files_total: usize,
    pub files_done: usize,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub current: String,
    pub results: Vec<ItemResult>,
}

impl Job {
    pub fn view(&self) -> JobView {
        let p = &self.progress;
        JobView {
            id: self.id,
            kind: self.kind,
            state: *self.state.lock().unwrap(),
            created: fmt_local(self.created),
            who: self.who.clone(),
            items: self.items.len(),
            files_total: p.files_total.load(Ordering::Relaxed),
            files_done: p.files_done.load(Ordering::Relaxed),
            bytes_total: p.bytes_total.load(Ordering::Relaxed),
            bytes_done: p.bytes_done.load(Ordering::Relaxed),
            current: p.current.lock().unwrap().clone(),
            results: self.results.lock().unwrap().clone(),
        }
    }

    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }

    fn set_state(&self, s: State) {
        *self.state.lock().unwrap() = s;
    }
}

fn fmt_local(t: SystemTime) -> String {
    chrono::DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Paths the worker needs; all from the config.
#[derive(Clone)]
pub struct Roots {
    pub nas_root: PathBuf,
    pub snapshot_dir: PathBuf,
    pub recycle_dir: PathBuf,
}

pub struct RestoreLog {
    path: PathBuf,
    lock: Mutex<()>,
}

impl RestoreLog {
    pub fn new(state_dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(state_dir)?;
        Ok(Self { path: state_dir.join("restores.log"), lock: Mutex::new(()) })
    }

    /// Appends one line and flushes it to disk before returning.
    pub fn append(&self, v: &serde_json::Value) -> std::io::Result<()> {
        let _g = self.lock.lock().unwrap();
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let mut line = serde_json::to_string(v)?;
        line.push('\n');
        f.write_all(line.as_bytes())?;
        f.sync_data()
    }

    /// The last `n` entries, oldest first. Unparseable lines are skipped.
    pub fn tail(&self, n: usize) -> Vec<serde_json::Value> {
        let _g = self.lock.lock().unwrap();
        let Ok(text) = std::fs::read_to_string(&self.path) else { return vec![] };
        let lines: Vec<&str> = text.lines().collect();
        lines[lines.len().saturating_sub(n)..]
            .iter()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }
}

/// Called after every job, which may have changed the live NAS.
pub type OnDone = Box<dyn Fn() + Send>;

pub struct Jobs {
    jobs: Mutex<VecDeque<Arc<Job>>>,
    next_id: AtomicU64,
    tx: Mutex<mpsc::Sender<Arc<Job>>>,
    pub log: Arc<RestoreLog>,
}

const KEEP_JOBS: usize = 50;

impl Jobs {
    pub fn start(roots: Roots, log: RestoreLog, on_done: OnDone) -> Arc<Self> {
        let (tx, rx) = mpsc::channel::<Arc<Job>>();
        let log = Arc::new(log);
        let jobs = Arc::new(Self {
            jobs: Mutex::new(VecDeque::new()),
            next_id: AtomicU64::new(1),
            tx: Mutex::new(tx),
            log: log.clone(),
        });
        std::thread::Builder::new()
            .name("restore-worker".into())
            .spawn(move || {
                for job in rx {
                    run(&job, &roots, &log);
                    on_done();
                }
            })
            .expect("spawn restore worker");
        jobs
    }

    pub fn submit(&self, kind: &'static str, who: Who, items: Vec<Source>) -> Arc<Job> {
        let job = Arc::new(Job {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            kind,
            who,
            created: SystemTime::now(),
            items,
            progress: Progress::default(),
            state: Mutex::new(State::Queued),
            results: Mutex::new(vec![]),
        });
        {
            let mut jobs = self.jobs.lock().unwrap();
            jobs.push_back(job.clone());
            while jobs.len() > KEEP_JOBS {
                // Drop the oldest finished job.
                match jobs.iter().position(|j| matches!(*j.state.lock().unwrap(), State::Done | State::Cancelled)) {
                    Some(i) => {
                        jobs.remove(i);
                    }
                    None => break,
                }
            }
        }
        self.tx.lock().unwrap().send(job.clone()).expect("restore worker alive");
        job
    }

    pub fn get(&self, id: u64) -> Option<Arc<Job>> {
        self.jobs.lock().unwrap().iter().find(|j| j.id == id).cloned()
    }

    /// Newest first.
    pub fn recent(&self, n: usize) -> Vec<Arc<Job>> {
        self.jobs.lock().unwrap().iter().rev().take(n).cloned().collect()
    }
}

fn describe(src: &Source, roots: &Roots) -> (String, PathBuf) {
    match src {
        Source::Snapshot { snap, rel } => {
            let p = roots.snapshot_dir.join(snap).join(rel.as_str());
            (p.display().to_string(), p)
        }
        Source::Recycle { bin_rel, .. } | Source::BinDelete { bin_rel } => {
            let p = roots.recycle_dir.join(bin_rel.as_str());
            (p.display().to_string(), p)
        }
    }
}

fn run(job: &Job, roots: &Roots, log: &RestoreLog) {
    let p = &job.progress;
    job.set_state(State::Preparing);
    for src in &job.items {
        let (_, path) = describe(src, roots);
        let (f, b) = restore::count(&path, &p.cancel);
        p.files_total.fetch_add(f, Ordering::Relaxed);
        p.bytes_total.fetch_add(b, Ordering::Relaxed);
    }
    job.set_state(State::Running);
    let stamp = Local::now().format("%Y-%m-%d %H.%M").to_string();
    let base = serde_json::json!({
        "job": job.id,
        "kind": job.kind,
        "user": job.who.user,
        "ip": job.who.ip,
        "host": job.who.host,
    });
    for src in &job.items {
        let (source, _) = describe(src, roots);
        if p.cancel.load(Ordering::Relaxed) {
            job.results.lock().unwrap().push(ItemResult {
                source,
                target: None,
                ok: false,
                error: Some("cancelled before it started".into()),
                tally: Tally::default(),
            });
            continue;
        }
        if let Source::BinDelete { bin_rel } = src {
            delete_one(job, roots, log, &base, source, bin_rel);
            continue;
        }
        let intended = match src {
            Source::Snapshot { rel, .. } => roots.nas_root.join(rel.as_str()),
            Source::Recycle { original, .. } => roots.nas_root.join(original.as_str()),
            Source::BinDelete { .. } => unreachable!(),
        };
        // Write-ahead: the intent is on disk before anything is touched.
        let mut start = base.clone();
        start["time"] = fmt_local(SystemTime::now()).into();
        start["phase"] = "start".into();
        start["source"] = source.clone().into();
        start["target"] = intended.display().to_string().into();
        if let Err(e) = log.append(&start) {
            job.results.lock().unwrap().push(ItemResult {
                source,
                target: None,
                ok: false,
                error: Some(format!("not restored: could not write the restore log: {e}")),
                tally: Tally::default(),
            });
            continue;
        }
        let mut r = Restorer::new(p, stamp.clone());
        let res = match src {
            Source::Snapshot { snap, rel } => r.from_snapshot(&roots.snapshot_dir.join(snap), &roots.nas_root, rel),
            Source::BinDelete { .. } => unreachable!(),
            Source::Recycle { bin_rel, user, original } => {
                let bin_root = roots.recycle_dir.join(user);
                let within = RelPath::parse(
                    bin_rel.as_str().strip_prefix(&format!("{user}/")).unwrap_or(""),
                    false,
                );
                match within {
                    Ok(w) if !w.is_root() => r.from_recycle(&bin_root, &w, &roots.nas_root, original),
                    _ => Err(std::io::Error::other("bad recycle-bin path")),
                }
            }
        };
        let tally = r.tally;
        let (target, error) = match &res {
            Ok(t) => (Some(t.display().to_string()), None),
            Err(e) => (None, Some(e.to_string())),
        };
        let ok = res.is_ok() && tally.failed == 0;
        let mut done = base.clone();
        done["time"] = fmt_local(SystemTime::now()).into();
        done["phase"] = "done".into();
        done["source"] = source.clone().into();
        done["target"] = target.clone().unwrap_or_else(|| intended.display().to_string()).into();
        done["bytes"] = tally.bytes.into();
        done["result"] = (if ok { "ok" } else if error.as_deref() == Some("cancelled") { "cancelled" } else { "failed" }).into();
        done["error"] = error.clone().into();
        done["restored"] = tally.restored.into();
        done["alongside"] = tally.alongside.into();
        done["already"] = tally.already.into();
        done["failed"] = tally.failed.into();
        done["notes"] = tally.notes.clone().into();
        if let Err(e) = log.append(&done) {
            tracing::error!("could not write restore log: {e}");
        }
        job.results.lock().unwrap().push(ItemResult { source, target, ok, error, tally });
    }
    *p.current.lock().unwrap() = String::new();
    job.set_state(if p.cancel.load(Ordering::Relaxed) { State::Cancelled } else { State::Done });
}

/// One permanent delete from the recycle bin, logged write-ahead like a restore.
fn delete_one(job: &Job, roots: &Roots, log: &RestoreLog, base: &serde_json::Value, source: String, bin_rel: &RelPath) {
    let p = &job.progress;
    *p.current.lock().unwrap() = bin_rel.as_str().to_owned();
    let mut start = base.clone();
    start["time"] = fmt_local(SystemTime::now()).into();
    start["phase"] = "start".into();
    start["source"] = source.clone().into();
    start["target"] = serde_json::Value::Null;
    if let Err(e) = log.append(&start) {
        job.results.lock().unwrap().push(ItemResult {
            source,
            target: None,
            ok: false,
            error: Some(format!("not deleted: could not write the log: {e}")),
            tally: Tally::default(),
        });
        return;
    }
    let mut tally = Tally::default();
    let res = crate::recycle::delete_item(&roots.recycle_dir, bin_rel);
    let error = match &res {
        Ok(bytes) => {
            tally.deleted = 1;
            tally.bytes = *bytes;
            None
        }
        Err(e) => {
            tally.failed = 1;
            Some(e.to_string())
        }
    };
    p.files_done.fetch_add(1, Ordering::Relaxed);
    p.bytes_done.fetch_add(tally.bytes, Ordering::Relaxed);
    let ok = error.is_none();
    let mut done = base.clone();
    done["time"] = fmt_local(SystemTime::now()).into();
    done["phase"] = "done".into();
    done["source"] = source.clone().into();
    done["target"] = serde_json::Value::Null;
    done["bytes"] = tally.bytes.into();
    done["result"] = (if ok { "ok" } else { "failed" }).into();
    done["error"] = error.clone().into();
    done["deleted"] = tally.deleted.into();
    done["failed"] = tally.failed.into();
    if let Err(e) = log.append(&done) {
        tracing::error!("could not write restore log: {e}");
    }
    job.results.lock().unwrap().push(ItemResult { source, target: None, ok, error, tally });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn job_runs_and_logs() {
        let dir = std::env::temp_dir().join(format!("anamnesis-jobtest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let roots = Roots {
            nas_root: dir.join("nas"),
            snapshot_dir: dir.join("snaps"),
            recycle_dir: dir.join("bin"),
        };
        std::fs::create_dir_all(roots.snapshot_dir.join("s1/d")).unwrap();
        std::fs::write(roots.snapshot_dir.join("s1/d/f.txt"), "hello").unwrap();
        std::fs::create_dir_all(roots.recycle_dir.join("pat/x")).unwrap();
        std::fs::write(roots.recycle_dir.join("pat/x/Copy #1 of g.txt"), "bin").unwrap();
        std::fs::create_dir_all(&roots.nas_root).unwrap();
        let log = RestoreLog::new(&dir.join("state")).unwrap();
        let jobs = Jobs::start(roots.clone(), log, Box::new(|| {}));
        let who = Who { user: "pat".into(), ip: "192.168.11.53".into(), host: Some("desk".into()) };
        let r = |s: &str| RelPath::parse(s, false).unwrap();
        let job = jobs.submit(
            "mixed",
            who,
            vec![
                Source::Snapshot { snap: "s1".into(), rel: r("d/f.txt") },
                Source::Recycle { bin_rel: r("pat/x/Copy #1 of g.txt"), user: "pat".into(), original: r("x/g.txt") },
            ],
        );
        for _ in 0..500 {
            if job.view().state == State::Done {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let v = job.view();
        assert_eq!(v.state, State::Done);
        assert!(v.results.iter().all(|r| r.ok), "{:?}", v.results);
        assert_eq!(std::fs::read_to_string(roots.nas_root.join("d/f.txt")).unwrap(), "hello");
        assert_eq!(std::fs::read_to_string(roots.nas_root.join("x/g.txt")).unwrap(), "bin");
        let entries = jobs.log.tail(10);
        let phases: Vec<_> = entries.iter().map(|e| e["phase"].as_str().unwrap().to_owned()).collect();
        assert_eq!(phases, ["start", "done", "start", "done"]);
        assert_eq!(entries[1]["user"], "pat");
        assert_eq!(entries[1]["host"], "desk");
        assert_eq!(entries[1]["result"], "ok");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
