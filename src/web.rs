//! HTTP routes and pages.

use crate::{
    auth,
    config::Config,
    jobs, journal, recycle, who,
    listing::{self, Entry},
    scan::{self, Scanner},
    paths::{self, RelPath},
    snapshots::{self, Snapshot},
};
use askama::Template;
use axum::{
    Router,
    extract::{ConnectInfo, Extension, Path as AxPath, Query, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    Json,
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, net::SocketAddr, path::PathBuf, sync::Arc, time::SystemTime};
use tower::ServiceExt;
use tower_http::services::ServeFile;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub scanner: Arc<Scanner>,
    pub jobs: Arc<jobs::Jobs>,
    pub hosts: Arc<who::HostNames>,
}

pub fn router(state: AppState, auth: Arc<auth::Auth>) -> Router {
    Router::new()
        .route("/", get(|| async { Redirect::to("/explore") }))
        .route("/snapshots", get(|| async { Redirect::to("/explore") }))
        .route("/explore", get(explore_page))
        .route("/compare", get(compare_redirect))
        .route("/browse", get(browse_redirect))
        .route("/api/snapshots", get(api_snapshots))
        .route("/api/list", get(api_list))
        .route("/api/changes", post(api_changes))
        .route("/api/change-list", get(api_change_list))
        .route("/download", get(download))
        .route("/recycle", get(recycle_page))
        .route("/activity", get(activity_page))
        .route("/download-bin", get(download_bin))
        .route("/api/restore", post(api_restore))
        .route("/api/jobs", get(api_jobs))
        .route("/api/jobs/{id}/cancel", post(api_job_cancel))
        .route("/api/recycle", get(api_recycle))
        .route("/api/recycle/delete", post(api_recycle_delete))
        .route("/api/activity", get(api_activity))
        .route("/api/where", get(api_where))
        .route("/static/icon.svg", get(icon_svg))
        .route("/favicon.ico", get(icon_png32))
        .route("/apple-touch-icon.png", get(icon_png180))
        .route("/static/style.css", get(style_css))
        .route("/static/explorer.js", get(explorer_js))
        .route("/static/jobs.js", get(jobs_js))
        .route("/static/recycle.js", get(recycle_js))
        .route("/static/activity.js", get(activity_js))
        .with_state(state)
        .layer(middleware::from_fn(same_origin_writes))
        .layer(middleware::from_fn_with_state(auth, auth::require_auth))
}

// ---------- shared helpers ----------

/// An error shown to the user as a page (or plain text for fragments).
pub struct AppError(StatusCode, String);

impl AppError {
    fn bad(msg: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, msg.into())
    }
    fn not_found(msg: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, msg.into())
    }
    fn internal(msg: impl std::fmt::Display) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, msg.to_string())
    }
}

impl From<paths::PathError> for AppError {
    fn from(e: paths::PathError) -> Self {
        Self::bad(e.to_string())
    }
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorPage {
    tab: &'static str,
    zone: String,
    status: u16,
    message: String,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let page = ErrorPage {
            tab: "",
            zone: server_zone(),
            status: self.0.as_u16(),
            message: self.1,
        };
        let mut r = render(page);
        *r.status_mut() = self.0;
        r
    }
}

fn render(t: impl Template) -> Response {
    match t.render() {
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!("template error: {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "template error").into_response()
        }
    }
}

/// Runs filesystem work off the async threads (`.zfs` automounts can be slow).
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    tokio::task::spawn_blocking(f).await.map_err(AppError::internal)?
}

/// "UTC−06:00", the server's current offset, shown in the footer.
fn server_zone() -> String {
    format!("UTC{}", Local::now().format("%:z")).replace('-', "−")
}

