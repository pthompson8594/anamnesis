//! The Samba delete log: `journalctl -t smbd_audit -o json`, one JSON object
//! per line, MESSAGE = `user|ip|machine|operation|result|path[|path2]`.
//! Lines without at least 6 fields (pam_unix session lines share the
//! identifier) are ignored. Run as a subprocess so the binary stays static.

use crate::config::Config;
use anyhow::{Context, Result, bail};
use serde::Serialize;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AuditEvent {
    /// Microseconds since the epoch.
    pub time_us: i64,
    pub user: String,
    pub ip: String,
    pub machine: String,
    pub op: String,
    pub result: String,
    /// One path; two for a rename (source, destination). Absolute share paths.
    pub paths: Vec<String>,
}

fn message_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        // journald encodes non-UTF-8 messages as byte arrays.
        serde_json::Value::Array(a) => {
            let bytes: Vec<u8> = a.iter().filter_map(|b| b.as_u64().map(|b| b as u8)).collect();
            Some(String::from_utf8_lossy(&bytes).into_owned())
        }
        _ => None,
    }
}

pub fn parse_line(line: &str, identifier: &str) -> Option<AuditEvent> {
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    if let Some(id) = v.get("SYSLOG_IDENTIFIER").and_then(|x| x.as_str())
        && id != identifier
    {
        return None;
    }
    let time_us: i64 = v.get("__REALTIME_TIMESTAMP")?.as_str()?.parse().ok()?;
    let msg = message_text(v.get("MESSAGE")?)?;
    let f: Vec<&str> = msg.trim_end().split('|').collect();
    if f.len() < 6 {
        return None;
    }
    Some(AuditEvent {
        time_us,
        user: f[0].to_owned(),
        ip: f[1].to_owned(),
        machine: f[2].to_owned(),
        op: f[3].to_owned(),
        result: f[4].to_owned(),
        paths: f[5..].iter().map(|s| s.to_string()).collect(),
    })
}

/// Path relative to the NAS root for an absolute share path ("/NAS/a/b" -> "a/b").
pub fn rel_from_share<'a>(share_path: &str, p: &'a str) -> Option<&'a str> {
    let share = share_path.trim_end_matches('/');
    p.strip_prefix(share)?.strip_prefix('/')
}

/// Reads the log, oldest first. `since_secs` limits it to events after that time.
pub async fn fetch(cfg: &Config, since_secs: Option<i64>) -> Result<Vec<AuditEvent>> {
    let mut cmd = match &cfg.journal_cmd {
        Some(argv) if !argv.is_empty() => {
            let mut c = tokio::process::Command::new(&argv[0]);
            c.args(&argv[1..]);
            c
        }
        Some(_) => bail!("journal_cmd is empty"),
        None => {
            let mut c = tokio::process::Command::new("journalctl");
            c.args(["-t", &cfg.journal_identifier, "-o", "json", "--no-pager", "-q"]);
            if let Some(s) = since_secs {
                c.arg(format!("--since=@{s}"));
            }
            c
        }
    };
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(30), cmd.output())
        .await
        .context("reading the journal timed out")?
        .context("could not run journalctl")?;
    if !out.status.success() && out.stdout.is_empty() {
        bail!("journal command failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    let since_us = since_secs.map(|s| s * 1_000_000);
    let mut events: Vec<AuditEvent> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| parse_line(l, &cfg.journal_identifier))
        .filter(|e| since_us.is_none_or(|s| e.time_us >= s))
        .collect();
    events.sort_by_key(|e| e.time_us);
    Ok(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_audit_lines() {
        let l = r#"{"__REALTIME_TIMESTAMP":"1765922520000000","SYSLOG_IDENTIFIER":"smbd_audit","MESSAGE":"pthompson13|192.168.11.53|patrick-desktop|unlinkat|ok|/NAS/README-WINDOWS.txt"}"#;
        let e = parse_line(l, "smbd_audit").unwrap();
        assert_eq!(e.time_us, 1765922520000000);
        assert_eq!((e.user.as_str(), e.machine.as_str(), e.op.as_str()), ("pthompson13", "patrick-desktop", "unlinkat"));
        assert_eq!(e.paths, ["/NAS/README-WINDOWS.txt"]);

        let r = r#"{"__REALTIME_TIMESTAMP":"1","MESSAGE":"u|ip|m|renameat|ok|/NAS/a.pdf|/NAS/b.pdf"}"#;
        assert_eq!(parse_line(r, "smbd_audit").unwrap().paths, ["/NAS/a.pdf", "/NAS/b.pdf"]);
    }

    #[test]
    fn ignores_noise() {
        let pam = r#"{"__REALTIME_TIMESTAMP":"1","SYSLOG_IDENTIFIER":"smbd_audit","MESSAGE":"pam_unix(samba:session): session opened for user pthompson13"}"#;
        assert!(parse_line(pam, "smbd_audit").is_none());
        let other = r#"{"__REALTIME_TIMESTAMP":"1","SYSLOG_IDENTIFIER":"sshd","MESSAGE":"a|b|c|d|e|f"}"#;
        assert!(parse_line(other, "smbd_audit").is_none());
        assert!(parse_line("not json", "smbd_audit").is_none());
    }

    #[test]
    fn byte_array_messages() {
        let msg: Vec<String> = "u|i|m|unlinkat|ok|/NAS/caf\u{e9}".bytes().map(|b| b.to_string()).collect();
        let l = format!(r#"{{"__REALTIME_TIMESTAMP":"5","MESSAGE":[{}]}}"#, msg.join(","));
        assert_eq!(parse_line(&l, "smbd_audit").unwrap().paths, ["/NAS/café"]);
    }

    #[test]
    fn share_paths() {
        assert_eq!(rel_from_share("/NAS", "/NAS/a/b"), Some("a/b"));
        assert_eq!(rel_from_share("/NAS/", "/NAS/a"), Some("a"));
        assert_eq!(rel_from_share("/NAS", "/NASX/a"), None);
        assert_eq!(rel_from_share("/NAS", "/other"), None);
    }
}
