#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -euo pipefail
if [[ $# -ne 3 ]]; then
    echo "Usage: $0 <desktop test binary> <Herdr Core 0.1.22 binary> <OpenSSH and tmux Docker image>" >&2
    exit 2
fi

test_bin=$(realpath "$1")
herdr_bin=$(realpath "$2")
image=$3
test -x "$test_bin"
test -x "$herdr_bin"
scratch=$(mktemp -d /tmp/tauminus-124-desktop-fixture.XXXXXX)
container=
cleanup() {
    if [[ -n $container ]]; then docker rm --force "$container" >/dev/null 2>&1 || true; fi
    rm -rf -- "$scratch"
}
trap cleanup EXIT
ssh-keygen -q -t ed25519 -N '' -f "$scratch/client"
container=$(docker run --pull never --rm -d --publish 127.0.0.1::2222 \
    --mount "type=bind,source=$scratch/client.pub,target=/fixture-authorized,readonly" \
    --mount "type=bind,source=$herdr_bin,target=/opt/herdr-core,readonly" \
    "$image" /bin/sh -ec '
      mkdir -p /run/sshd /tmp/snapshot-fixture
      chmod 700 /tmp/snapshot-fixture
      ssh-keygen -q -t ed25519 -N "" -f /tmp/snapshot-fixture/host
      cat > /tmp/snapshot-fixture/sshd_config <<EOF
Port 2222
ListenAddress 0.0.0.0
HostKey /tmp/snapshot-fixture/host
AuthorizedKeysFile /fixture-authorized
PermitRootLogin yes
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
UsePAM no
StrictModes no
AllowStreamLocalForwarding yes
Subsystem sftp internal-sftp
SetEnv XDG_RUNTIME_DIR=/tmp/snapshot-fixture
EOF
      exec /usr/sbin/sshd -D -e -f /tmp/snapshot-fixture/sshd_config
    ')
for ((i=0; i<30; i++)); do
    if docker exec "$container" test -f /tmp/snapshot-fixture/host.pub; then break; fi
    sleep .2
done
port=$(docker port "$container" 2222/tcp | sed 's/.*://')
fingerprint=$(docker exec "$container" ssh-keygen -lf /tmp/snapshot-fixture/host.pub | awk '{print $2}')
run_case() {
    printf "\n%s\n" "$1"
    TAUMINUS_SNAPSHOT_PORT="$port" TAUMINUS_SNAPSHOT_KEY="$scratch/client" \
        TAUMINUS_SNAPSHOT_FINGERPRINT="$fingerprint" TAUMINUS_SNAPSHOT_EXPECTED="$1" \
        TAUMINUS_SNAPSHOT_OFFSET="${2:-0}" "$test_bin" --exact --ignored \
        host_links::tests::a_saved_link_reports_the_openssh_fixture_snapshot
}
run_case absent
docker exec "$container" test ! -e /tmp/snapshot-fixture/herdr-core/default.sock
docker exec "$container" test ! -e /root/.local/state/tauminus/agents/events.jsonl
offset=$(docker exec -i -e XDG_RUNTIME_DIR=/tmp/snapshot-fixture "$container" /bin/sh -s <<'PRESENT'
set -eu
tmux -L default -f /dev/null new-session -d -s snapshot '/bin/sleep 180'
/opt/herdr-core server start --json >/tmp/snapshot-fixture/start.json
perl -MIO::Socket::UNIX -MSocket=SOCK_STREAM -e '
  my $s=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Peer=>"/tmp/snapshot-fixture/herdr-core/default.sock") or die $!;
  $s->autoflush(1);
  print $s qq|{"jsonrpc":"2.0","id":1,"method":"terminal.run","params":{"argv":["/bin/sleep","180"],"name":"snapshot-fixture","cwd":"/tmp","no_parent":true,"wait":false}}\n|;
  my $line=<$s>; die "$line" unless defined $line and $line =~ /"address":"t1"/;
'
mkdir -p /root/.local/state/tauminus/agents
journal=/root/.local/state/tauminus/agents/events.jsonl
umask 077
printf '%s\n' '{"generation":3,"created_ms":1000}' '{"agent":"fixture"}' >"$journal"
wc -c <"$journal"
printf '%s' '{"partial"' >>"$journal"
PRESENT
)
run_case present "$offset"
docker exec "$container" chmod 0644 /root/.local/state/tauminus/agents/events.jsonl
run_case journal-failed
docker exec "$container" chmod 0600 /root/.local/state/tauminus/agents/events.jsonl
docker exec -e XDG_RUNTIME_DIR=/tmp/snapshot-fixture "$container" /opt/herdr-core server stop --json
docker exec "$container" perl -MIO::Socket::UNIX -MSocket=SOCK_STREAM -e '
  my $s=IO::Socket::UNIX->new(Type=>SOCK_STREAM,Local=>"/tmp/snapshot-fixture/herdr-core/default.sock",Listen=>1) or die $!;
  close $s;
'
run_case herdr-failed
docker exec "$container" chmod a-x /usr/bin/tmux
run_case tmux-failed