fn fmt_time(t: Option<SystemTime>) -> String {
    t.map(|t| DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default()
}

/// Finds a snapshot by exact name in a fresh listing (safety rule 3): the
/// returned root is built from the listed name, never from client input.
fn find_snapshot(cfg: &Config, name: &str) -> Result<(Snapshot, PathBuf, Vec<Snapshot>), AppError> {
    let (all, _) = snapshots::list(&cfg.snapshot_dir, cfg.snapshot_name_zone).map_err(|e| {
        AppError::internal(format!("could not read {}: {e}", cfg.snapshot_dir.display()))
    })?;
    let snap = all
        .iter()
        .find(|s| s.name == name)
        .cloned()
        .ok_or_else(|| AppError::not_found(format!("no snapshot named '{name}' (it may have been pruned)")))?;
    let root = cfg.snapshot_dir.join(&snap.name);
    Ok((snap, root, all))
}

// ---------- explorer (page shell + JSON API) ----------

#[derive(Template)]
#[template(path = "explore.html")]
struct ExplorePage {
    tab: &'static str,
    zone: String,
}

async fn explore_page() -> Response {
    render(ExplorePage { tab: "snapshots", zone: server_zone() })
}

#[derive(Deserialize)]
struct ModeQuery {
    #[serde(default)]
    snap: String,
    #[serde(default)]
    path: String,
}

/// Old /compare and /browse links land in the explorer.
async fn compare_redirect(Query(q): Query<ModeQuery>) -> Redirect {
    explore_redirect("compare", q)
}
async fn browse_redirect(Query(q): Query<ModeQuery>) -> Redirect {
    explore_redirect("browse", q)
}
fn explore_redirect(mode: &str, q: ModeQuery) -> Redirect {
    let enc = |s: &str| {
        percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
    };
    Redirect::to(&format!("/explore?mode={mode}&snap={}&path={}", enc(&q.snap), enc(&q.path)))
}

/// JSON error body for the API.
fn api_error(e: AppError) -> Response {
    (e.0, Json(serde_json::json!({ "error": e.1 }))).into_response()
}

#[derive(Serialize)]
struct ApiSnapshot {
    name: String,
    kind: String,
    /// "2026-12-15 12:00 (UTC−06:00)"
    label: String,
    /// "Tue Dec 15, 12:00"
    short: String,
    /// "Today", "Yesterday", "Mon Dec 14": for grouping, in the server's zone.
    day: String,
    /// "12:00"
    time: String,
    /// "3 h ago"
    age: String,
}

async fn api_snapshots(State(st): State<AppState>) -> Response {
    let (dir, zone) = (st.cfg.snapshot_dir.clone(), st.cfg.snapshot_name_zone);
    match blocking(move || {
        snapshots::list(&dir, zone).map_err(|e| AppError::internal(format!("could not read snapshots: {e}")))
    })
    .await
    {
        Ok((all, _)) => {
            let now = Local::now().naive_local();
            Json(
                all.into_iter()
                    .map(|s| ApiSnapshot {
                        label: s.display_time(),
                        short: s.time.format("%a %b %-d, %H:%M").to_string(),
                        day: s.day_label(now.date()),
                        time: s.time.format("%H:%M").to_string(),
                        age: s.age(now),
                        kind: s.kind,
                        name: s.name,
                    })
                    .collect::<Vec<_>>(),
            )
            .into_response()
        }
        Err(e) => api_error(e),
    }
}

#[derive(Serialize)]
struct ApiSide {
    size: u64,
    /// Seconds since the epoch, for sorting.
    mtime: Option<i64>,
    /// Server-local display string.
    time: String,
}

#[derive(Serialize)]
struct ApiEntry {
    name: String,
    path: String,
    kind: &'static str,
    /// deleted / changed / new / same; absent in browse mode.
    status: Option<&'static str>,
    snap: Option<ApiSide>,
    live: Option<ApiSide>,
    note: Option<String>,
}

#[derive(Serialize)]
struct ApiList {
    snap: String,
    snap_label: String,
    mode: &'static str,
    path: String,
    live_missing: bool,
    /// The cached change scan disagreed with this live listing and was dropped:
    /// the page should ask for change markers again.
    rescan: bool,
    snap_missing: bool,
    skipped: usize,
    entries: Vec<ApiEntry>,
}

#[derive(Deserialize)]
struct ListQuery {
    snap: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    mode: String,
}

fn api_side(e: &Option<Entry>) -> Option<ApiSide> {
    e.as_ref().map(|e| ApiSide {
        size: e.size,
        mtime: e
            .mtime
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64),
        time: fmt_time(e.mtime),
    })
}

