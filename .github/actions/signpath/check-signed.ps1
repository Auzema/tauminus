# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Checks the files SignPath returned against the files sent to it: the
# same files came back, each changed, each with a valid signature from the
# expected certificate and a timestamp, so the signature outlives the
# certificate. A signed PE file is the file sent with a signature added:
# every byte sent is unchanged but the header checksum and the certificate
# table entry, which signing rewrites. Hidden and system files count like
# any other. Throws on the first file that fails.
#
#   pwsh check-signed.ps1 -Unsigned <dir sent> -Signed <dir returned> -Publisher <common name>
#
# The signing action runs it; ci/test-check-signed.ps1 runs it on files
# signed with a test certificate.

param(
  [Parameter(Mandatory)] [string] $Unsigned,
  [Parameter(Mandatory)] [string] $Signed,
  [Parameter(Mandatory)] [string] $Publisher
)

$ErrorActionPreference = 'Stop'
$want = @(Get-ChildItem -LiteralPath $Unsigned -File -Recurse -Force | ForEach-Object { $_.FullName.Substring($Unsigned.Length) } | Sort-Object)
$got = @(Get-ChildItem -LiteralPath $Signed -File -Recurse -Force | ForEach-Object { $_.FullName.Substring($Signed.Length) } | Sort-Object)
if ($want.Count -eq 0) { throw 'nothing was sent to sign' }
if (Compare-Object $want $got) { throw "SignPath returned [$($got -join ', ')] for [$($want -join ', ')]" }
foreach ($name in $want) {
  $before = Join-Path $Unsigned $name
  $after = Join-Path $Signed $name
  if ((Get-FileHash -LiteralPath $before).Hash -eq (Get-FileHash -LiteralPath $after).Hash) {
    throw "$name came back unchanged"
  }
  $signature = Get-AuthenticodeSignature -LiteralPath $after
  if ($signature.Status -ne 'Valid') { throw "$name signature is $($signature.Status): $($signature.StatusMessage)" }
  $signer = $signature.SignerCertificate.GetNameInfo([Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
  if ($signer -cne $Publisher) { throw "$name is signed by $($signature.SignerCertificate.Subject)" }
  if (-not $signature.TimeStamperCertificate) { throw "$name signature has no timestamp" }
  if ($name -like '*.exe') {
    $sent = [IO.File]::ReadAllBytes($before)
    $back = [IO.File]::ReadAllBytes($after)
    if ($back.Length -lt $sent.Length) { throw "$name came back shorter" }
    $optional = [BitConverter]::ToInt32($sent, 0x3C) + 24
    # PE32+ puts the data directories 16 bytes later than PE32; the
    # certificate table is the fifth, 8 bytes each.
    $directories = $optional + $(if ([BitConverter]::ToUInt16($sent, $optional) -eq 0x20b) { 112 } else { 96 })
    $masked = @(($optional + 64)..($optional + 67)) + @(($directories + 32)..($directories + 39))
    foreach ($i in $masked) { $sent[$i] = 0; $back[$i] = 0 }
    $sha = [Security.Cryptography.SHA256]::Create()
    if ([Convert]::ToBase64String($sha.ComputeHash($sent)) -cne
        [Convert]::ToBase64String($sha.ComputeHash($back, 0, $sent.Length))) {
      throw "$name is not the file that was sent"
    }
  }
  "$name signed by $($signature.SignerCertificate.Subject), thumbprint $($signature.SignerCertificate.Thumbprint)"
}
