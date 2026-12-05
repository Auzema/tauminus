# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
$ErrorActionPreference = 'Stop'
$utf8 = [Text.UTF8Encoding]::new($false, $true)
$root = $utf8.GetString([Convert]::FromBase64String('__ROOT_DATA__')).Replace('/', '\')
$file = $utf8.GetString([Convert]::FromBase64String('__FILE_DATA__'))

function Test-PrivateName([string] $name) {
    return $name -match '^(id_(rsa|dsa|ecdsa(_sk)?|ed25519(_sk)?)|identity)$|\.(key|ppk|p12|pfx)$'
}

if ($root -notmatch '^(?:[a-z]:\\|\\\\[^\\]+\\[^\\]+(?:\\|$))' -or
    $root -match '^\\\\[?.]\\|[\p{Cc}\p{Cf}]') { throw 'Invalid project root.' }
$root = [IO.Path]::GetFullPath($root)
$parts = $file -split '[/\\]'
foreach ($part in $parts) {
    if (!$part -or $part -match '[<>:"|?*\p{Cc}\p{Cf}]|[. ]$|^(?:CON|NUL|PRN|AUX|CONIN\$|CONOUT\$|(?:COM|LPT)[1-9¹²³])(?:\.|$)') {
        throw 'Invalid project path.'
    }
}
if (Test-PrivateName $parts[-1]) { throw 'Private key contents are never shown.' }

Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
using Microsoft.Win32.SafeHandles;

public static class TauminusPagerHandles {
    [StructLayout(LayoutKind.Sequential)]
    private struct FileInfo {
        public uint Attributes;
        public System.Runtime.InteropServices.ComTypes.FILETIME Created, Accessed, Written;
        public uint Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow;
    }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true, ExactSpelling=true)]
    private static extern SafeFileHandle CreateFileW(string path, uint access, uint share,
        IntPtr security, uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern bool GetFileInformationByHandle(SafeFileHandle handle, out FileInfo info);
    [DllImport("kernel32.dll", SetLastError=true)]
    private static extern uint GetFileType(SafeFileHandle handle);
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true, ExactSpelling=true)]
    private static extern uint GetFinalPathNameByHandleW(SafeFileHandle handle, StringBuilder path,
        uint capacity, uint flags);

    // Follow links at open. Pin the directory against rename, and deny writes
    // and deletion of the file for the entire classification and display.
    public static SafeFileHandle Open(string path, bool directory) {
        var h = CreateFileW(path, directory ? 0x80u : 0x80000000u, directory ? 3u : 1u,
            IntPtr.Zero, 3, directory ? 0x02000000u : 0u, IntPtr.Zero);
        if (h.IsInvalid) throw new Win32Exception(Marshal.GetLastWin32Error());
        try {
            FileInfo info;
            if (!GetFileInformationByHandle(h, out info)) throw new Win32Exception(Marshal.GetLastWin32Error());
            if (GetFileType(h) != 1 || ((info.Attributes & 16) != 0) != directory)
                throw new InvalidOperationException("Cannot verify a regular project file.");
            return h;
        } catch { h.Dispose(); throw; }
    }
    public static string FinalPath(SafeFileHandle h) {
        var path = new StringBuilder(512);
        while (true) {
            uint count = GetFinalPathNameByHandleW(h, path, (uint)path.Capacity, 0);
            if (count == 0) throw new Win32Exception(Marshal.GetLastWin32Error());
            if (count < path.Capacity) return path.ToString();
            path.EnsureCapacity(checked((int)count + 1));
        }
    }
}
'@

$directory = [TauminusPagerHandles]::Open($root, $true)
try {
    $handle = [TauminusPagerHandles]::Open([IO.Path]::Combine($root, ($parts -join '\')), $false)
    try {
        $prefix = [TauminusPagerHandles]::FinalPath($directory).TrimEnd('\') + '\'
        $target = [TauminusPagerHandles]::FinalPath($handle)
        # Ordinal comparison also fails closed on case-sensitive Windows directories.
        if (!$target.StartsWith($prefix, [StringComparison]::Ordinal)) { throw 'File is outside the project.' }
        if (Test-PrivateName ([IO.Path]::GetFileName($target))) { throw 'Private key contents are never shown.' }
        $stream = [IO.FileStream]::new($handle, [IO.FileAccess]::Read)
        try {
            $head = New-Object byte[] 512
            $n = 0
            while ($n -lt $head.Length) {
                $count = $stream.Read($head, $n, $head.Length - $n)
                if ($count -eq 0) { break }
                $n += $count
            }
            $encoding = [Text.Encoding]::UTF8
            if ($n -ge 2 -and $head[0] -eq 255 -and $head[1] -eq 254) { $encoding = [Text.Encoding]::Unicode }
            if ($n -ge 2 -and $head[0] -eq 254 -and $head[1] -eq 255) { $encoding = [Text.Encoding]::BigEndianUnicode }
            $header = $encoding.GetString($head, 0, $n).TrimStart([char]0xfeff)
            $first = $header -split '[\r\n]' | ForEach-Object { $_.Trim() } | Where-Object { $_ -and !$_.StartsWith('#') } | Select-Object -First 1
            if ($first -cmatch '^(-----BEGIN .*PRIVATE KEY|PuTTY-User-Key-File-|AGE-SECRET-KEY-)') { throw 'Private key contents are never shown.' }

            $stream.Position = 0
            $reader = [IO.StreamReader]::new($stream, $encoding, $true, 4096, $true)
            try {
                $interactive = ![Console]::IsOutputRedirected -and ![Console]::IsInputRedirected
                $page = if ($interactive) { [Math]::Max(1, [Console]::WindowHeight - 1) } else { 1 }
                $writer = [IO.StreamWriter]::new([Console]::OpenStandardOutput(), [Text.UTF8Encoding]::new($false), 4096, $true)
                $width = if ($interactive) { [Math]::Max(1, [Console]::WindowWidth) } else { 1 }
                $column = 0
                $remaining = $page
                $chars = New-Object char[] 4096
                while (($count = $reader.Read($chars, 0, $chars.Length)) -gt 0) {
                    # Keep normal line endings and tabs; render all other terminal controls visibly.
                    $text = [string]::new($chars, 0, $count) -replace '[\x00-\x08\x0b\x0c\x0e-\x1f\x7f-\x9f]', [string][char]0xfffd
                    if (!$interactive) { $writer.Write($text); continue }
                    for ($i = 0; $i -lt $count; $i++) {
                        $c = $text[$i]
                        $writer.Write($c)
                        if ($c -eq [char]13) { $column = 0; continue }
                        if ($c -eq [char]10) { $column = 0 }
                        else {
                            if ($c -eq [char]9) { $column += 8 - ($column % 8) }
                            elseif (![char]::IsLowSurrogate($c)) { $column++ }
                            if ($column -lt $width) { continue }
                            $column %= $width
                        }
                        if ((--$remaining) -gt 0) { continue }
                        $writer.Flush()
                        $key = [Console]::ReadKey($true).Key
                        if ($key -eq 'Q' -or $key -eq 'Escape') { return }
                        $remaining = if ($key -eq 'Enter') { 1 } else { $page }
                    }
                }
            } finally { if ($writer) { $writer.Dispose() }; $reader.Dispose() }
        } finally { $stream.Dispose() }
    } finally { $handle.Dispose() }
} finally { $directory.Dispose() }