/// GET /api/list?snap&path&mode=compare|browse: one folder level.
async fn api_list(State(st): State<AppState>, Query(q): Query<ListQuery>) -> Response {
    let (cfg, scanner) = (st.cfg.clone(), st.scanner.clone());
    let res = blocking(move || {
        let compare = q.mode != "browse";
        let (snap, snap_root, _) = find_snapshot(&cfg, &q.snap)?;
        let rel = RelPath::parse(&q.path, true)?;
        let s = paths::resolve(&snap_root, &rel)?;
        let l = if compare { Some(paths::resolve(&cfg.nas_root, &rel)?) } else { None };
        let live_exists = l.as_ref().is_some_and(|l| l.exists);
        if !s.exists && !live_exists {
            return Err(AppError::not_found(if compare {
                format!("'{}' is neither in this snapshot nor on the live NAS", rel.as_str())
            } else {
                format!("'{}' is not in this snapshot", rel.as_str())
            }));
        }
        let list = |r: &paths::Resolved| -> Result<listing::Listing, AppError> {
            if !r.exists {
                return Ok(Default::default());
            }
            if !std::fs::symlink_metadata(&r.path).map_err(AppError::internal)?.is_dir() {
                return Err(AppError::bad(format!("'{}' is not a folder", rel.as_str())));
            }
            listing::list_dir(&r.path, rel.is_root()).map_err(AppError::internal)
        };
        let sl = list(&s)?;
        let ll = match &l {
            Some(l) => list(l)?,
            None => Default::default(),
        };
        let entries: Vec<ApiEntry> = if compare {
            listing::compare(&sl.entries, &ll.entries)
                .into_iter()
                .map(|r| ApiEntry {
                    path: rel.join(&r.name),
                    kind: r.snap.as_ref().or(r.live.as_ref()).map(|e| e.kind.as_str()).unwrap_or(""),
                    status: Some(r.status.as_str()),
                    note: match (&r.snap, &r.live) {
                        (Some(a), Some(b)) if a.kind != b.kind => {
                            Some(format!("was {}, now {}", a.kind.as_str(), b.kind.as_str()))
                        }
                        _ => None,
                    },
                    snap: api_side(&r.snap),
                    live: api_side(&r.live),
                    name: r.name,
                })
                .collect()
        } else {
            sl.entries
                .into_iter()
                .map(|e| ApiEntry {
                    path: rel.join(&e.name),
                    kind: e.kind.as_str(),
                    status: None,
                    note: None,
                    snap: api_side(&Some(e.clone())),
                    live: None,
                    name: e.name,
                })
                .collect()
        };
        // Cross-check the cached change scan against this fresh listing.
        let mut rescan = false;
        if compare && s.exists && live_exists
            && let Some(scan) = scanner.peek(&snap.name)
        {
            let mut here = scan::Here::default();
            for e in &entries {
                match e.status {
                    Some("deleted") => here.deleted += 1,
                    Some("changed") => here.changed += 1,
                    Some("new") => here.new += 1,
                    _ => {}
                }
            }
            rescan = scanner.check_against(&scan, rel.as_str(), here);
        }
        Ok(ApiList {
            rescan,
            snap_label: format!("{} ({})", snap.display_time(), snap.kind),
            snap: snap.name,
            mode: if compare { "compare" } else { "browse" },
            path: rel.as_str().to_owned(),
            live_missing: compare && !live_exists,
            snap_missing: !s.exists,
            skipped: sl.skipped + ll.skipped,
            entries,
        })
    })
    .await;
    match res {
        Ok(list) => Json(list).into_response(),
        Err(e) => api_error(e),
    }
}

#[derive(Deserialize)]
struct ChangesRequest {
    snap: String,
    /// Folders (present on both sides) whose "changes below?" state is wanted.
    paths: Vec<String>,
    #[serde(default)]
    restart: bool,
}

#[derive(Serialize)]
struct ChangesResponse {
    done: bool,
    incomplete: bool,
    visited: usize,
    finished: Option<String>,
    /// path -> "same" | "differs" | "unreadable"; missing = not known yet.
    states: HashMap<String, &'static str>,
}

/// POST /api/changes {snap, paths, restart}: starts (or reuses) the background
/// change scan for the snapshot and reports what is known for the given folders.
async fn api_changes(State(st): State<AppState>, Json(req): Json<ChangesRequest>) -> Response {
    if req.paths.len() > 5000 {
        return api_error(AppError::bad("too many paths"));
    }
    let (cfg, scanner) = (st.cfg.clone(), st.scanner.clone());
    let res = blocking(move || {
        let (snap, snap_root, _) = find_snapshot(&cfg, &req.snap)?;
        let scan = scanner.get_or_start(&snap.name, &snap_root, &cfg.nas_root, req.restart);
        let mut states = HashMap::new();
        for p in &req.paths {
            let rel = RelPath::parse(p, true)?;
            if let Some(s) = scan.get(rel.as_str()) {
                states.insert(p.clone(), s.as_str());
            }
        }
        let pr = scan.progress();
        Ok(ChangesResponse {
            done: pr.done,
            incomplete: pr.incomplete,
            visited: pr.visited,
            finished: pr.finished.map(|t| fmt_time(Some(t))),
            states,
        })
    })
    .await;
    match res {
        Ok(r) => Json(r).into_response(),
        Err(e) => api_error(e),
    }
}

#[derive(Deserialize)]
struct SnapQuery {
    snap: String,
}

#[derive(Serialize)]
struct ChangeLocation {
    path: String,
    deleted: usize,
    changed: usize,
    new: usize,
}

