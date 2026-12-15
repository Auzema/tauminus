# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Runs .github/actions/signpath/check-signed.ps1, the check of the files
# SignPath returns, on files signed here and checks that it passes the
# expected signed files and rejects every other set with its own error.
#
#   pwsh ci/test-check-signed.ps1
#
# Nothing leaves the machine. The files are two copies of Windows'
# hostname.exe (PE32+ and PE32), signed with the Windows SDK's signtool by
# certificates from a test root made for the run, and timestamped by a
# timestamp server on 127.0.0.1 that this script serves while signtool
# runs. For Get-AuthenticodeSignature to call a signature Valid, the test
# root has to be trusted: it goes in LocalMachine\Root, which takes an
# elevated session (GitHub's Windows runners are), and comes out again at
# the end. Its key never leaves this process, and it expires in a day.

#Requires -Version 7.4

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$verifier = Join-Path $PSScriptRoot '../.github/actions/signpath/check-signed.ps1'
$publisher = 'SignPath Foundation'

$admin = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $admin.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'run this elevated: it trusts a test root in LocalMachine\Root for the length of the run'
}
$signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\*\x64\signtool.exe" |
  Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
if (-not $signtool) { throw 'signtool.exe from the Windows SDK is not installed' }

$x509 = [Security.Cryptography.X509Certificates.X509Certificate2]
$sha256 = [Security.Cryptography.HashAlgorithmName]::SHA256
$pkcs1 = [Security.Cryptography.RSASignaturePadding]::Pkcs1
$now = [DateTimeOffset]::UtcNow

