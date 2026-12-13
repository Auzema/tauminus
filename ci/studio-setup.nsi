; SPDX-FileCopyrightText: 2026 Tauminus contributors
; SPDX-License-Identifier: GPL-3.0-or-later
Unicode true
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "x64.nsh"
!ifndef STAGE
  !error "Pass the directory containing the Windows build as STAGE"
!endif
!ifndef OUTPUT
  !define OUTPUT "Tauminus-Studio-x64-setup.exe"
!endif
!ifndef PREVIEW
  !define PREVIEW "0.1.0-studio.3"
!endif
!define PRODUCT "Tauminus Studio"
!define APP "Tauminus-Studio.exe"
!define STUDIO_ID "io.github.auzema.tauminus.studio"
!define PREVIEW2_ID "${STUDIO_ID}.preview2"
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauminusStudio"
Name "${PRODUCT}"
OutFile "${OUTPUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Tauminus Studio"
ShowInstDetails show
; Never continue with a mix of versions if a program file is still in use.
AllowSkipFiles off
SetCompressor /SOLID lzma
SetCompressorDictSize 16
Icon "../apps/desktop/src-tauri/icons/icon.ico"
UninstallIcon "../apps/desktop/src-tauri/icons/icon.ico"
VIProductVersion "0.1.0.3"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "ProductVersion" "${PREVIEW}"
VIAddVersionKey "FileVersion" "${PREVIEW}"
VIAddVersionKey "FileDescription" "Tauminus Studio Windows preview setup"
VIAddVersionKey "LegalCopyright" "Tauminus contributors, GPL-3.0-or-later"

!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Set up Tauminus Studio"
!define MUI_WELCOMEPAGE_TEXT "Install the Windows x64 preview for your account. The first launch includes a short guide to delegating tasks across local and SSH hosts.$\r$\n$\r$\nWebView2 is required. Choose Quit from the Studio tray menu before continuing."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}/LICENSE"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Tauminus Studio"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Var StudioLock
Var Preview2Lock
Var LockMode
!define PROBE_PROFILE 3 ; OPEN_EXISTING
!define RESERVE_PROFILE 4 ; OPEN_ALWAYS

; Studio keeps a writable handle to instance.lock in each active profile.
; Deny sharing so a hidden or renamed copy also conflicts. Stale files
; reopen normally, and neither mode truncates the file.
!macro LockProfile ID HANDLE
  StrCpy $0 "$APPDATA\${ID}\instance.lock"
  ${If} $LockMode = ${RESERVE_PROFILE}
  ${OrIf} ${FileExists} "$0"
    StrCpy $1 -1
    System::Call 'kernel32::CreateFileW(w r0, i 0x40000000, i 0, p 0, i $LockMode, i 0x80, p 0) p.r1 ?e'
    Pop $2
    IntCmp $1 -1 blocked
    IntCmp $1 0 blocked
    StrCpy ${HANDLE} $1
  ${EndIf}
!macroend

Function ReleaseStudio
  ${If} $Preview2Lock != ""
    System::Call 'kernel32::CloseHandle(p $Preview2Lock)'
    StrCpy $Preview2Lock ""
  ${EndIf}
  ${If} $StudioLock != ""
    System::Call 'kernel32::CloseHandle(p $StudioLock)'
    StrCpy $StudioLock ""
  ${EndIf}
FunctionEnd

Function CheckStudio
  retry:
    ${If} $LockMode = ${RESERVE_PROFILE}
      CreateDirectory "$APPDATA\${STUDIO_ID}"
      CreateDirectory "$APPDATA\${PREVIEW2_ID}"
    ${EndIf}
    !insertmacro LockProfile "${STUDIO_ID}" $StudioLock
    !insertmacro LockProfile "${PREVIEW2_ID}" $Preview2Lock
    Return
  blocked:
    Call ReleaseStudio
    ${If} $2 = 32 ; ERROR_SHARING_VIOLATION
      StrCpy $4 "Tauminus Studio is still running. Save your work, then choose Quit from the tray menu for each copy of Studio, including portable versions and Preview 2."
    ${Else}
      StrCpy $4 "Setup could not lock $0 (Windows error $2). Check access to this folder."
    ${EndIf}
    MessageBox MB_ICONEXCLAMATION|MB_RETRYCANCEL "$4$\r$\n$\r$\nChoose Retry to check again or Cancel to exit setup." /SD IDCANCEL IDRETRY retry
    SetErrorLevel 2
    Quit