/// GET /api/change-list?snap: every folder with differences directly in it
/// (from the background scan; partial while it runs).
async fn api_change_list(State(st): State<AppState>, Query(q): Query<SnapQuery>) -> Response {
    let (cfg, scanner) = (st.cfg.clone(), st.scanner.clone());
    let res = blocking(move || {
        let (snap, snap_root, _) = find_snapshot(&cfg, &q.snap)?;
        let scan = scanner.get_or_start(&snap.name, &snap_root, &cfg.nas_root, false);
        let pr = scan.progress();
        let all = scan.change_list();
        let total = all.len();
        let items: Vec<ChangeLocation> = all
            .into_iter()
            .take(5000)
            .map(|(path, h)| ChangeLocation { path, deleted: h.deleted, changed: h.changed, new: h.new })
            .collect();
        Ok(serde_json::json!({
            "done": pr.done,
            "incomplete": pr.incomplete,
            "total": total,
            "items": items,
        }))
    })
    .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(e),
    }
}

// ---------- download ----------

#[derive(Deserialize)]
struct DownloadQuery {
    snap: String,
    path: String,
    /// "1" = show in the browser (video preview) instead of saving.
    #[serde(default)]
    inline: Option<String>,
}

/// RFC 6266 Content-Disposition with an ASCII fallback and a UTF-8 filename*.
fn content_disposition(inline: bool, name: &str) -> HeaderValue {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' { c } else { '_' })
        .collect();
    let encoded = percent_encoding::utf8_percent_encode(name, percent_encoding::NON_ALPHANUMERIC);
    let kind = if inline { "inline" } else { "attachment" };
    HeaderValue::from_str(&format!("{kind}; filename=\"{ascii}\"; filename*=UTF-8''{encoded}"))
        .unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}

/// GET /download?snap&path[&inline=1]: a single file from a snapshot, read-only,
/// with HTTP Range support so large videos can be previewed.
async fn download(
    State(st): State<AppState>,
    Query(q): Query<DownloadQuery>,
    req: Request,
) -> Result<Response, AppError> {
    let cfg = st.cfg.clone();
    let (snap, path) = (q.snap.clone(), q.path.clone());
    let (file, name) = blocking(move || {
        let (_, snap_root, _) = find_snapshot(&cfg, &snap)?;
        let rel = RelPath::parse(&path, true)?;
        let r = paths::resolve(&snap_root, &rel)?;
        let m = std::fs::symlink_metadata(&r.path)
            .map_err(|_| AppError::not_found("file not found in this snapshot"))?;
        if !m.is_file() {
            return Err(AppError::bad("only regular files can be downloaded"));
        }
        let name = rel.file_name().unwrap_or("download").to_owned();
        Ok((r.path, name))
    })
    .await?;
    serve_file(file, &name, q.inline.as_deref() == Some("1"), req).await
}

