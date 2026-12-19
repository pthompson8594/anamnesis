# Anamnesis

A small web app on **hermes** that answers "what happened to my files, and give
them back": it shows the NAS's ZFS snapshots, the Samba recycle bin and the
delete log in one place, and restores files with a click. It never rolls back
or overwrites anything, and the only thing it ever deletes is what you ask it to
remove from the recycle bin.

Open `http://hermes:8585` on the LAN (one login, HTTP Basic auth).

## What it does

- **Snapshots**: a file-manager view of any snapshot, compared with the live NAS.
  - Pick a snapshot from the **calendar**: days that have snapshots are highlighted, with
    markers for daily and weekly ones. **◀ / ▶** (or `[` / `]`) step to the next older or
    newer snapshot and stay in the same folder.
  - Deleted files show in place in red, changed files get a badge, new files are greyed out.
  - Folders with changes further down get a **● changes inside** marker, from a
    background scan of the whole snapshot. The **Changes** tab and the
    **Next change ▸** button (shortcut `N`) jump straight to the folders
    where things changed.
  - Select items (click, Ctrl/Shift-click, Ctrl+A) and press **Restore**, or right-click.
    You can also **Open** a file (preview, with video seeking) or **Download** it to check it first.
- **Recycle bin**: everything in `/NAS/.recycle`, showing:
  - where it came from;
  - when it was deleted, and who deleted it from which machine (taken from the delete log);
  - the days left before cleanup;
  - older versions (`Copy #N of`).

  Restore moves the item back. **Delete…** (or the Del key) removes the selected
  items for good, and **Empty bin…** removes everything shown after you type
  `empty`. Use these to free space after deleting big files on purpose. Both
  run as jobs and are recorded in the log with who did them. Only files and
  links inside the bin are deleted: never folders directly, never through a
  symlink, and nothing if `recycle_dir` contains the NAS or its snapshots.
  Copies kept in snapshots hold their disk space until those snapshots expire.
- **Activity**:
  - the delete log (deletes, renames, new folders), with filters;
  - every restore, with who did it, from which machine, and the result;
  - **Where did this go?**: type a path or part of a name to see its log history,
    any recycle-bin copies, whether it exists now, and the newest snapshot that
    still has it, with a link straight to that snapshot.

**Restore rules:**
- Nothing is overwritten. If the name is taken, the restored copy goes next to it
  as `name (restored 2026-12-16 14.05).ext`.
- Folder restores merge: missing files come back, and identical files are left alone.
- Copies keep their permissions and modification time, and the size is checked afterwards.
- Big restores run in the background with a progress panel and a Cancel button.
- Every restore is written to `~/.local/state/anamnesis/restores.log` before
  anything is touched, and again when it finishes.

## Develop

```sh
scripts/make-fixture.sh                                   # fake NAS in fixture/ (login pthompson13 / dev)
~/.cargo/bin/cargo run -- --config fixture/config.toml serve
# open http://127.0.0.1:8585
~/.cargo/bin/cargo test
```

`cargo` is not on PATH in Patrick's shell, so use `~/.cargo/bin/cargo` or run
`source ~/.cargo/env` first.

The fixture recreates the 2026-12-15 incident: The Expanse S02E04–06 are deleted
from the live side, and the recycle bin holds a few items with canned delete-log
entries. The videos are sparse files, so the fixture takes almost no disk space,
until you restore one.

The code, in `src/`:

| File | What |
|---|---|
| `main.rs` | CLI: `serve`, `init`, `hash-password` |
| `config.rs` | config file, every path configurable |
| `auth.rs` | Basic auth against an argon2 hash |
| `paths.rs` | path safety: relative paths only, no `..`, never through symlinks |
| `snapshots.rs` | sanoid snapshot names, listed fresh on every request |
| `listing.rs` | one-folder listing and compare |
| `scan.rs` | background "changes below" scan |
| `restore.rs` | the restore engine (no-overwrite copy and move) |
| `jobs.rs` | restore queue, progress, restore log |
| `recycle.rs` | recycle bin, `Copy #N of` names |
| `journal.rs` | `journalctl -t smbd_audit -o json` parsing |
| `who.rs` | client host names (`getent hosts`) |
| `web.rs` | routes, pages and JSON API |

