# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
try {
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -Name ListenerProcess -Namespace Inspector -UsingNamespace Microsoft.Win32.SafeHandles,System.Security.Principal,System.Text -MemberDefinition @'
[DllImport("kernel32.dll")]
static extern SafeProcessHandle OpenProcess(uint access, bool inherit, uint pid);
[DllImport("advapi32.dll")]
static extern bool OpenProcessToken(SafeProcessHandle process, uint access, out SafeAccessTokenHandle token);
[DllImport("kernel32.dll")]
static extern bool GetProcessTimes(SafeProcessHandle process, out long created, out long exited, out long kernel, out long user);
[DllImport("kernel32.dll", CharSet = CharSet.Unicode)]
static extern bool QueryFullProcessImageName(SafeProcessHandle process, uint flags, StringBuilder path, ref int length);

// Hold one process handle across identity, creation time and image queries.
public static string OwnedName(uint pid, SecurityIdentifier mine, out long created) {
    created = 0;
    using (var process = OpenProcess(0x1000, false, pid)) { // PROCESS_QUERY_LIMITED_INFORMATION
        SafeAccessTokenHandle token;
        if (process.IsInvalid || !OpenProcessToken(process, 8, out token)) return null; // TOKEN_QUERY
        using (token)
        using (var identity = new WindowsIdentity(token.DangerousGetHandle())) {
            if (!mine.Equals(identity.User)) return null;
        }
        long exited, kernel, user;
        if (!GetProcessTimes(process, out created, out exited, out kernel, out user)) return null;
        int length = 32768;
        var path = new StringBuilder(length);
        return QueryFullProcessImageName(process, 0, path, ref length)
            ? System.IO.Path.GetFileName(path.ToString()) : "";
    }
}
'@
$mine = [Security.Principal.WindowsIdentity]::GetCurrent().User
$snapshotStart = [DateTime]::UtcNow.ToFileTimeUtc()
$listeners = Get-CimInstance -Namespace root/StandardCimv2 -ClassName MSFT_NetTCPConnection -Filter 'State = 2'
foreach ($group in ($listeners | Group-Object OwningProcess)) {
  [long]$created = 0
  $name = [Inspector.ListenerProcess]::OwnedName([uint32]$group.Name, $mine, [ref]$created)
  # A process that started after the query began could have reused a reported PID.
  if ($null -eq $name -or $created -gt $snapshotStart) { continue }
  Write-Output ('p' + $group.Name)
  Write-Output ('c' + ($name -replace '[\p{C}]',''))
  foreach ($socket in $group.Group) {
    $address = $socket.LocalAddress
    if ($address.Contains(':')) { $address = '[' + $address + ']' }
    Write-Output ('n' + $address + ':' + $socket.LocalPort)
  }
}
} catch {
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}