/// Serves one regular file with Range support and safe headers.
async fn serve_file(file: PathBuf, name: &str, inline: bool, req: Request) -> Result<Response, AppError> {
    let mut resp = ServeFile::new(file).oneshot(req).await.map_err(AppError::internal)?.into_response();
    let h = resp.headers_mut();
    h.insert(header::CONTENT_DISPOSITION, content_disposition(inline, name));
    // A file from the NAS shown inline must never run as part of this app
    // (it could otherwise call restore endpoints with the user's login).
    h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("sandbox"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(resp)
}

// ---------- writes: same-origin guard ----------

/// Refuses state-changing requests that don't come from Anamnesis's own pages.
/// Basic auth is sent by the browser automatically, so without this another
/// web page could trigger restores while you're logged in.
async fn same_origin_writes(req: Request, next: Next) -> Response {
    let m = req.method();
    if m != Method::GET && m != Method::HEAD {
        let host = req.headers().get(header::HOST).and_then(|v| v.to_str().ok());
        let origin = req
            .headers()
            .get(header::ORIGIN)
            .or_else(|| req.headers().get(header::REFERER))
            .and_then(|v| v.to_str().ok());
        let same = match (host, origin) {
            (Some(h), Some(o)) => o
                .strip_prefix("http://")
                .or_else(|| o.strip_prefix("https://"))
                .is_some_and(|rest| rest.split('/').next() == Some(h)),
            _ => false,
        };
        if !same {
            return (StatusCode::FORBIDDEN, Json(serde_json::json!({"error": "cross-site request refused"})))
                .into_response();
        }
    }
    next.run(req).await
}

// ---------- restore jobs ----------

#[derive(Deserialize)]
struct RestoreRequest {
    /// "snapshot" or "recycle"
    kind: String,
    #[serde(default)]
    snap: String,
    /// Snapshot: NAS-relative paths. Recycle: paths relative to the recycle dir.
    paths: Vec<String>,
}

/// Drops duplicates and anything inside another selected folder.
fn top_level_only(mut v: Vec<RelPath>) -> Vec<RelPath> {
    v.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    v.dedup();
    let mut out: Vec<RelPath> = Vec::new();
    for p in v {
        if !out.iter().any(|q| p.as_str().starts_with(&format!("{}/", q.as_str()))) {
            out.push(p);
        }
    }
    out
}

async fn api_restore(
    State(st): State<AppState>,
    Extension(user): Extension<auth::AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<RestoreRequest>,
) -> Response {
    if req.paths.is_empty() || req.paths.len() > 1000 {
        return api_error(AppError::bad("select between 1 and 1000 items"));
    }
    let cfg = st.cfg.clone();
    let built = blocking(move || -> Result<(&'static str, Vec<jobs::Source>), AppError> {
        match req.kind.as_str() {
            "snapshot" => {
                let (snap, snap_root, _) = find_snapshot(&cfg, &req.snap)?;
                let mut rels = Vec::new();
                for p in &req.paths {
                    let rel = RelPath::parse(p, true)?;
                    if rel.is_root() {
                        return Err(AppError::bad("cannot restore the whole NAS at once; pick folders"));
                    }
                    let parent = paths::resolve(&snap_root, &rel.parent().unwrap_or_default())?;
                    let src = parent.path.join(rel.file_name().unwrap_or_default());
                    if !parent.exists || std::fs::symlink_metadata(&src).is_err() {
                        return Err(AppError::not_found(format!("'{}' is not in this snapshot", rel.as_str())));
                    }
                    rels.push(rel);
                }
                let items = top_level_only(rels)
                    .into_iter()
                    .map(|rel| jobs::Source::Snapshot { snap: snap.name.clone(), rel })
                    .collect();
                Ok(("snapshot", items))
            }
            "recycle" => {
                let mut items = Vec::new();
                for p in &req.paths {
                    let bin_rel = RelPath::parse(p, false)?;
                    let (user, original) = recycle::original_of(&bin_rel)
                        .ok_or_else(|| AppError::bad(format!("'{p}' is not a recycle-bin item")))?;
                    let parent = paths::resolve(&cfg.recycle_dir, &bin_rel.parent().unwrap_or_default())?;
                    if !parent.exists
                        || std::fs::symlink_metadata(parent.path.join(bin_rel.file_name().unwrap_or_default())).is_err()
                    {
                        return Err(AppError::not_found(format!("'{p}' is no longer in the recycle bin")));
                    }
                    items.push(jobs::Source::Recycle { bin_rel, user, original });
                }
                Ok(("recycle", items))
            }
            _ => Err(AppError::bad("kind must be 'snapshot' or 'recycle'")),
        }
    })
    .await;
    let (kind, items) = match built {
        Ok(x) => x,
        Err(e) => return api_error(e),
    };
    let ip = addr.ip().to_canonical();
    let who = jobs::Who { user: user.0, ip: ip.to_string(), host: st.hosts.lookup(ip).await };
    let job = st.jobs.submit(kind, who, items);
    Json(job.view()).into_response()
}

#[derive(Deserialize)]
struct BinDeleteRequest {
    /// Paths relative to the recycle dir, as /api/recycle lists them.
    paths: Vec<String>,
}

/// Permanently deletes recycle-bin items (files and links only; folders left
/// empty are tidied). Runs as a background job and is logged like a restore.
async fn api_recycle_delete(
    State(st): State<AppState>,
    Extension(user): Extension<auth::AuthUser>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Json(req): Json<BinDeleteRequest>,
) -> Response {
    if req.paths.is_empty() || req.paths.len() > 20_000 {
        return api_error(AppError::bad("select between 1 and 20,000 items"));
    }
    let cfg = st.cfg.clone();
    let built = blocking(move || -> Result<Vec<jobs::Source>, AppError> {
        recycle::deletable_bin(&cfg.recycle_dir, &cfg.nas_root, &cfg.snapshot_dir).map_err(AppError::internal)?;
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for p in &req.paths {
            let bin_rel = RelPath::parse(p, false)?;
            if recycle::original_of(&bin_rel).is_none() {
                return Err(AppError::bad(format!("'{p}' is not a recycle-bin item")));
            }
            let parent = paths::resolve(&cfg.recycle_dir, &bin_rel.parent().unwrap_or_default())?;
            let m = std::fs::symlink_metadata(parent.path.join(bin_rel.file_name().unwrap_or_default()));
            match m {
                Ok(m) if m.is_dir() => return Err(AppError::bad(format!("'{p}' is a folder, not a bin item"))),
                Ok(_) if parent.exists => {}
                _ => return Err(AppError::not_found(format!("'{p}' is no longer in the recycle bin"))),
            }
            if seen.insert(bin_rel.as_str().to_owned()) {
                items.push(jobs::Source::BinDelete { bin_rel });
            }
        }
        Ok(items)
    })
    .await;
    let items = match built {
        Ok(x) => x,
        Err(e) => return api_error(e),
    };
    let ip = addr.ip().to_canonical();
    let who = jobs::Who { user: user.0, ip: ip.to_string(), host: st.hosts.lookup(ip).await };
    let job = st.jobs.submit("delete", who, items);
    Json(job.view()).into_response()
}

async fn api_jobs(State(st): State<AppState>) -> Response {
    Json(st.jobs.recent(20).iter().map(|j| j.view()).collect::<Vec<_>>()).into_response()
}

async fn api_job_cancel(State(st): State<AppState>, AxPath(id): AxPath<u64>) -> Response {
    match st.jobs.get(id) {
        Some(j) => {
            j.cancel();
            Json(j.view()).into_response()
        }
        None => api_error(AppError::not_found("no such job")),
    }
}

// ---------- recycle bin ----------

#[derive(Template)]
#[template(path = "recycle.html")]
struct RecyclePage {
    tab: &'static str,
    zone: String,
}

async fn recycle_page() -> Response {
    render(RecyclePage { tab: "recycle", zone: server_zone() })
}

#[derive(Serialize)]
struct ApiBinItem {
    bin_path: String,
    user: String,
    original: String,
    name: String,
    folder: String,
    version: Option<u32>,
    kind: &'static str,
    size: u64,
    modified: String,
    deleted: String,
    deleted_epoch: Option<i64>,
    days_left: Option<i64>,
    by: Option<ApiDeleter>,
    /// Something exists at the original path now: restore will go alongside.
    live_exists: bool,
}

#[derive(Serialize, Clone)]
struct ApiDeleter {
    user: String,
    ip: String,
    machine: String,
    time: String,
}

fn epoch_secs(t: Option<SystemTime>) -> Option<i64> {
    t.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok()).map(|d| d.as_secs() as i64)
}

