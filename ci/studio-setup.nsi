; SPDX-FileCopyrightText: 2026 Tauminus contributors
; SPDX-License-Identifier: GPL-3.0-or-later
Unicode true
!include "MUI2.nsh"
!include "x64.nsh"
!ifndef STAGE
  !error "Pass the directory containing the Windows build as STAGE"
!endif
!ifndef OUTPUT
  !define OUTPUT "Tauminus-Studio-x64-setup.exe"
!endif
!ifndef PREVIEW
  !define PREVIEW "0.1.0"
!endif
!define PRODUCT "Tauminus Studio"
!define APP "Tauminus-Studio.exe"
!define UNKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\TauminusStudio"
Name "${PRODUCT}"
OutFile "${OUTPUT}"
RequestExecutionLevel user
InstallDir "$LOCALAPPDATA\Programs\Tauminus Studio"
ShowInstDetails show
SetCompressor /SOLID lzma
SetCompressorDictSize 16
Icon "../apps/desktop/src-tauri/icons/icon.ico"
UninstallIcon "../apps/desktop/src-tauri/icons/icon.ico"
VIProductVersion "0.1.0.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "ProductVersion" "${PREVIEW}"
VIAddVersionKey "FileVersion" "${PREVIEW}"
VIAddVersionKey "FileDescription" "Tauminus Studio Windows preview setup"
VIAddVersionKey "LegalCopyright" "Tauminus contributors, GPL-3.0-or-later"

!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "Set up Tauminus Studio"
!define MUI_WELCOMEPAGE_TEXT "Install the Windows x64 preview for your account. The first launch includes a short guide to delegating tasks across local and SSH hosts.$\r$\n$\r$\nWebView2 is required. Close any open Studio windows before continuing."
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${STAGE}/LICENSE"
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
!define MUI_FINISHPAGE_RUN_TEXT "Launch Tauminus Studio"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "This preview requires 64-bit Windows."
    Abort
  ${EndIf}
FunctionEnd

Section "Studio"
  SetShellVarContext current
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
