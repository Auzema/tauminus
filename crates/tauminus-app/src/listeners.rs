// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One passive, account-scoped snapshot of the TCP listener table.

use crate::ports::ExecRequest;
use base64::Engine as _;
use tauminus_domain::{HostRef, OsFamily};

const POSIX: &str = r#"uid=$(id -u) || exit 1
if [ "$(uname -s)" = Linux ] && command -v python3 >/dev/null; then
  exec python3 - <<'PYSCAN'
import ipaddress, os, socket, string, struct, sys
uid = os.geteuid()
sockets = {}
for filename in ('tcp', 'tcp6'):
    try:
        table = open('/proc/net/' + filename, encoding='ascii')
    except FileNotFoundError:
        if filename == 'tcp6': continue
        raise
    with table:
        next(table)
        for line in table:
            fields = line.split()
            if fields[3] != '0A' or int(fields[7]) != uid: continue
            addr, port = fields[1].split(':')
            packed = b''.join(int(addr[i:i+8], 16).to_bytes(4, sys.byteorder) for i in range(0, len(addr), 8))
            sockets[fields[9]] = (ipaddress.ip_address(packed), int(port, 16))
names = {}
for pid in os.listdir('/proc') if sockets else ():
    if not pid.isdecimal(): continue
    path = '/proc/' + pid
    try:
        if os.stat(path).st_uid != uid: continue
        with open(path + '/comm', 'rb') as f:
            name = f.read(256).decode('utf-8', 'replace').strip()
        for fd in os.listdir(path + '/fd'):
            try: link = os.readlink(path + '/fd/' + fd)
            except OSError: continue
            if link.startswith('socket:[') and link[8:-1] in sockets:
                names[link[8:-1]] = ''.join(c for c in name if c.isprintable())
    except OSError:
        continue
def listener_scopes():
    # /proc/net/tcp6 omits the bound interface. inet_diag reports it on the
    # socket itself, even when two interfaces use the same link-local address.
    scopes = {}
    with socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 4) as diag:
        diag.settimeout(2)
        query = struct.pack('=BBBBI', socket.AF_INET6, socket.IPPROTO_TCP, 0, 0, 1 << 10) + bytes(48)
        diag.sendto(struct.pack('=IHHII', 16 + len(query), 20, 0x301, 1, 0) + query, (0, 0))
        while True:
            data, peer = diag.recvfrom(65536)
            if peer[0] != 0: continue
            at = 0
            while at + 16 <= len(data):
                length, kind, flags, seq, _ = struct.unpack_from('=IHHII', data, at)
                if length < 16 or at + length > len(data): return {}
                msg = data[at + 16:at + length]
                at += (length + 3) & ~3
                if seq != 1: continue
                if flags & 0x10 or kind == 2: return {}
                if kind == 3: return scopes
                if kind != 20 or len(msg) < 72: continue
                index, = struct.unpack_from('=I', msg, 40)
                owner, inode = struct.unpack_from('=II', msg, 64)
                if owner == uid and index and str(inode) in sockets:
                    ip, port = sockets[str(inode)]
                    if msg[8:24] == ip.packed and int.from_bytes(msg[4:6], 'big') == port:
                        try:
                            name = socket.if_indextoname(index)
                        except OSError:
                            continue
                        # SSH resolves this text on the host. A decimal zone can
                        # mean a different interface on name-first resolvers.
                        if (not name.isdecimal() and
                                all(c in string.ascii_letters + string.digits + '_.-' for c in name)):
                            scopes[str(inode)] = name
try:
    scopes = listener_scopes() if any(ip.version == 6 and ip.is_link_local for ip, _ in sockets.values()) else {}
except OSError:
    scopes = {}
for inode, (address, port) in sockets.items():
    if inode in scopes and address.version == 6 and address.is_link_local:
        address = str(address) + '%' + scopes[inode]
    print('p0', 'c' + names.get(inode, ''), 'n' + str(address) + ':' + str(port), sep='\n')
PYSCAN
fi
command -v lsof >/dev/null || { echo 'lsof is unavailable on this host' >&2; exit 1; }
# BusyBox lsof ignores selection flags and prints an unrelated file table.
if ! lsof -h 2>&1 | grep -q -- '-F'; then
  echo 'This host needs full lsof with field output or Linux python3' >&2
  exit 1
fi
lsof -nP -a -u "$uid" -iTCP -sTCP:LISTEN -Fpcutn
status=$?
# lsof returns 1 for an empty selection. Diagnostics are handled by the caller.
[ "$status" -le 1 ]"#;

const WINDOWS: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$mine = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$listeners = @(Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetTCPConnection -Filter 'State = 2')
foreach ($group in ($listeners | Group-Object OwningProcess)) {
  $proc = Get-CimInstance Win32_Process -Filter ("ProcessId=" + [int]$group.Name)
  if (!$proc) { continue }
  $owner = Invoke-CimMethod -InputObject $proc -MethodName GetOwnerSid -ErrorAction SilentlyContinue
  if (!$owner -or $owner.ReturnValue -ne 0 -or $owner.Sid -ne $mine) { continue }
  Write-Output ('p' + $group.Name)
  Write-Output ('c' + ($proc.Name -replace '[\p{C}]',''))
  foreach ($socket in $group.Group) {
    $address = $socket.LocalAddress
    if ($address.Contains(':')) { $address = '[' + $address + ']' }
    Write-Output ('n' + $address + ':' + $socket.LocalPort)
  }
}
} catch {
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}"#;

/// The only command used by the inspector's explicit Scan ports action.
pub fn request(host: &HostRef, family: OsFamily) -> ExecRequest {
    let argv = match family {
        OsFamily::Posix => vec!["sh".into(), "-c".into(), POSIX.into()],
        OsFamily::Windows => {
            // No quoting depends on which shell the Windows OpenSSH account uses.
            let script = match host {
                HostRef::Local => include_str!("listeners_local_windows.ps1"),
                HostRef::Saved(_) => WINDOWS,
            };
            let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
            vec![
                "powershell.exe".into(),
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-EncodedCommand".into(),
                base64::engine::general_purpose::STANDARD.encode(bytes),
            ]
        }
    };
    let mut request = ExecRequest::new(argv).with_stderr(1024);
    request.max_output = 1024 * 1024;
    request.live_only = true;
    request
}

#[cfg(all(test, target_os = "linux"))]
#[test]
#[ignore = "requires unshare, network namespace permissions, iproute2 and Python 3"]
fn scanned_zone_routes_to_the_bound_interface_when_another_has_a_numeric_name() {
    let status = std::process::Command::new("unshare")
        .args([
            "--net",
            "python3",
            "-c",
            include_str!("listeners_scope_test.py"),
            POSIX,
        ])
        .status()
        .unwrap();
    assert!(status.success());
}
