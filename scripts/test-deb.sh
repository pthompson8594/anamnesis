#!/usr/bin/env bash
# Installs target/debian/anamnesis_*.deb in a throwaway Debian 13 container
# running systemd, sets it up for a user, restores from a snapshot and the
# recycle bin over HTTP, then upgrades, removes and purges it. Needs podman.
#
#   scripts/test-deb.sh                      # no namespaces (like an LXC without nesting)
#   scripts/test-deb.sh --cap-add SYS_ADMIN  # namespaces allowed (LXC with nesting=1)
set -u
cd "$(dirname "$0")/.."
IMG=localhost/anamnesis-debian13-systemd
if ! podman image exists $IMG; then
  podman run --name anamnesis-build docker.io/library/debian:trixie-slim bash -c \
    'apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv curl >/dev/null' \
    && podman commit -q anamnesis-build $IMG >/dev/null; podman rm -f anamnesis-build >/dev/null
fi
C=anamnesis-deb-test
podman rm -f $C >/dev/null 2>&1
podman run -d --name $C --systemd=always "$@" -p 127.0.0.1:18585:8585 -v ./target/debian:/pkg:ro,Z $IMG /sbin/init >/dev/null
for i in $(seq 30); do podman exec $C systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break; sleep 1; done
X() { podman exec $C bash -c "$1"; }
X 'userdel -r node >/dev/null 2>&1; id -u 1000 >/dev/null 2>&1 && userdel -r $(id -nu 1000) >/dev/null 2>&1; useradd -m -u 1000 -s /bin/bash pthompson13
S=/NAS/.zfs/snapshot/autosnap_2026-12-15_12:00:01_hourly
mkdir -p /NAS/Docs $S/Docs /NAS/.recycle/pthompson13/Docs
echo keep > /NAS/Docs/a.txt; cp -a /NAS/Docs/a.txt $S/Docs/
echo gone > $S/Docs/lost.txt; echo binned > /NAS/.recycle/pthompson13/Docs/old.txt
mkdir -p /NAS/.recycle/pthompson13/Media; head -c 1048576 /dev/zero > /NAS/.recycle/pthompson13/Media/big.mkv; chown -R 1000:1000 /NAS'
echo "== install"; X 'dpkg -i /pkg/anamnesis_*.deb 2>&1 | grep -E "anamnesis:|Setting up"'
echo "== drop-in: $(X 'ls /etc/systemd/system/anamnesis@.service.d/ 2>/dev/null || echo none')"
X 'su - pthompson13 -c "echo testpw | anamnesis init" >/dev/null && systemctl enable --now anamnesis@pthompson13 2>/dev/null'
for i in $(seq 20); do curl -s -o /dev/null http://127.0.0.1:18585/ && break; sleep 0.5; done
echo "== service: $(X 'systemctl is-active anamnesis@pthompson13')"
U="-u pthompson13:testpw"; B=http://127.0.0.1:18585; H=(-H 'Content-Type: application/json' -H "Origin: $B")
echo "== pages: $(for p in /explore /recycle /activity /api/snapshots; do curl -s -o /dev/null -w '%{http_code} ' $U $B$p; done) wrongpw=$(curl -s -o /dev/null -w '%{http_code}' -u pthompson13:x $B/explore)"
curl -s $U "${H[@]}" -X POST $B/api/restore -d '{"kind":"snapshot","snap":"autosnap_2026-12-15_12:00:01_hourly","paths":["Docs/lost.txt"]}' >/dev/null
curl -s $U "${H[@]}" -X POST $B/api/restore -d '{"kind":"recycle","paths":["pthompson13/Docs/old.txt"]}' >/dev/null
curl -s $U "${H[@]}" -X POST $B/api/recycle/delete -d '{"paths":["pthompson13/Media/big.mkv"]}' >/dev/null
sleep 1.5
echo "== bin after delete: $(X 'find /NAS/.recycle | sort | tr "\n" " "')"
echo "== jobs: $(curl -s $U $B/api/jobs | python3 -c 'import json,sys; print([(j["kind"],j["state"],[r["ok"] for r in j["results"]]) for j in json.load(sys.stdin)])')"
echo "== files:"; X 'ls -ln /NAS/Docs; cat /NAS/Docs/lost.txt /NAS/Docs/old.txt'
echo "== restore log lines: $(X 'wc -l < /var/lib/anamnesis/pthompson13/restores.log')"
echo "== sandbox: ProtectSystem=$(X 'systemctl show -p ProtectSystem --value anamnesis@pthompson13')"
echo "== upgrade:"; X 'dpkg -i /pkg/anamnesis_*.deb >/dev/null 2>&1; sleep 2; systemctl is-active anamnesis@pthompson13'
echo "== remove:"; X 'dpkg -r anamnesis >/dev/null 2>&1; systemctl is-active anamnesis@pthompson13; ls /usr/bin/anamnesis 2>&1 | tail -1; ls -d /var/lib/anamnesis'
echo "== purge:"; X 'dpkg -P anamnesis >/dev/null 2>&1; ls -d /var/lib/anamnesis /etc/systemd/system/anamnesis@.service.d 2>&1; ls /home/pthompson13/.config/anamnesis'
podman rm -f $C >/dev/null