FunctionEnd

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "This preview requires 64-bit Windows."
    Abort
  ${EndIf}
  ; Check existing profiles without creating files if the wizard is cancelled.
  SetShellVarContext current
  StrCpy $LockMode ${PROBE_PROFILE}
  Call CheckStudio
  Call ReleaseStudio
FunctionEnd

Section "Studio"
  SetShellVarContext current
  ; Studio may have started while the wizard was open. Hold both handles
  ; through every file replacement and release before the Launch option.
  StrCpy $LockMode ${RESERVE_PROFILE}
  Call CheckStudio
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File "${STAGE}/Tauminus-Studio.exe"
  File "${STAGE}/tauminus-worker.exe"
  File "${STAGE}/WebView2Loader.dll"
  File "${STAGE}/LICENSE"
  File "${STAGE}/THIRD-PARTY-NOTICES.txt"
  File "${STAGE}/REVISION.txt"
  File "${STAGE}/studio-preview.md"
  File "${STAGE}/studio-workers.md"
  SetOutPath "$INSTDIR\guard-helper"
  File "${STAGE}/guard-helper/tauminus-guard-x86_64-pc-windows.exe"
  File "${STAGE}/guard-helper/tauminus-guard-x86_64-unknown-linux-musl"
  File "${STAGE}/guard-helper/tauminus-guard-aarch64-unknown-linux-musl"
  SetOutPath "$INSTDIR"
  WriteUninstaller "$INSTDIR\Uninstall.exe"
  CreateShortcut "$SMPROGRAMS\${PRODUCT}.lnk" "$INSTDIR\${APP}"
  CreateShortcut "$DESKTOP\${PRODUCT}.lnk" "$INSTDIR\${APP}"
  WriteRegStr HKCU "${UNKEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNKEY}" "DisplayVersion" "${PREVIEW}"
  WriteRegStr HKCU "${UNKEY}" "DisplayIcon" "$INSTDIR\${APP}"
  WriteRegStr HKCU "${UNKEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNKEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNKEY}" "Publisher" "Tauminus Studio preview contributors"
  WriteRegDWORD HKCU "${UNKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNKEY}" "NoRepair" 1
  Call ReleaseStudio
SectionEnd

Section "Uninstall"
  SetShellVarContext current
  Delete "$INSTDIR\${APP}"
  IfFileExists "$INSTDIR\${APP}" 0 +3
    MessageBox MB_ICONSTOP "Quit Tauminus Studio and try uninstalling again."
    Abort
  Delete "$INSTDIR\tauminus-worker.exe"
  Delete "$INSTDIR\WebView2Loader.dll"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\THIRD-PARTY-NOTICES.txt"
  Delete "$INSTDIR\REVISION.txt"
  Delete "$INSTDIR\studio-preview.md"
  Delete "$INSTDIR\studio-workers.md"
  Delete "$INSTDIR\guard-helper\tauminus-guard-x86_64-pc-windows.exe"
  Delete "$INSTDIR\guard-helper\tauminus-guard-x86_64-unknown-linux-musl"
  Delete "$INSTDIR\guard-helper\tauminus-guard-aarch64-unknown-linux-musl"
  RMDir "$INSTDIR\guard-helper"
  Delete "$SMPROGRAMS\${PRODUCT}.lnk"
  Delete "$DESKTOP\${PRODUCT}.lnk"
  DeleteRegKey HKCU "${UNKEY}"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
