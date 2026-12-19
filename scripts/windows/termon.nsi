; Termon Windows Setup Installer (NSIS MUI2)
; Built via `makensis /DVERSION=... /DSTAGE_DIR=... /DICON_FILE=... /DLICENSE_FILE=... /DOUT_FILE=... scripts/windows/termon.nsi`

Unicode True

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "WinMessages.nsh"

!ifndef VERSION
  !define VERSION "0.1.0"
!endif
!ifndef STAGE_DIR
  !define STAGE_DIR "stage"
!endif
!ifndef ICON_FILE
  !define ICON_FILE "..\..\src-tauri\icons\icon.ico"
!endif
!ifndef LICENSE_FILE
  !define LICENSE_FILE "..\..\LICENSE"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "Termon-${VERSION}-windows-x86_64-setup.exe"
!endif
!ifndef SIDEBAR_BMP
  !define SIDEBAR_BMP "assets\sidebar.bmp"
!endif
!ifndef HEADER_BMP
  !define HEADER_BMP "assets\header.bmp"
!endif

!define APP_NAME "Termon"
!define APP_PUBLISHER "Anshu Kumar (KaliAnsh)"
!define APP_URL "https://github.com/localhost-server/Termon"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Termon"

Name "${APP_NAME} ${VERSION}"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\${APP_NAME}"
InstallDirRegKey HKCU "${UNINSTALL_KEY}" "InstallLocation"
RequestExecutionLevel user
SetCompressor /SOLID lzma
BrandingText "${APP_NAME} ${VERSION} — Offline Browser-Style Terminal"
InstallColors EEF2FF 090B13

!define MUI_ABORTWARNING
!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"

; Termon dark obsidian + indigo/cyan installer branding
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "${HEADER_BMP}"
!define MUI_HEADERIMAGE_UNBITMAP "${HEADER_BMP}"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${SIDEBAR_BMP}"
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "${SIDEBAR_BMP}"
!define MUI_BGCOLOR "0B0E17"
!define MUI_HEADER_TRANSPARENT_TEXT
!define MUI_CUSTOMFUNCTION_GUIINIT TermonGuiInit
!define MUI_CUSTOMFUNCTION_UNGUIINIT un.TermonGuiInit

!define MUI_WELCOMEPAGE_TITLE "Welcome to ${APP_NAME} ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Install ${APP_NAME} — a lightweight, 100% offline browser-style terminal with Live Undo Close, offline command history, AI CLI Smart Resume, and Anonymous windows.$\r$\n$\r$\nClick Next to continue."
!define MUI_FINISHPAGE_TITLE "${APP_NAME} ${VERSION} is Ready"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} has been installed on your computer.$\r$\n$\r$\nPress Ctrl+Shift+T anytime to reopen a closed running tab, or Ctrl+H for offline history."
!define MUI_FINISHPAGE_RUN "$INSTDIR\termon.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${APP_NAME}"
!define MUI_FINISHPAGE_LINK "Visit ${APP_NAME} on GitHub"
!define MUI_FINISHPAGE_LINK_LOCATION "${APP_URL}"
!define MUI_FINISHPAGE_LINK_COLOR "818CF8"

; Installer pages
!define MUI_PAGE_CUSTOMFUNCTION_SHOW WelcomeShow
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${LICENSE_FILE}"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_PAGE_CUSTOMFUNCTION_SHOW FinishShow
!insertmacro MUI_PAGE_FINISH

; Uninstaller pages
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

Function TermonGuiInit
  ; Style the top header banner in Termon's dark obsidian palette to seamlessly match header.bmp
  GetDlgItem $0 $HWNDPARENT 1034
  SetCtlColors $0 EEF2FF 0B0E17
  GetDlgItem $0 $HWNDPARENT 1037
  SetCtlColors $0 EEF2FF 0B0E17
  GetDlgItem $0 $HWNDPARENT 1038
  SetCtlColors $0 A5B4FC 0B0E17
FunctionEnd

Function un.TermonGuiInit
  GetDlgItem $0 $HWNDPARENT 1034
  SetCtlColors $0 EEF2FF 0B0E17
  GetDlgItem $0 $HWNDPARENT 1037
  SetCtlColors $0 EEF2FF 0B0E17
  GetDlgItem $0 $HWNDPARENT 1038
  SetCtlColors $0 A5B4FC 0B0E17
FunctionEnd

Function WelcomeShow
  SetCtlColors $mui.WelcomePage.Title EEF2FF 0B0E17
  SetCtlColors $mui.WelcomePage.Text C7D2FE 0B0E17
