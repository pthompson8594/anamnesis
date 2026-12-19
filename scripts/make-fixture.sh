#!/usr/bin/env bash
# Builds fixture/ : a fake NAS with sanoid-style snapshots, a Samba recycle bin
# and canned smbd_audit journal lines, re-creating the 2026-12-15 incident
# (three Expanse S02 episodes deleted). Also writes fixture/config.toml.
#
# Usage: scripts/make-fixture.sh [password]   (default password: dev)
# Videos are sparse files, so the fixture takes almost no disk space.
set -euo pipefail

cd "$(dirname "$0")/.."
ROOT=$PWD/fixture
PASSWORD=${1:-dev}

[[ -d $ROOT ]] && chmod -R u+w "$ROOT"   # snapshots were made read-only
rm -rf "$ROOT"
NAS=$ROOT/NAS
SNAPDIR=$NAS/.zfs/snapshot
BIN=$NAS/.recycle/pthompson13
mkdir -p "$SNAPDIR" "$BIN" "$ROOT/state"

# mkfile <path> <size> <mtime>
mkfile() {
  mkdir -p "$(dirname "$1")"
  truncate -s "$2" "$1"
  touch -m -d "$3" "$1"
}

S2="Media/Video/TV Shows/The Expanse/Season 02"
S1="Media/Video/TV Shows/The Expanse/Season 01"

# The NAS as it was on 2026-12-14: build it in a staging tree.
STAGE=$ROOT/stage
for i in 01 02 03 04 05 06 07 08 09 10; do
  mkfile "$STAGE/$S1/The Expanse - S01E$i.mkv" 1400M "2024-03-0$((10#$i % 9 + 1)) 21:00"
done
for i in 01 02 03 04 05 06 07 08 09 10 11 12 13; do
  mkfile "$STAGE/$S2/The Expanse - S02E$i.mkv" 1500M "2024-05-11 20:$i"
done
mkfile "$STAGE/$S2/The Expanse - S02E01.en.srt" 48K "2024-05-11 20:30"
mkfile "$STAGE/Media/Music/Albums/Some Band/01 - Opening.flac" 31M "2023-08-01 12:00"
mkfile "$STAGE/Projects/Archive/thesis-final.pdf" 3M "2019-04-22 09:15"
mkfile "$STAGE/Projects/Archive/notes.txt" 4K "2025-06-01 10:00"
mkfile "$STAGE/Documents/Taxes/2025.pdf" 600K "2026-04-20 18:00"
mkfile "$STAGE/README-WINDOWS.txt" 1K "2026-12-01 09:00"

# snap <name>: freeze the staging tree as a snapshot (read-only like ZFS).
snap() {
  cp -a --sparse=always "$STAGE" "$SNAPDIR/$1"
}

snap "autosnap_2026-12-07_00:00:01_weekly"
snap "autosnap_2026-12-14_00:00:01_daily"
snap "autosnap_2026-12-15_00:00:01_daily"
for h in 12 13 14 15 16 17 18; do
  snap "autosnap_2026-12-15_$h:00:01_hourly"
done

# 2026-12-15 ~18:42: the incident. Three episodes vanish (no bin back then),
# subtitles get re-synced (changed), and a new episode file appears.
rm "$STAGE/$S2/The Expanse - S02E04.mkv" "$STAGE/$S2/The Expanse - S02E05.mkv" "$STAGE/$S2/The Expanse - S02E06.mkv"
mkfile "$STAGE/$S2/The Expanse - S02E01.en.srt" 49K "2026-12-15 18:40"
mkfile "$STAGE/$S2/The Expanse - S02E14 (bonus).mkv" 900M "2026-12-15 18:45"
snap "autosnap_2026-12-15_19:00:01_hourly"
snap "autosnap_2026-12-15_20:00:01_hourly"

# 2026-12-16: NAS rebuilt with the recycle bin. Some deletes go to the bin
# (keeptree: original structure kept under .recycle/<user>/).
snap "autosnap_2026-12-16_00:00:01_daily"
for h in 09 10 11 12 13 14 15 16; do
  snap "autosnap_2026-12-16_$h:00:01_hourly"
done

