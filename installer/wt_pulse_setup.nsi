; WT Pulse — 1-Click Installer (NSIS 3.x, Unicode, Zero UAC, Auto-Launch)
Unicode True
SetCompressor /SOLID lzma
!include "LogicLib.nsh"

!define APP_NAME "WT Pulse"
!define APP_EXE "wt-pulse.exe"
!ifndef APP_VERSION
    !define APP_VERSION "1.4.0"
!endif
!define APP_PUBLISHER "WT Pulse Companion"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\WTPulse"

Name "${APP_NAME}"
OutFile "..\dist\WT-Pulse-Setup.exe"
InstallDir "$LOCALAPPDATA\Programs\WTPulse"
RequestExecutionLevel user
Icon "..\assets\icons\app.ico"
UninstallIcon "..\assets\icons\app.ico"
BrandingText "${APP_NAME} v${APP_VERSION}"

; True 1-Click installation: no wizard pages, goes straight to instfiles and launches!
ShowInstDetails nevershow
ShowUninstDetails nevershow
AutoCloseWindow true

Page instfiles
UninstPage instfiles

Section "Install"
    ; Gracefully close running instance if updating
    ExecWait 'taskkill /F /IM "${APP_EXE}"' $0

    SetOutPath "$INSTDIR"
    File "..\target\x86_64-pc-windows-msvc\release\${APP_EXE}"
    File "..\assets\icons\app.ico"

    SetOutPath "$INSTDIR\data"
    File "..\data\spaa_db.json"
    File "..\data\cas_nuke_db.json"
    File "..\data\locale_patterns.json"
    File "..\data\scoring_rules.json"
    File "..\data\loadout_presets.json"

    ; Seed user-editable databases in %APPDATA%\WTPulse\data without overwriting existing edits
    CreateDirectory "$APPDATA\WTPulse\data"
    SetOverwrite off
    SetOutPath "$APPDATA\WTPulse\data"
    File "..\data\spaa_db.json"
    File "..\data\cas_nuke_db.json"
    File "..\data\locale_patterns.json"
    File "..\data\scoring_rules.json"
    File "..\data\loadout_presets.json"
    SetOverwrite on

    SetOutPath "$APPDATA\WTPulse\sounds"
    SetOverwrite off
    File "..\assets\sounds\spaa_alert.wav"
    File "..\assets\sounds\cas_nuke_alert.wav"
    File "..\assets\sounds\revenge_alert.wav"
    SetOverwrite on

    SetOutPath "$INSTDIR"
    WriteUninstaller "$INSTDIR\Uninstall.exe"

    ; Shortcuts: Desktop & Start Menu
    CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
    CreateDirectory "$SMPROGRAMS\${APP_NAME}"
    CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "" "$INSTDIR\${APP_EXE}" 0
    CreateShortcut "$SMPROGRAMS\${APP_NAME}\Удалить ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe" "" "$INSTDIR\Uninstall.exe" 0

    ; Register in Windows "Installed Apps" / Add & Remove Programs (HKCU)
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "${APP_NAME} — War Thunder Tactical Overlay"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${APP_VERSION}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "${APP_PUBLISHER}"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\${APP_EXE},0"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
    WriteRegDWORD HKCU "${UNINSTALL_KEY}" "EstimatedSize" 2400

    ; Launch overlay immediately after 1-click install (unless silent CI flag /NOLAUNCH passed)
    ${IfNot} ${Silent}
        Exec '"$INSTDIR\${APP_EXE}"'
    ${EndIf}
SectionEnd

Section "Uninstall"
    ExecWait 'taskkill /F /IM "${APP_EXE}"' $0

    Delete "$DESKTOP\${APP_NAME}.lnk"
    Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
    Delete "$SMPROGRAMS\${APP_NAME}\Удалить ${APP_NAME}.lnk"
    RMDir "$SMPROGRAMS\${APP_NAME}"

    Delete "$INSTDIR\data\spaa_db.json"
    Delete "$INSTDIR\data\cas_nuke_db.json"
    Delete "$INSTDIR\data\locale_patterns.json"
    Delete "$INSTDIR\data\scoring_rules.json"
    RMDir "$INSTDIR\data"

    Delete "$INSTDIR\${APP_EXE}"
    Delete "$INSTDIR\app.ico"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"

    DeleteRegKey HKCU "${UNINSTALL_KEY}"
SectionEnd
