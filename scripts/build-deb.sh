#!/usr/bin/env bash
# Builds target/debian/anamnesis_<version>-<rev>_amd64.deb: a static (musl)
# binary plus a systemd template unit, for Debian 12/13 (hermes is Debian 13).
# Needs only ar, tar, xz (no dpkg-deb), so it builds on the Arch PC.
#
# Usage: scripts/build-deb.sh [debian-revision]   (default 1)
set -euo pipefail
cd "$(dirname "$0")/.."
REV=${1:-1}
CARGO=${CARGO:-$HOME/.cargo/bin/cargo}
NAME=anamnesis
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
ARCH=amd64
TARGET=x86_64-unknown-linux-musl

"$CARGO" build --release --target "$TARGET"
BIN=target/$TARGET/release/$NAME
strip "$BIN"
# A static binary is what makes it run on Debian's older glibc.
file "$BIN" | grep -q 'static' || { echo "binary is not static" >&2; exit 1; }

OUT=target/debian
STAGE=$OUT/stage
rm -rf "$STAGE"
mkdir -p "$STAGE/root" "$STAGE/control"
R=$STAGE/root

install -Dm755 "$BIN"                          "$R/usr/bin/$NAME"
install -Dm644 packaging/anamnesis@.service   "$R/usr/lib/systemd/system/anamnesis@.service"
install -Dm644 README.md                        "$R/usr/share/doc/$NAME/README.md"
install -Dm644 packaging/config.example.toml    "$R/usr/share/doc/$NAME/config.example.toml"
install -Dm644 packaging/copyright              "$R/usr/share/doc/$NAME/copyright"
DATE=$(date -R)
printf '%s (%s-%s) unstable; urgency=low\n\n  * 0.2.3: gentler change scan: paced to 25%% duty, lowest CPU priority,\n    stops when no page is watching, results kept 5 minutes.\n  * 0.2.2: snapshot names read as UTC (snapshot_name_zone); change scan\n    refreshed after restores/deletes and when a folder no longer matches it.\n  * 0.2.1: app icon (tab, header, home screen).\n  * 0.2.0: renamed from mnemosyne (name taken in Debian); delete items from
    and empty the recycle bin.\n  * 0.1.0: first release.\n\n -- Patrick (pthompson13) <pthompson13@hermes>  %s\n' \
    "$NAME" "$VERSION" "$REV" "$DATE" | gzip -9n > "$R/usr/share/doc/$NAME/changelog.Debian.gz"
chmod 644 "$R/usr/share/doc/$NAME/changelog.Debian.gz"

SIZE_KB=$(du -sk --apparent-size "$R" | cut -f1)
cat > "$STAGE/control/control" <<CTRL
Package: $NAME
Version: $VERSION-$REV
Architecture: $ARCH
Maintainer: Patrick (pthompson13) <pthompson13@hermes>
Installed-Size: $SIZE_KB
Depends: libc-bin
Recommends: systemd
Conflicts: mnemosyne (<< 1.0)
Replaces: mnemosyne (<< 1.0)
Section: admin
Priority: optional
Description: browse NAS ZFS snapshots and the Samba recycle bin, and restore files
 Anamnesis is a small web app for a home NAS. It shows the ZFS snapshots,
 the Samba recycle bin and the Samba delete log (full_audit) in one place,
 and restores files with a click. It never rolls back or overwrites
 anything: restored files that would collide are placed alongside as
 "name (restored <date time>)". The only deletes are recycle-bin items
 the user explicitly asks to remove.
 .
 Formerly called mnemosyne (0.1.x); replaces that local package, not
 Debian's unrelated flash-card program of the same name.
 .
 Runs as a normal user via the systemd template unit anamnesis@<user>.
CTRL
install -m755 packaging/postinst packaging/prerm packaging/postrm "$STAGE/control/"
(cd "$R" && find . -type f -printf '%P\0' | sort -z | xargs -0 md5sum) > "$STAGE/control/md5sums"

TAR=(tar --owner=0 --group=0 --numeric-owner --sort=name --mtime="@$(git log -1 --format=%ct 2>/dev/null || date +%s)" -cJf)
DEB=$OUT/${NAME}_${VERSION}-${REV}_${ARCH}.deb
rm -f "$DEB" "$STAGE"/*.tar.xz "$STAGE/debian-binary"
echo "2.0" > "$STAGE/debian-binary"
(cd "$STAGE/control" && "${TAR[@]}" ../control.tar.xz .)
(cd "$R" && "${TAR[@]}" ../data.tar.xz .)
# Member order matters: debian-binary, control, data.
(cd "$STAGE" && ar rcD "../$(basename "$DEB")" debian-binary control.tar.xz data.tar.xz)
ls -l "$DEB"