fn fmt_epoch_us(us: i64) -> String {
    chrono::DateTime::from_timestamp_micros(us)
        .map(|t| t.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_default()
}

async fn api_recycle(State(st): State<AppState>) -> Response {
    let cfg = st.cfg.clone();
    let now = SystemTime::now();
    let since = epoch_secs(Some(now)).unwrap_or(0) - (cfg.recycle_days as i64 + 2) * 86_400;
    let (events, log_error) = match journal::fetch(&cfg, Some(since)).await {
        Ok(e) => (e, None),
        Err(e) => (vec![], Some(format!("{e:#}"))),
    };
    let res = blocking(move || {
        let (items, truncated) = match recycle::list(&cfg.recycle_dir, 20_000) {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (vec![], false),
            Err(e) => return Err(AppError::internal(format!("could not read {}: {e}", cfg.recycle_dir.display()))),
        };
        // Deletes by NAS-relative path, for matching against bin items.
        let mut deletes: HashMap<&str, Vec<&journal::AuditEvent>> = HashMap::new();
        for e in &events {
            if e.op == "unlinkat" && e.result == "ok"
                && let Some(rel) = e.paths.first().and_then(|p| journal::rel_from_share(&cfg.share_path, p))
            {
                deletes.entry(rel).or_default().push(e);
            }
        }
        let now_s = epoch_secs(Some(now)).unwrap_or(0);
        let out: Vec<ApiBinItem> = items
            .into_iter()
            .map(|i| {
                let del = epoch_secs(i.deleted);
                let by = del.and_then(|d| {
                    deletes
                        .get(i.original.as_str())?
                        .iter()
                        .map(|e| (((e.time_us / 1_000_000) - d).abs(), *e))
                        .filter(|(diff, _)| *diff <= 120)
                        .min_by_key(|(diff, _)| *diff)
                        .map(|(_, e)| ApiDeleter {
                            user: e.user.clone(),
                            ip: e.ip.clone(),
                            machine: e.machine.clone(),
                            time: fmt_epoch_us(e.time_us),
                        })
                });
                let (folder, name) = match i.original.rsplit_once('/') {
                    Some((f, n)) => (f.to_owned(), n.to_owned()),
                    None => (String::new(), i.original.clone()),
                };
                ApiBinItem {
                    live_exists: std::fs::symlink_metadata(cfg.nas_root.join(&i.original)).is_ok(),
                    days_left: del.map(|d| cfg.recycle_days as i64 - (now_s - d) / 86_400),
                    deleted_epoch: del,
                    deleted: fmt_time(i.deleted),
                    modified: fmt_time(i.mtime),
                    kind: i.kind.as_str(),
                    size: i.size,
                    version: i.version,
                    bin_path: i.bin_path,
                    user: i.user,
                    original: i.original,
                    name,
                    folder,
                    by,
                }
            })
            .collect();
        Ok(serde_json::json!({
            "items": out,
            "truncated": truncated,
            "retention_days": cfg.recycle_days,
            "log_error": log_error,
        }))
    })
    .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(e),
    }
}