The pages are Askama templates in `templates/`. The JavaScript in `static/` is
plain JS built into the binary, with no build step.

## Install (Debian package)

Build the package on the PC. It contains a static binary, so it runs on Debian 12 and 13:

```sh
scripts/build-deb.sh            # -> target/debian/anamnesis_0.1.0-1_amd64.deb
scripts/test-deb.sh             # optional: full install test in a Debian 13 container (podman)
```

On hermes:

```sh
scp target/debian/anamnesis_0.1.0-1_amd64.deb pthompson13@hermes:/tmp/   # from the PC

# as root (pct enter 122 on zues):
apt install /tmp/anamnesis_0.1.0-1_amd64.deb

# as pthompson13: create the config and pick the web password
anamnesis init

# as root: start it for that user
systemctl enable --now anamnesis@pthompson13
```

Then open `http://hermes:8585`.

**What the package installs:**
- `/usr/bin/anamnesis`.
- The systemd template unit `anamnesis@.service`. It runs as the user named after the `@`,
  never as root.
- Docs and an example config in `/usr/share/doc/anamnesis/`.

**Where things live:**
- **Config:** `~/.config/anamnesis/config.toml`, owned by the user, so it can be edited without root.
  Restart the service after editing it.
- **Restore log:** `/var/lib/anamnesis/<user>/restores.log`.

**Sandboxing:** the service is sandboxed with a read-only system, read-only home folders, and only
`/NAS` writable. An unprivileged LXC container without "nesting" can't set that sandbox up.
The package checks for this when it installs, and if needed writes
`/etc/systemd/system/anamnesis@.service.d/50-no-sandbox.conf`, which turns off just those
options. The service still runs as the user.

**If your NAS is not at `/NAS`:** run `systemctl edit anamnesis@pthompson13` and add
`[Service]` / `ReadWritePaths=/your/nas`.

**Upgrade:** install the new `.deb` the same way. Running instances restart by themselves.

**Remove:** `apt remove anamnesis`. `apt purge anamnesis` also deletes the restore logs.
Users' own config files are kept either way.

While you have root on hermes, consider giving `pthompson13` sudo, so later upgrades don't
need Proxmox access.

Then test it end to end: create a file, wait for a snapshot, delete it through
Samba, and restore it from both the recycle bin and the snapshot.

### Moving from the old name (mnemosyne 0.1.x)

Anamnesis was first packaged as `mnemosyne`, a name Debian already uses for an
unrelated flash-card program. To switch over on hermes:

```sh
sudo systemctl disable --now mnemosyne@pthompson13
sudo dpkg -i /tmp/anamnesis_0.2.3-1_amd64.deb      # removes the old package, copies the restore log
mv ~/.config/mnemosyne ~/.config/anamnesis
sudo systemctl enable --now anamnesis@pthompson13
sudo apt purge mnemosyne                              # if it is still listed as "rc"
```

Use `dpkg -i` here, not `apt install`: apt may "solve" the conflict by
upgrading the old package to Debian's flash-card `mnemosyne` instead of
removing it. If that happened, `sudo apt purge mnemosyne && sudo apt autoremove --purge`.

Update any sudoers rule that names `mnemosyne@pthompson13` to `anamnesis@pthompson13`.

## Known gaps

- The format of the delete log's **rename** lines is assumed to be
  `…|renameat|ok|/NAS/old|/NAS/new`. Check it on hermes by renaming a test file
  over the share and running `journalctl -t smbd_audit -n 5`. The parser keeps
  all fields after the 5th as paths, so other layouts still display.
- **Folder download** (as a zip) is not built. Files download one at a time.
- Visual polish is still to come.