function New-Certificate([string] $Name, $Issuer, [string] $Usage) {
  $key = [Security.Cryptography.RSA]::Create(2048)
  $request = [Security.Cryptography.X509Certificates.CertificateRequest]::new("CN=$Name", $key, $sha256, $pkcs1)
  $extensions = $request.CertificateExtensions
  [void]$extensions.Add([Security.Cryptography.X509Certificates.X509BasicConstraintsExtension]::new(-not $Issuer, $false, 0, $true))
  [void]$extensions.Add([Security.Cryptography.X509Certificates.X509SubjectKeyIdentifierExtension]::new($request.PublicKey, $false))
  $notBefore = $now.AddHours(-1)
  $notAfter = $now.AddDays(1)
  $oids = [Security.Cryptography.OidCollection]::new()
  if (-not $Issuer) {
    # Trusted only for code signing and timestamps, should it outlive the run.
    [void]$oids.Add([Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.3'))
    [void]$oids.Add([Security.Cryptography.Oid]::new('1.3.6.1.5.5.7.3.8'))
    [void]$extensions.Add([Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $false))
    [void]$extensions.Add([Security.Cryptography.X509Certificates.X509KeyUsageExtension]::new('KeyCertSign, CrlSign', $true))
    return $request.CreateSelfSigned($notBefore, $notAfter)
  }
  [void]$extensions.Add([Security.Cryptography.X509Certificates.X509KeyUsageExtension]::new('DigitalSignature', $true))
  [void]$extensions.Add([Security.Cryptography.X509Certificates.X509AuthorityKeyIdentifierExtension]::CreateFromCertificate($Issuer, $true, $false))
  [void]$oids.Add([Security.Cryptography.Oid]::new($Usage))
  # A timestamping certificate must have that one usage, marked critical.
  [void]$extensions.Add([Security.Cryptography.X509Certificates.X509EnhancedKeyUsageExtension]::new($oids, $Usage -eq '1.3.6.1.5.5.7.3.8'))
  $serial = [byte[]]::new(16)
  [Security.Cryptography.RandomNumberGenerator]::Fill($serial)
  $serial[0] = $serial[0] -band 0x7f
  $certificate = $request.Create($Issuer, $notBefore, $notAfter, $serial)
  [Security.Cryptography.X509Certificates.RSACertificateExtensions]::CopyWithPrivateKey($certificate, $key)
}

# An RFC 3161 timestamp response for one request, signed by $timestamper.
function New-TimestampResponse([byte[]] $Body) {
  $request = $null
  $read = 0
  if (-not [Security.Cryptography.Pkcs.Rfc3161TimestampRequest]::TryDecode([ReadOnlyMemory[byte]] $Body, [ref] $request, [ref] $read)) {
    throw 'signtool sent a timestamp request that does not decode'
  }
  $serial = [byte[]]::new(8)
  [Security.Cryptography.RandomNumberGenerator]::Fill($serial)
  $serial[0] = $serial[0] -band 0x7f
  $info = [Security.Cryptography.Pkcs.Rfc3161TimestampTokenInfo]::new(
    [Security.Cryptography.Oid]::new('2.999.1'),
    $request.HashAlgorithmId,
    [ReadOnlyMemory[byte]] $request.GetMessageHash().ToArray(),
    [ReadOnlyMemory[byte]] $serial,
    [DateTimeOffset]::UtcNow,
    $null,
    $false,
    $request.GetNonce(),
    $null,
    $null)
  $content = [Security.Cryptography.Pkcs.ContentInfo]::new([Security.Cryptography.Oid]::new('1.2.840.113549.1.9.16.1.4'), $info.Encode())
  $cms = [Security.Cryptography.Pkcs.SignedCms]::new($content, $false)
  $signer = [Security.Cryptography.Pkcs.CmsSigner]::new('IssuerAndSerialNumber', $timestamper)
  $signer.DigestAlgorithm = [Security.Cryptography.Oid]::new('2.16.840.1.101.3.4.2.1')
  $signer.IncludeOption = 'EndCertOnly'
  # RFC 5816 signing-certificate-v2: the SHA-256 of the timestamping certificate.
  $writer = [System.Formats.Asn1.AsnWriter]::new('DER')
  $null = $writer.PushSequence()
  $null = $writer.PushSequence()
  $null = $writer.PushSequence()
  $writer.WriteOctetString([Security.Cryptography.SHA256]::HashData($timestamper.RawData))
  $writer.PopSequence()
  $writer.PopSequence()
  $writer.PopSequence()
  [void]$signer.SignedAttributes.Add([Security.Cryptography.AsnEncodedData]::new('1.2.840.113549.1.9.16.2.47', $writer.Encode()))
  $cms.ComputeSignature($signer, $true)
  $writer = [System.Formats.Asn1.AsnWriter]::new('DER')
  $null = $writer.PushSequence()
  $null = $writer.PushSequence()
  $writer.WriteInteger(0)
  $writer.PopSequence()
  $writer.WriteEncodedValue($cms.Encode())
  $writer.PopSequence()
  $writer.Encode()
}

# Answers one HTTP POST on $client with a timestamp response.
function Send-Timestamp([Net.Sockets.TcpClient] $Client) {
  $stream = $Client.GetStream()
  $stream.ReadTimeout = 10000
  $headers = ''
  while (-not $headers.EndsWith("`r`n`r`n")) {
    $byte = $stream.ReadByte()
    if ($byte -lt 0) { throw 'the timestamp request ended in its headers' }
    $headers += [char]$byte
  }
  if ($headers -notmatch '(?im)^Content-Length:\s*(\d+)\s*$') { throw "timestamp request without a length: $headers" }
  $body = [byte[]]::new([int]$Matches[1])
  $stream.ReadExactly($body, 0, $body.Length)
  $reply = New-TimestampResponse $body
  $status = [Text.Encoding]::ASCII.GetBytes("HTTP/1.1 200 OK`r`nContent-Type: application/timestamp-reply`r`nContent-Length: $($reply.Length)`r`nConnection: close`r`n`r`n")
  $stream.Write($status, 0, $status.Length)
  $stream.Write($reply, 0, $reply.Length)
  $stream.Flush()
  $Client.Close()
}

# Signs $Files in place with $Certificate, timestamped unless -NoTimestamp,
# serving signtool's timestamp requests until it exits.
function Invoke-Signtool($Certificate, [string[]] $Files, [switch] $NoTimestamp) {
  $pfx = Join-Path $work "$([guid]::NewGuid()).pfx"
  [IO.File]::WriteAllBytes($pfx, $Certificate.Export('Pfx', 'test'))
  $arguments = @('sign', '/q', '/fd', 'sha256', '/f', $pfx, '/p', 'test')
  if (-not $NoTimestamp) { $arguments += @('/tr', "http://127.0.0.1:$port/", '/td', 'sha256') }
  $start = [Diagnostics.ProcessStartInfo]::new($signtool.FullName)
  foreach ($argument in $arguments + $Files) { $start.ArgumentList.Add($argument) }
  $start.UseShellExecute = $false
  $start.RedirectStandardOutput = $true
  $start.RedirectStandardError = $true
  $process = [Diagnostics.Process]::Start($start)
  try {
    $stdout = $process.StandardOutput.ReadToEndAsync()
    $stderr = $process.StandardError.ReadToEndAsync()
    $deadline = [DateTime]::UtcNow.AddMinutes(1)
    while (-not $process.HasExited) {
      if ([DateTime]::UtcNow -gt $deadline) { throw 'signtool did not finish' }
      if ($listener.Pending()) { Send-Timestamp $listener.AcceptTcpClient() } else { Start-Sleep -Milliseconds 20 }
    }
    $process.WaitForExit()
    if ($process.ExitCode -ne 0) { throw "signtool failed: $($stdout.Result) $($stderr.Result)" }
  } finally {
    if (-not $process.HasExited) { $process.Kill(); $process.WaitForExit() }
    Remove-Item -LiteralPath $pfx -ErrorAction SilentlyContinue
  }
}

$failures = [Collections.Generic.List[string]]::new()

function Invoke-Verifier([string] $Sent, [string] $Returned) {
  try {
    @{ Output = @(& $verifier -Unsigned $Sent -Signed $Returned -Publisher $publisher); Error = $null }
  } catch {
    @{ Output = @(); Error = $_.Exception.Message }
  }
}

function Test-Accepted([string] $Case, [string] $Sent, [string] $Returned) {
  $result = Invoke-Verifier $Sent $Returned
  $names = @(Get-ChildItem -LiteralPath $Sent -File -Recurse -Force).Count
  $lines = @($result.Output | Where-Object { $_ -like "* signed by CN=$publisher, thumbprint *" })
  if ($result.Error -or $lines.Count -ne $names) {
    $failures.Add("${Case}: expected the files to pass, got $(if ($result.Error) { $result.Error } else { $result.Output -join '; ' })")
    "FAIL $Case"
  } else {
    "ok   $Case"
  }
}

function Test-Rejected([string] $Case, [string] $Sent, [string] $Returned, [string] $Expected) {
  $result = Invoke-Verifier $Sent $Returned
  if (-not $result.Error) {
    $failures.Add("${Case}: expected '$Expected', but the files passed")
    "FAIL $Case"
  } elseif ($result.Error -cnotlike $Expected) {
    $failures.Add("${Case}: expected '$Expected', got '$($result.Error)'")
    "FAIL $Case"
  } else {
    "ok   $Case ($($result.Error))"
  }
}

# A copy of a set of files, hidden ones included, to change as a case needs.
function Copy-Set([string] $From, [string] $Name) {
  $to = Join-Path $work $Name
  Copy-Item -LiteralPath $From -Destination $to -Recurse -Force
  $to
}

function Edit-Byte([string] $Path, [int] $Offset, [int] $Bits = 0xff) {
  $bytes = [IO.File]::ReadAllBytes($Path)
  $bytes[$Offset] = $bytes[$Offset] -bxor $Bits
  [IO.File]::WriteAllBytes($Path, $bytes)
}

# The work folder by its long path, as the listing gives it. GitHub's
# runners give TEMP in the short form (C:\Users\RUNNER~1\...), and the
# check cuts the folder it is given off the long paths it lists, which
# lines up only when the folder is given in the long form, as the
# action's folders under RUNNER_TEMP are.
$temp = [IO.Path]::GetTempPath()
$leaf = "test-check-signed-$([guid]::NewGuid())"
$null = New-Item -ItemType Directory -Path (Join-Path $temp $leaf)
$work = @(Get-ChildItem -LiteralPath $temp -Directory | Where-Object Name -EQ $leaf)[0].FullName
$root = New-Certificate "Tauminus test root $([guid]::NewGuid())" $null $null
$machineRoot = [Security.Cryptography.X509Certificates.X509Store]::new('Root', 'LocalMachine')
$listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
try {
  $machineRoot.Open('ReadWrite')
  # The public certificate only: the store keeps no key to sign with.
  $machineRoot.Add($x509::new($root.RawData))
  $listener.Start()
  $port = $listener.LocalEndpoint.Port
  $signing = New-Certificate $publisher $root '1.3.6.1.5.5.7.3.3'
  $other = New-Certificate 'Someone Else' $root '1.3.6.1.5.5.7.3.3'
  $lowercase = New-Certificate $publisher.ToLowerInvariant() $root '1.3.6.1.5.5.7.3.3'
  $timestamper = New-Certificate 'Tauminus test timestamps' $root '1.3.6.1.5.5.7.3.8'

  # What was sent: a PE32+ and a PE32 file, one in a folder, unsigned.
  # Windows signs hostname.exe in a catalog, which Get-AuthenticodeSignature
  # prefers to a signature in the file and which matches the file however
  # it is signed; a new DOS stub message takes the copies out of it.
  $sent = Join-Path $work 'sent'
  $null = New-Item -ItemType Directory -Path (Join-Path $sent 'x86')
  $sources = @{ 'app.exe' = 'System32'; 'x86\helper.exe' = 'SysWOW64' }
  foreach ($name in $sources.Keys) {
    $bytes = [IO.File]::ReadAllBytes("$env:windir\$($sources[$name])\hostname.exe")
    $optional = [BitConverter]::ToInt32($bytes, 0x3C) + 24
    $directories = $optional + $(if ([BitConverter]::ToUInt16($bytes, $optional) -eq 0x20b) { 112 } else { 96 })
    if ([BitConverter]::ToUInt32($bytes, $directories + 36) -ne 0) { throw "$name has a signature already" }
    $stub = [Text.Encoding]::ASCII.GetBytes('Tauminus signing test.')
    if ([Text.Encoding]::ASCII.GetString($bytes, 0x4E, 38) -cne 'This program cannot be run in DOS mode') { throw "$name has another DOS stub" }
    [Array]::Copy($stub, 0, $bytes, 0x4E, $stub.Length)
    [IO.File]::WriteAllBytes((Join-Path $sent $name), $bytes)
    if ((Get-AuthenticodeSignature -LiteralPath (Join-Path $sent $name)).Status -ne 'NotSigned') { throw "$name is still signed" }
  }
  $app = 'app.exe'
  $helper = 'x86\helper.exe'

  $good = Copy-Set $sent 'good'
  Invoke-Signtool $signing @((Join-Path $good $app), (Join-Path $good $helper))
  Test-Accepted 'the expected signed files' $sent $good

  $empty = Join-Path $work 'empty'
  $null = New-Item -ItemType Directory -Path $empty
  Test-Rejected 'nothing sent' $empty $good 'nothing was sent to sign'

  $missing = Copy-Set $good 'missing'
  Remove-Item -LiteralPath (Join-Path $missing $helper)
  Test-Rejected 'a file missing' $sent $missing 'SignPath returned `[\app.exe`] for `[\app.exe, \x86\helper.exe`]'

  $extra = Copy-Set $good 'extra'
  Copy-Item -LiteralPath (Join-Path $good $app) -Destination (Join-Path $extra 'extra.exe')
  Test-Rejected 'an extra file' $sent $extra 'SignPath returned `[\app.exe, \extra.exe, \x86\helper.exe`] for `[\app.exe, \x86\helper.exe`]'

  # A hidden file counts like any other, sent or returned. Hidden last:
  # Windows refuses to overwrite a hidden file.
  $hiddenExtra = Copy-Set $good 'hidden-extra'
  Copy-Item -LiteralPath (Join-Path $good $app) -Destination (Join-Path $hiddenExtra 'hidden.exe')
  (Get-Item -LiteralPath (Join-Path $hiddenExtra 'hidden.exe')).Attributes = 'Hidden'
  Test-Rejected 'an extra hidden file' $sent $hiddenExtra 'SignPath returned `[\app.exe, \hidden.exe, \x86\helper.exe`] for `[\app.exe, \x86\helper.exe`]'

  $hiddenSent = Copy-Set $sent 'hidden-sent'
  Copy-Item -LiteralPath (Join-Path $sent $app) -Destination (Join-Path $hiddenSent 'hidden.exe')
  $hiddenGood = Copy-Set $good 'hidden-good'
  Copy-Item -LiteralPath (Join-Path $sent $app) -Destination (Join-Path $hiddenGood 'hidden.exe')
  Invoke-Signtool $signing @((Join-Path $hiddenGood 'hidden.exe'))
  foreach ($set in $hiddenSent, $hiddenGood) { (Get-Item -LiteralPath (Join-Path $set 'hidden.exe')).Attributes = 'Hidden' }
  Test-Accepted 'a hidden file sent and returned signed' $hiddenSent $hiddenGood
  Test-Rejected 'a hidden file sent but not returned' $hiddenSent $good 'SignPath returned `[\app.exe, \x86\helper.exe`] for `[\app.exe, \hidden.exe, \x86\helper.exe`]'

  $unchanged = Copy-Set $good 'unchanged'
  Copy-Item -LiteralPath (Join-Path $sent $helper) -Destination (Join-Path $unchanged $helper) -Force
  Test-Rejected 'a file unchanged' $sent $unchanged '\x86\helper.exe came back unchanged'

  $broken = Copy-Set $good 'broken'
  # In the DOS stub: hashed by the signature, read by nothing.
  Edit-Byte (Join-Path $broken $app) 0x60
  Test-Rejected 'a signature that does not match' $sent $broken '\app.exe signature is HashMismatch: *'

  $foreign = Copy-Set $sent 'foreign'
  Invoke-Signtool $other @((Join-Path $foreign $app), (Join-Path $foreign $helper))
  Test-Rejected 'another publisher' $sent $foreign '\app.exe is signed by CN=Someone Else'

  $case = Copy-Set $sent 'case'
  Invoke-Signtool $lowercase @((Join-Path $case $app), (Join-Path $case $helper))
  Test-Rejected 'the publisher in another case' $sent $case "\app.exe is signed by CN=$($publisher.ToLowerInvariant())"

  $untimed = Copy-Set $good 'untimed'
  Copy-Item -LiteralPath (Join-Path $sent $helper) -Destination (Join-Path $untimed $helper) -Force
  Invoke-Signtool $signing @((Join-Path $untimed $helper)) -NoTimestamp
  Test-Rejected 'no timestamp' $sent $untimed '\x86\helper.exe signature has no timestamp'

  # A different file, properly signed: one byte changed in the middle of
  # each, well past the headers.
  foreach ($name in $app, $helper) {
    $changed = Copy-Set $sent "changed-$($name.Replace('\', '-'))"
    $path = Join-Path $changed $name
    Edit-Byte $path ([int]((Get-Item -LiteralPath $path).Length / 2))
    Invoke-Signtool $signing @($path)
    Copy-Item -LiteralPath (Join-Path $good ($name -eq $app ? $helper : $app)) -Destination (Join-Path $changed ($name -eq $app ? $helper : $app)) -Force
    Test-Rejected "changed contents of $name" $sent $changed "\$name is not the file that was sent"
  }

  # Signed copies that differ from the file sent only in the byte just
  # outside a field the check ignores: right after the header checksum,
  # and on each side of the certificate table entry. The byte before the
  # checksum ends SizeOfHeaders, which signing cannot survive a change to.
  $bytes = [IO.File]::ReadAllBytes((Join-Path $sent $app))
  $optional = [BitConverter]::ToInt32($bytes, 0x3C) + 24
  if ([BitConverter]::ToUInt16($bytes, $optional) -ne 0x20b) { throw "$app is not PE32+" }
  $directories = $optional + 112
  $edges = [ordered]@{ 'after the checksum' = $optional + 68; 'before the certificate table entry' = $directories + 31; 'after the certificate table entry' = $directories + 40 }
  foreach ($edge in $edges.Keys) {
    $changed = Copy-Set $good "edge-$($edges[$edge])"
    $path = Join-Path $changed $app
    Copy-Item -LiteralPath (Join-Path $sent $app) -Destination $path -Force
    Edit-Byte $path $edges[$edge] 0x01
    Invoke-Signtool $signing @($path)
    Test-Rejected "a byte changed $edge" $sent $changed '\app.exe is not the file that was sent'
  }

  # Sent with data after the image that did not come back: signing appends,
  # so the signed file is shorter than the one sent.
  $padded = Copy-Set $sent 'padded'
  $path = Join-Path $padded $app
  [IO.File]::WriteAllBytes($path, [IO.File]::ReadAllBytes($path) + [byte[]]::new(65536))
  Test-Rejected 'a file that came back shorter' $padded $good '\app.exe came back shorter'
} finally {
  $listener.Stop()
  if ($machineRoot.IsOpen) { $machineRoot.Remove($x509::new($root.RawData)) }
  $machineRoot.Close()
  Remove-Item -LiteralPath $work -Recurse -Force -ErrorAction SilentlyContinue
  # Said here too, so a failed run still reports a root left behind.
  $leftover = [bool](Get-ChildItem -LiteralPath Cert:\LocalMachine\Root | Where-Object Thumbprint -EQ $root.Thumbprint)
  if ($leftover) { [Console]::Error.WriteLine("the test root $($root.Thumbprint) is still in LocalMachine\Root") }
}
if ($leftover) { exit 1 }

if ($failures.Count) {
  $failures | ForEach-Object { Write-Host "FAIL $_" }
  exit 1
}
'all cases passed'