#[derive(Deserialize)]
struct BinDownloadQuery {
    path: String,
    #[serde(default)]
    inline: Option<String>,
}

/// GET /download-bin?path[&inline=1]: one file from the recycle bin.
async fn download_bin(
    State(st): State<AppState>,
    Query(q): Query<BinDownloadQuery>,
    req: Request,
) -> Result<Response, AppError> {
    let cfg = st.cfg.clone();
    let path = q.path.clone();
    let (file, name) = blocking(move || {
        let rel = RelPath::parse(&path, false)?;
        if rel.components().count() < 2 {
            return Err(AppError::bad("not a recycle-bin file"));
        }
        let r = paths::resolve(&cfg.recycle_dir, &rel)?;
        let m = std::fs::symlink_metadata(&r.path).map_err(|_| AppError::not_found("no longer in the recycle bin"))?;
        if !m.is_file() {
            return Err(AppError::bad("only regular files can be downloaded"));
        }
        let name = recycle::parse_copy_name(rel.file_name().unwrap_or("download")).0.to_owned();
        Ok((r.path, name))
    })
    .await?;
    serve_file(file, &name, q.inline.as_deref() == Some("1"), req).await
}

// ---------- activity ----------

#[derive(Template)]
#[template(path = "activity.html")]
struct ActivityPage {
    tab: &'static str,
    zone: String,
}

async fn activity_page() -> Response {
    render(ActivityPage { tab: "activity", zone: server_zone() })
}

#[derive(Serialize)]
struct ApiEvent {
    time: String,
    time_us: i64,
    user: String,
    ip: String,
    machine: String,
    op: String,
    result: String,
    paths: Vec<String>,
    /// NAS-relative versions of `paths` (None when outside the share).
    rel: Vec<Option<String>>,
}

#[derive(Deserialize)]
struct ActivityQuery {
    #[serde(default)]
    days: Option<i64>,
}