FunctionEnd

Function FinishShow
  SetCtlColors $mui.FinishPage.Title EEF2FF 0B0E17
  SetCtlColors $mui.FinishPage.Text C7D2FE 0B0E17
  SetCtlColors $mui.FinishPage.Run EEF2FF 0B0E17
FunctionEnd

Section "${APP_NAME} (Required)" SecCore
  SectionIn RO

  ; Stop any running Termon/termond instances cleanly before replacing binaries
  nsExec::ExecToLog 'taskkill /F /IM termon.exe'
  nsExec::ExecToLog 'taskkill /F /IM termond.exe'
  Sleep 300

  SetOutPath "$INSTDIR"
  File "${STAGE_DIR}\termon.exe"
  File "${STAGE_DIR}\termond.exe"
  File "${STAGE_DIR}\LICENSE"
  File "${STAGE_DIR}\README.md"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Register in Windows Add/Remove Programs (per-user HKCU)
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "URLInfoAbout" "${APP_URL}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\termon.exe,0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Start Menu Shortcut" SecStartMenu
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\termon.exe" "" "$INSTDIR\termon.exe" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0
SectionEnd

Section "Desktop Shortcut" SecDesktop
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\termon.exe" "" "$INSTDIR\termon.exe" 0
SectionEnd

Section "Explorer Open in Termon Context Menu" SecExplorer
  ; Folder background right-click
  WriteRegStr HKCU "Software\Classes\Directory\Background\shell\Termon" "" "Open in Termon"
  WriteRegStr HKCU "Software\Classes\Directory\Background\shell\Termon" "Icon" '"$INSTDIR\termon.exe",0'
  WriteRegStr HKCU "Software\Classes\Directory\Background\shell\Termon\command" "" '"$INSTDIR\termon.exe" --working-directory "%V"'

  ; Folder item right-click
  WriteRegStr HKCU "Software\Classes\Directory\shell\Termon" "" "Open in Termon"
  WriteRegStr HKCU "Software\Classes\Directory\shell\Termon" "Icon" '"$INSTDIR\termon.exe",0'
  WriteRegStr HKCU "Software\Classes\Directory\shell\Termon\command" "" '"$INSTDIR\termon.exe" --working-directory "%1"'
SectionEnd

Section "Add Termon to User PATH" SecPath
  nsExec::ExecToLog `powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$$d = '$INSTDIR'; $$p = [Environment]::GetEnvironmentVariable('Path', 'User'); $$parts = @(); if ($$p) { $$parts = $$p -split ';' | Where-Object { $$_ -and ($$_ -ne $$d) } }; [Environment]::SetEnvironmentVariable('Path', (($$parts + $$d) -join ';'), 'User')"`
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=2000
SectionEnd

!insertmacro MUI_FUNCTION_DESCRIPTION_BEGIN
  !insertmacro MUI_DESCRIPTION_TEXT ${SecCore} "Core Termon terminal application and background session daemon (termon.exe + termond.exe)."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecStartMenu} "Create Start Menu shortcuts for Termon."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecDesktop} "Create a Termon shortcut on your Desktop."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecExplorer} "Add Open in Termon to Windows Explorer folder right-click menus."
  !insertmacro MUI_DESCRIPTION_TEXT ${SecPath} "Allow launching termon directly from PowerShell, Command Prompt, and Run dialogs."
!insertmacro MUI_FUNCTION_DESCRIPTION_END

Section "Uninstall"
  nsExec::ExecToLog 'taskkill /F /IM termon.exe'
  nsExec::ExecToLog 'taskkill /F /IM termond.exe'
  Sleep 300

  ; Remove Explorer right-click menu entries
  DeleteRegKey HKCU "Software\Classes\Directory\Background\shell\Termon"
  DeleteRegKey HKCU "Software\Classes\Directory\shell\Termon"

  ; Remove from User PATH
  nsExec::ExecToLog `powershell.exe -NoProfile -ExecutionPolicy Bypass -Command "$$d = '$INSTDIR'; $$p = [Environment]::GetEnvironmentVariable('Path', 'User'); if ($$p) { $$parts = $$p -split ';' | Where-Object { $$_ -and ($$_ -ne $$d) }; [Environment]::SetEnvironmentVariable('Path', ($$parts -join ';'), 'User') }"`
  SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=2000

  ; Remove shortcuts
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\Uninstall ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  ; Remove installed files
  Delete "$INSTDIR\termon.exe"
  Delete "$INSTDIR\termond.exe"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"

  ; Remove Add/Remove Programs entry
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
