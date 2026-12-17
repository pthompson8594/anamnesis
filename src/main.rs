mod auth;
mod config;
mod listing;
mod paths;
mod recycle;
mod restore;
mod jobs;
mod journal;
mod who;
mod scan;
mod snapshots;
mod web;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use std::{io::IsTerminal, path::PathBuf, sync::Arc};

/// Anamnesis: browse NAS snapshots, recycle bin and delete log, and restore files.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// Config file (default: ~/.config/anamnesis/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the web server
    Serve,
    /// Print an argon2 hash for `password_hash` in the config. Reads the password
    /// from the terminal, or from the first line of stdin when piped.
    HashPassword,
    /// First-time setup: ask for a password and write the config file
    /// (default ~/.config/anamnesis/config.toml) with the standard settings.
    Init {
        /// Replace an existing config file.
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();
    let cli = Cli::parse();
    match cli.cmd {
        Cmd::HashPassword => {
            println!("{}", auth::hash_password(&read_password()?)?);
            Ok(())
        }
        Cmd::Init { force } => {
            let path = match cli.config {
                Some(p) => p,
                None => config::default_config_path()?,
            };
            init(&path, force)
        }
        Cmd::Serve => {
            let path = match cli.config {
                Some(p) => p,
                None => {
                    let p = config::default_config_path()?;
                    // Renamed from "mnemosyne" (0.1.x): point at the old config.
                    let old = p.parent().and_then(|d| d.parent()).map(|c| c.join("mnemosyne/config.toml"));
                    if !p.exists() && let Some(old) = old.filter(|o| o.exists()) {
                        anyhow::bail!(
                            "no config at {}, but the old one is at {}; move it with:\n  mv {} {}",
                            p.display(),
                            old.display(),
                            old.parent().unwrap().display(),
                            p.parent().unwrap().display()
                        );
                    }
                    p
                }
            };
            serve(config::Config::load(&path)?).await
        }
    }
}

const CONFIG_TEMPLATE: &str = include_str!("../packaging/config.example.toml");
const HASH_LINE: &str = "password_hash = \"$argon2id$...\"";

fn init(path: &std::path::Path, force: bool) -> Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    if path.exists() && !force {
        bail!("{} already exists (use --force to replace it)", path.display());
    }
    if std::io::stdin().is_terminal() {
        println!("Setting up {}", path.display());
        println!("Choose the password for logging in to Anamnesis (user: {}).", whoami());
    }
    let hash = auth::hash_password(&read_password()?)?;
    let text = CONFIG_TEMPLATE
        .replace(HASH_LINE, &format!("password_hash = \"{hash}\""))
        .replace("username = \"pthompson13\"", &format!("username = \"{}\"", whoami()));
    if !text.contains(&hash) {
        bail!("internal error: config template has no password_hash line");
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(text.as_bytes())?;
    println!("Wrote {}. Log in as \"{}\" at http://<this host>:8585", path.display(), whoami());
    println!("Edit that file to change paths or the port; restart the service afterwards.");
    Ok(())
}

/// The login name: $USER, else the default.
fn whoami() -> String {
    std::env::var("USER").ok().filter(|u| !u.is_empty() && !u.contains(':')).unwrap_or_else(|| "pthompson13".into())
}

fn read_password() -> Result<String> {
    let pw = if std::io::stdin().is_terminal() {
        let a = rpassword::prompt_password("Password: ")?;
        let b = rpassword::prompt_password("Again: ")?;
        if a != b {
            bail!("passwords differ");
        }
        a
    } else {
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        line.trim_end_matches(['\r', '\n']).to_owned()
    };
    if pw.is_empty() {
        bail!("empty password");
    }
    Ok(pw)
}

async fn serve(cfg: config::Config) -> Result<()> {
    let hash = cfg.password_hash.clone().context(
        "no password_hash in config: run `anamnesis hash-password` and add the result",
    )?;
    let auth = Arc::new(auth::Auth::new(cfg.username.clone(), hash)?);
    let listen = cfg.listen.clone();
    let log = jobs::RestoreLog::new(&cfg.state_dir()?)
        .with_context(|| format!("creating state dir {}", cfg.state_dir().unwrap_or_default().display()))?;
    let scanner = Arc::new(scan::Scanner::new(scan::Limits::default()));
    let on_done = {
        let scanner = scanner.clone();
        Box::new(move || scanner.invalidate_all())
    };
    let jobs = jobs::Jobs::start(
        jobs::Roots {
            nas_root: cfg.nas_root.clone(),
            snapshot_dir: cfg.snapshot_dir.clone(),
            recycle_dir: cfg.recycle_dir.clone(),
        },
        log,
        on_done,
    );
    let state = web::AppState {
        cfg: Arc::new(cfg),
        scanner,
        jobs,
        hosts: Arc::new(who::HostNames::new()),
    };
    let app = web::router(state, auth);
    let listener = tokio::net::TcpListener::bind(&listen)
        .await
        .with_context(|| format!("binding {listen}"))?;
    tracing::info!("listening on http://{listen}");
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}