# binfile <relpath-under-bin> <size> <mtime> <deleted-at (atime, set by recycle:touch)>
binfile() {
  mkfile "$BIN/$1" "$2" "$3"
  touch -a -d "$4" "$BIN/$1"
}
mv "$STAGE/README-WINDOWS.txt" "$BIN/README-WINDOWS.txt"; touch -a -d "2026-12-16 15:02" "$BIN/README-WINDOWS.txt"
mkdir -p "$BIN/Projects/Archive"
mv "$STAGE/Projects/Archive/notes.txt" "$BIN/Projects/Archive/notes.txt"
touch -a -d "2026-12-16 16:20" "$BIN/Projects/Archive/notes.txt"
# notes.txt was recreated and deleted again: recycle:versions names the second one "Copy #1 of".
binfile "Projects/Archive/Copy #1 of notes.txt" 5K "2026-12-16 16:30" "2026-12-16 16:40"
# An old item close to the 30-day cleanup.
binfile "Media/Video/old-trailer.mp4" 120M "2025-01-01 12:00" "2026-11-18 10:00"

# Live NAS = final state of the staging tree.
mv "$STAGE"/* "$NAS"/
# A symlink pointing outside the NAS: Anamnesis must list it but never follow it.
ln -s /etc "$NAS/Projects/etc-link"
rmdir "$STAGE"
chmod -R a-w "$SNAPDIR"/*   # snapshots are read-only

# Canned journal: what `journalctl -t smbd_audit -o json` prints, one object per line.
# __REALTIME_TIMESTAMP is microseconds since the epoch.
us() { echo "$(date -d "$1" +%s)000000"; }
audit() {
  printf '{"__REALTIME_TIMESTAMP":"%s","SYSLOG_IDENTIFIER":"smbd_audit","_HOSTNAME":"hermes","MESSAGE":"%s"}\n' "$(us "$1")" "$2"
}
J=$ROOT/journal.jsonl
{
  audit "2026-12-16 15:01" "pam_unix(samba:session): session opened for user pthompson13"
  audit "2026-12-16 15:02" "pthompson13|192.168.11.53|patrick-desktop|unlinkat|ok|/NAS/README-WINDOWS.txt"
  audit "2026-12-16 16:10" "pthompson13|192.168.11.53|patrick-desktop|mkdirat|ok|/NAS/Projects/Scratch"
  audit "2026-12-16 16:20" "pthompson13|192.168.11.53|patrick-desktop|unlinkat|ok|/NAS/Projects/Archive/notes.txt"
  audit "2026-12-16 16:40" "pthompson13|192.168.11.53|patrick-desktop|unlinkat|ok|/NAS/Projects/Archive/notes.txt"
  # Rename format confirmed on hermes 2026-12-17: ...|renameat|ok|<old path>|<new path>
  audit "2026-12-16 16:45" "pthompson13|192.168.11.53|patrick-desktop|renameat|ok|/NAS/Documents/Taxes/2025.pdf|/NAS/Documents/Taxes/2025-filed.pdf"
} > "$J"

# Config pointing at the fixture (relative paths resolve from fixture/).
if [[ -n ${ANAMNESIS_BIN:-} ]]; then
  HASH=$(printf '%s\n' "$PASSWORD" | "$ANAMNESIS_BIN" hash-password)
else
  HASH=$(printf '%s\n' "$PASSWORD" | ~/.cargo/bin/cargo run -q -- hash-password)
fi
cat > "$ROOT/config.toml" <<EOF
# Generated by scripts/make-fixture.sh. Login: pthompson13 / $PASSWORD
listen = "127.0.0.1:8585"
nas_root = "NAS"
snapshot_dir = "NAS/.zfs/snapshot"
snapshot_name_zone = "local"     # fixture names are written in local time
recycle_dir = "NAS/.recycle"
state_dir = "state"
journal_cmd = ["cat", "$J"]
password_hash = "$HASH"
EOF

echo "fixture ready: $ROOT"
echo "run: ~/.cargo/bin/cargo run -- --config fixture/config.toml serve"
echo "open http://127.0.0.1:8585  (pthompson13 / $PASSWORD)"