async fn api_activity(State(st): State<AppState>, Query(q): Query<ActivityQuery>) -> Response {
    let cfg = st.cfg.clone();
    let days = q.days.unwrap_or(30).clamp(1, 3650);
    let since = epoch_secs(Some(SystemTime::now())).unwrap_or(0) - days * 86_400;
    let (events, error) = match journal::fetch(&cfg, Some(since)).await {
        Ok(e) => (e, None),
        Err(e) => (vec![], Some(format!("{e:#}"))),
    };
    let total = events.len();
    let events: Vec<ApiEvent> = events
        .into_iter()
        .rev()
        .take(20_000)
        .map(|e| ApiEvent {
            time: fmt_epoch_us(e.time_us),
            time_us: e.time_us,
            rel: e.paths.iter().map(|p| journal::rel_from_share(&cfg.share_path, p).map(str::to_owned)).collect(),
            user: e.user,
            ip: e.ip,
            machine: e.machine,
            op: e.op,
            result: e.result,
            paths: e.paths,
        })
        .collect();
    let jobs = st.jobs.clone();
    let restores: Vec<serde_json::Value> = match blocking(move || Ok(jobs.log.tail(2000))).await {
        Ok(v) => v.into_iter().rev().filter(|e| e["phase"] == "done").take(500).collect(),
        Err(_) => vec![],
    };
    Json(serde_json::json!({
        "days": days,
        "events": events,
        "total": total,
        "restores": restores,
        "error": error,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct WhereQuery {
    q: String,
}

/// GET /api/where?q=: "Where did this go?" Given a path (or part of a name):
/// delete-log history, recycle-bin copies, whether it exists now, and the
/// newest snapshot that still has it.
async fn api_where(State(st): State<AppState>, Query(q): Query<WhereQuery>) -> Response {
    let cfg = st.cfg.clone();
    let raw = q.q.trim().to_owned();
    if raw.is_empty() {
        return api_error(AppError::bad("type a path or part of a file name"));
    }
    let share = format!("{}/", cfg.share_path.trim_end_matches('/'));
    let stripped = raw.strip_prefix(&share).unwrap_or(&raw).trim_matches('/').to_owned();
    let exact = stripped.contains('/');
    let needle = stripped.to_lowercase();
    let events = journal::fetch(&cfg, None).await;
    let res = blocking(move || {
        let (events, log_error) = match events {
            Ok(e) => (e, None),
            Err(e) => (vec![], Some(format!("{e:#}"))),
        };
        let matches = |rel: &str| {
            if exact {
                rel == stripped || rel.starts_with(&format!("{stripped}/"))
            } else {
                rel.rsplit('/').next().unwrap_or(rel).to_lowercase().contains(&needle)
            }
        };
        // Log history, newest first.
        let mut candidates: Vec<String> = if exact { vec![stripped.clone()] } else { vec![] };
        let history: Vec<ApiEvent> = events
            .iter()
            .rev()
            .filter(|e| e.paths.iter().any(|p| journal::rel_from_share(&cfg.share_path, p).is_some_and(matches)))
            .take(200)
            .map(|e| {
                let rel: Vec<Option<String>> =
                    e.paths.iter().map(|p| journal::rel_from_share(&cfg.share_path, p).map(str::to_owned)).collect();
                if let Some(Some(r)) = rel.first()
                    && !candidates.contains(r)
                    && candidates.len() < 10
                {
                    candidates.push(r.clone());
                }
                ApiEvent {
                    time: fmt_epoch_us(e.time_us),
                    time_us: e.time_us,
                    rel,
                    user: e.user.clone(),
                    ip: e.ip.clone(),
                    machine: e.machine.clone(),
                    op: e.op.clone(),
                    result: e.result.clone(),
                    paths: e.paths.clone(),
                }
            })
            .collect();
        // Recycle bin.
        let bin: Vec<serde_json::Value> = recycle::list(&cfg.recycle_dir, 20_000)
            .map(|(items, _)| items)
            .unwrap_or_default()
            .into_iter()
            .filter(|i| matches(&i.original))
            .take(100)
            .map(|i| {
                if !candidates.contains(&i.original) && candidates.len() < 10 {
                    candidates.push(i.original.clone());
                }
                serde_json::json!({
                    "bin_path": i.bin_path, "original": i.original, "version": i.version,
                    "size": i.size, "deleted": fmt_time(i.deleted),
                })
            })
            .collect();
        // For each exact path found: does it exist now, and the newest snapshot with it.
        let snaps = snapshots::list(&cfg.snapshot_dir, cfg.snapshot_name_zone).map(|(s, _)| s).unwrap_or_default();
        let places: Vec<serde_json::Value> = candidates
            .iter()
            .filter_map(|c| RelPath::parse(c, true).ok())
            .map(|rel| {
                let live = paths::resolve(&cfg.nas_root, &rel).map(|r| r.exists).unwrap_or(false);
                let mut newest = None;
                let mut count = 0;
                for s in &snaps {
                    if paths::resolve(&cfg.snapshot_dir.join(&s.name), &rel).map(|r| r.exists).unwrap_or(false) {
                        count += 1;
                        if newest.is_none() {
                            newest = Some(serde_json::json!({
                                "name": s.name, "label": format!("{} ({})", s.display_time(), s.kind),
                            }));
                        }
                    }
                }
                serde_json::json!({
                    "path": rel.as_str(), "live": live, "newest_snapshot": newest, "snapshots_with_it": count,
                })
            })
            .collect();
        Ok(serde_json::json!({
            "query": raw, "exact": exact, "history": history, "bin": bin, "places": places,
            "snapshots_total": snaps.len(), "log_error": log_error,
        }))
    })
    .await;
    match res {
        Ok(v) => Json(v).into_response(),
        Err(e) => api_error(e),
    }
}

// ---------- static ----------

fn js(body: &'static str) -> Response {
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8")], body).into_response()
}
async fn jobs_js() -> Response {
    js(include_str!("../static/jobs.js"))
}
async fn recycle_js() -> Response {
    js(include_str!("../static/recycle.js"))
}
async fn activity_js() -> Response {
    js(include_str!("../static/activity.js"))
}

async fn explorer_js() -> Response {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../static/explorer.js"),
    )
        .into_response()
}

fn image(ctype: &'static str, body: &'static [u8]) -> Response {
    ([(header::CONTENT_TYPE, ctype), (header::CACHE_CONTROL, "max-age=86400")], body).into_response()
}
async fn icon_svg() -> Response {
    image("image/svg+xml", include_bytes!("../static/icon.svg"))
}
async fn icon_png32() -> Response {
    image("image/png", include_bytes!("../static/icon-32.png"))
}
async fn icon_png180() -> Response {
    image("image/png", include_bytes!("../static/icon-180.png"))
}

async fn style_css() -> Response {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../static/style.css"),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_is_safe() {
        let v = content_disposition(false, "The Expanse – S02E04 \"x\".mkv");
        let s = v.to_str().unwrap();
        assert!(s.starts_with("attachment; filename=\"The Expanse _ S02E04 _x_.mkv\""));
        assert!(s.contains("filename*=UTF-8''The%20Expanse%20%E2%80%93"));
    }
}
