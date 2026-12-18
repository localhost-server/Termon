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

!define MUI_ABORTWARNING
!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_WELCOMEPAGE_TITLE "Welcome to ${APP_NAME} ${VERSION} Setup"
!define MUI_WELCOMEPAGE_TEXT "This wizard will install ${APP_NAME}, a fast offline browser-style terminal with session history, splits, and crash restore.$\r$\n$\r$\nClick Next to continue."
!define MUI_FINISHPAGE_RUN "$INSTDIR\termon.exe"
!define MUI_FINISHPAGE_RUN_TEXT "Launch ${APP_NAME}"

; Installer pages
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_LICENSE "${LICENSE_FILE}"
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

; Uninstaller pages
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "English"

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

Section 'Explorer "Open in Termon" Context Menu' SecExplorer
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
  !insertmacro MUI_DESCRIPTION_TEXT ${SecExplorer} 'Add "Open in Termon" to Windows Explorer folder right-click menus.'
  !insertmacro MUI_DESCRIPTION_TEXT ${SecPath} "Allow launching 'termon' directly from PowerShell, Command Prompt, and Run dialogs."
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
