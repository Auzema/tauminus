# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Tauminus shell integration for PowerShell, run after the user's profile.
# It marks each prompt and command (OSC 133) and reports the folder (OSC 7),
# which the app's command blocks read. Windows PowerShell 5.1 runs it too,
# so it keeps to what 5.1 has.

# Under an application control policy the session runs in constrained
# language, where the script's .NET calls fail: the shell is left as it is.
# Each function turns strict mode off for itself: a profile's strict mode
# would fail on a variable not yet set.
if ($ExecutionContext.SessionState.LanguageMode -eq 'FullLanguage' -and
    -not (Test-Path variable:global:__TauminusMarks)) {
    $Global:__TauminusMarks = $true
    $Global:__TauminusRan = $false
    $Global:__TauminusOk = $true
    $Global:__TauminusCode = $null
    $Global:__TauminusError = $null
    $Global:__TauminusUserPrompt = $function:prompt
    $Global:__TauminusWindows = [IO.Path]::DirectorySeparatorChar -eq '\'
    $Global:__TauminusLegacyConPty = $false

    function Global:__TauminusOsc([string] $Body, [switch] $AfterText) {
        # Older ConPTY forwards OSC immediately but paints console text on
        # a separate frame. Flushing Console.Out cannot order those streams.
        # Allow two 60 Hz frames: one is sometimes missed under load. This
        # is a mitigation, since ConPTY has no paint acknowledgement.
        if ($AfterText -and $Global:__TauminusLegacyConPty) {
            [Threading.Thread]::Sleep(35)
        }
        [Console]::Write("$([char]27)]$Body$([char]7)")
    }

    # file://host/C:/path on Windows, file://host/path elsewhere, each part
    # percent-encoded. A folder of another provider (the registry) or a
    # network share is not reported.
    function Global:__TauminusFolder {
        Set-StrictMode -Off
        $here = $ExecutionContext.SessionState.Path.CurrentLocation
        if ($here.Provider.Name -ne 'FileSystem') { return }
        $full = $here.ProviderPath
        if ($Global:__TauminusWindows) {
            if ($full -notmatch '^[A-Za-z]:\\') { return }
            $parts = @($full.TrimEnd('\') -split '\\' | ForEach-Object { [Uri]::EscapeDataString($_) })
            $path = '/' + ($parts -join '/')
            if ($parts.Count -eq 1) { $path += '/' }
        } else {
            $path = @($full -split '/' | ForEach-Object { [Uri]::EscapeDataString($_) }) -join '/'
        }
        $machine = [Environment]::MachineName
        if ($machine -notmatch '^[-A-Za-z0-9.]*$') { $machine = '' }
        __TauminusOsc ('7;file://' + $machine + $path)
    }

    # Ends the command and marks where the prompt and the input start, with
    # the folder's report between them, where the app takes it even after a
    # line that ran nothing. The user's prompt still sees the command's $?
    # and $LASTEXITCODE.
    function Global:prompt {
        $ok = $?
        Set-StrictMode -Off
        $code = $Global:LASTEXITCODE
        if ($Global:__TauminusRan) {
            # A failed command's code is a native program's when this command
            # ran one: the code changed, or the command left no error record
            # but the program's (a cmdlet that fails leaves one), else 1.
            $status = 0
            if (-not $ok) {
                $status = 1
                $newest = $null
                if ($Global:Error.Count) { $newest = $Global:Error[0] }
                $fresh = -not [object]::ReferenceEquals($newest, $Global:__TauminusError)
                $native = "$($newest.FullyQualifiedErrorId)" -match '^(NativeCommandError|ProgramExitedWithNonZeroCode)'
                if ($code -is [int] -and $code -ne 0 -and
                    ($code -ne $Global:__TauminusCode -or -not $fresh -or $native)) { $status = $code }
            }
            __TauminusOsc "133;D;$status" -AfterText
            $Global:__TauminusRan = $false
        }
        __TauminusOsc '133;A'
        __TauminusFolder
        $Global:__TauminusOk = $ok
        if ($null -ne $code) { $Global:LASTEXITCODE = $code }
        if (-not $ok) { Write-Error 'failed' -ErrorAction Ignore }
        $text = (& $Global:__TauminusUserPrompt) -join ''
        if ($null -ne $code) { $Global:LASTEXITCODE = $code }
        if (-not $text) { $text = 'PS> ' }
        if ($Global:__TauminusLegacyConPty) { return $text }
        "$text$([char]27)]133;B$([char]7)"
    }

    # The shell's name, for the app's completions.
    if ($PSVersionTable.PSEdition -eq 'Core') {
        __TauminusOsc '1337;ShellIntegrationVersion=1;shell=pwsh'
    } else {
        __TauminusOsc '1337;ShellIntegrationVersion=1;shell=powershell'
    }

    # PSReadLine reads the line: a command starts once it returns one.
    if (Get-Command PSConsoleHostReadLine -CommandType Function -ErrorAction SilentlyContinue) {
        # Only on pre-24H2 Windows: wait at each text boundary.
        # Emit B here so the host has already written the prompt.
        $Global:__TauminusLegacyConPty = $Global:__TauminusWindows -and [Environment]::OSVersion.Version.Build -lt 26100
        $Global:__TauminusReadLine = $function:PSConsoleHostReadLine
        function Global:PSConsoleHostReadLine {
            Set-StrictMode -Off
            if ($Global:__TauminusLegacyConPty) {
                __TauminusOsc '133;B' -AfterText
            }
            if (-not $Global:__TauminusOk) { Write-Error 'failed' -ErrorAction Ignore }
            $line = & $Global:__TauminusReadLine
            if ($line -and $line.Trim()) {
                $Global:__TauminusRan = $true
                $Global:__TauminusCode = $Global:LASTEXITCODE
                $Global:__TauminusError = $null
                if ($Global:Error.Count) { $Global:__TauminusError = $Global:Error[0] }
                # PSReadLine has just echoed the command and its line break.
                __TauminusOsc '133;C' -AfterText
            }
            $line
        }
    }
}
