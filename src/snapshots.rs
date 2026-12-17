//! Listing sanoid snapshots from `<snapshot_dir>`. Re-listed on every request:
//! sanoid adds and prunes them every 15 minutes.

use chrono::{Local, NaiveDateTime, TimeZone, Utc};
use serde::Deserialize;
use regex::Regex;
use std::{path::Path, sync::LazyLock};

static NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^autosnap_(\d{4}-\d\d-\d\d)_(\d\d:\d\d:\d\d)_(hourly|daily|weekly|monthly|yearly|frequently)$",
    )
    .unwrap()
});

/// Which clock the times in snapshot names are written in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NameZone {
    /// sanoid's default on zues: `autosnap_2026-12-17_08:00:35_hourly` is 08:00 UTC.
    #[default]
    Utc,
    /// Names are in the same local zone as this server.
    Local,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// Exact directory name. The only form in which a snapshot name is ever used
    /// to build a path (safety rule 3).
    pub name: String,
    /// Time from the name, converted to this server's local time.
    pub time: NaiveDateTime,
    pub kind: String,
}

impl Snapshot {
    pub fn parse(name: &str, zone: NameZone) -> Option<Self> {
        let c = NAME_RE.captures(name)?;
        let named =
            NaiveDateTime::parse_from_str(&format!("{} {}", &c[1], &c[2]), "%Y-%m-%d %H:%M:%S")
                .ok()?;
        // Local time comes from the zone database for that instant, never a fixed offset.
        let time = match zone {
            NameZone::Local => named,
            NameZone::Utc => Utc.from_utc_datetime(&named).with_timezone(&Local).naive_local(),
        };
        Some(Self { name: name.to_owned(), time, kind: c[3].to_owned() })
    }

    /// e.g. "2026-12-16 16:17 (UTC−06:00)". The offset comes from the server's own
    /// zone database for that instant; nothing assumes a fixed offset.
    pub fn display_time(&self) -> String {
        let offset = Local
            .from_local_datetime(&self.time)
            .earliest()
            .map(|t| t.format("%:z").to_string().replace('-', "−"))
            .unwrap_or_default();
        format!("{} (UTC{offset})", self.time.format("%Y-%m-%d %H:%M"))
    }

    /// "Today", "Yesterday", or e.g. "Mon Dec 14".
    pub fn day_label(&self, today: chrono::NaiveDate) -> String {
        let d = self.time.date();
        if d == today {
            "Today".into()
        } else if today.pred_opt() == Some(d) {
            "Yesterday".into()
        } else {
            d.format("%a %b %-d").to_string()
        }
    }

    pub fn age(&self, now: NaiveDateTime) -> String {
        human_age(now - self.time)
    }
}

fn human_age(d: chrono::TimeDelta) -> String {
    let mins = d.num_minutes();
    if mins < 0 {
        "in the future?".into()
    } else if mins < 60 {
        format!("{mins} min ago")
    } else if mins < 48 * 60 {
        format!("{} h ago", mins / 60)
    } else {
        format!("{} days ago", mins / (60 * 24))
    }
}

/// Lists snapshots, newest first. Entries whose names don't match are skipped
/// (and reported separately so the page can say so).
pub fn list(dir: &Path, zone: NameZone) -> std::io::Result<(Vec<Snapshot>, Vec<String>)> {
    let mut snaps = Vec::new();
    let mut unknown = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        match Snapshot::parse(&name, zone) {
            Some(s) => snaps.push(s),
            None => unknown.push(name),
        }
    }
    snaps.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.name.cmp(&b.name)));
    unknown.sort();
    Ok((snaps, unknown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sanoid_names() {
        let s = Snapshot::parse("autosnap_2026-12-16_16:17:32_daily", NameZone::Local).unwrap();
        assert_eq!(s.kind, "daily");
        assert_eq!(s.time.to_string(), "2026-12-16 16:17:32");
        // UTC names are shown in local time, whatever this machine's zone is.
        let u = Snapshot::parse("autosnap_2026-12-17_08:00:35_hourly", NameZone::Utc).unwrap();
        let expect = Utc.with_ymd_and_hms(2026, 12, 17, 8, 0, 35).unwrap().with_timezone(&Local).naive_local();
        assert_eq!(u.time, expect);
    }

    #[test]
    fn rejects_other_names() {
        for bad in [
            "manual_2026-12-16",
            "autosnap_2026-12-16_16:17:32_daily/../x",
            "autosnap_2026-12-16_16:17:32_minutely",
            "autosnap_2026-13-40_16:17:32_daily",
            "xautosnap_2026-12-16_16:17:32_daily",
        ] {
            assert!(Snapshot::parse(bad, NameZone::Utc).is_none(), "{bad}");
        }
    }

    #[test]
    fn lists_newest_first() {
        let dir = std::env::temp_dir().join(format!("anamnesis-snaptest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for n in [
            "autosnap_2026-12-14_00:00:01_daily",
            "autosnap_2026-12-16_09:00:01_hourly",
            "autosnap_2026-12-15_00:00:01_daily",
            "junk",
        ] {
            std::fs::create_dir_all(dir.join(n)).unwrap();
        }
        let (snaps, unknown) = list(&dir, NameZone::Local).unwrap();
        let names: Vec<_> = snaps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "autosnap_2026-12-16_09:00:01_hourly",
                "autosnap_2026-12-15_00:00:01_daily",
                "autosnap_2026-12-14_00:00:01_daily"
            ]
        );
        assert_eq!(unknown, ["junk"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn day_labels() {
        let s = Snapshot::parse("autosnap_2026-12-14_00:00:01_daily", NameZone::Local).unwrap();
        let d = |x: &str| chrono::NaiveDate::parse_from_str(x, "%Y-%m-%d").unwrap();
        assert_eq!(s.day_label(d("2026-12-14")), "Today");
        assert_eq!(s.day_label(d("2026-12-15")), "Yesterday");
        assert_eq!(s.day_label(d("2026-12-16")), "Mon Dec 14");
    }

    #[test]
    fn ages() {
        assert_eq!(human_age(chrono::TimeDelta::minutes(5)), "5 min ago");
        assert_eq!(human_age(chrono::TimeDelta::hours(3)), "3 h ago");
        assert_eq!(human_age(chrono::TimeDelta::days(9)), "9 days ago");
    }
}
