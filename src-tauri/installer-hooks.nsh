!macro WayrillToolGuard Prefix Tool Executable
Function ${Prefix}WayrillCheck${Tool}Closed
  tool_retry:
  IfFileExists "$INSTDIR\${Executable}" 0 tool_closed
  ; Request write access without creating or changing the file. Windows denies
  ; this while its image is running. Only this installation's binary is checked.
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\${Executable}", i 0x40000000, i 7, p 0, i 3, i 0, p 0) p.r0'
  ${If} $0 != -1
    System::Call 'kernel32::CloseHandle(p r0)'
    Goto tool_closed
  ${EndIf}
  System::Call 'kernel32::GetLastError() i.r1'
  ${If} $1 = 2
  ${OrIf} $1 = 3
    Goto tool_closed
  ${EndIf}
  IfSilent tool_abort
  MessageBox MB_ICONEXCLAMATION|MB_RETRYCANCEL "Close Wayrill ${Tool} before continuing.$\r$\n$\r$\nIf ${Tool} is already closed, check that its installed executable can be updated." IDRETRY tool_retry
  tool_abort:
    SetErrorLevel 1
    Abort
  tool_closed:
FunctionEnd
!macroend
!insertmacro WayrillToolGuard "" "Aquifer" "Aquifer\wayrill-aquifer.exe"
!insertmacro WayrillToolGuard "un." "Aquifer" "Aquifer\wayrill-aquifer.exe"
!insertmacro WayrillToolGuard "" "Pool" "Pool\wayrill-pool.exe"
!insertmacro WayrillToolGuard "un." "Pool" "Pool\wayrill-pool.exe"

!macro WayrillToolShortcut Tool Executable
  IfFileExists "$INSTDIR\${Executable}" 0 +2
  CreateShortcut "$SMPROGRAMS\$AppStartMenuFolder\Wayrill ${Tool}.lnk" "$INSTDIR\${Executable}"
!macroend

!macro WayrillRemoveToolShortcuts Tool Executable
  !insertmacro IsShortcutTarget "$SMPROGRAMS\$AppStartMenuFolder\Wayrill ${Tool}.lnk" "$INSTDIR\${Executable}"
  Pop $0
  ${If} $0 = 1
    Delete "$SMPROGRAMS\$AppStartMenuFolder\Wayrill ${Tool}.lnk"
  ${EndIf}
  !insertmacro IsShortcutTarget "$SMPROGRAMS\Wayrill ${Tool}.lnk" "$INSTDIR\${Executable}"
  Pop $0
  ${If} $0 = 1
    Delete "$SMPROGRAMS\Wayrill ${Tool}.lnk"
  ${EndIf}
!macroend

!include TextFunc.nsh
!define WAYRILL_HOOK_DIR "${__FILEDIR__}"
Var WayrillInstallerPid
Var WayrillRestoreDesktop
Var WayrillUnattended
Var WayrillDesktopWindow
Var WayrillReopenAquifer
Var WayrillReopenPool
Var WayrillWritingPackage
Var WayrillToolPid

Function WayrillReadInstallMode
  ; Match whole argv entries so paths containing a switch stay paths.
  System::Call 'kernel32::GetCommandLineW() p.r5'
  System::Call 'shell32::CommandLineToArgvW(p r5, *i .r0) p.r1'
  ${If} $1 P<> 0
    StrCpy $2 $1
    ${DoWhile} $0 > 1
      IntOp $0 $0 - 1
      System::Int64Op $2 + ${NSIS_PTR_SIZE}
      Pop $2
      System::Call '*$2(p .r3)'
      System::Call 'kernel32::lstrcmpW(p r3, w "--silent") i.r4'
      ${If} $4 = 0
        StrCpy $WayrillRestoreDesktop 1
        SetSilent silent
      ${Else}
        System::Call 'kernel32::lstrcmpW(p r3, w "--unattended") i.r4'
        ${If} $4 = 0
          StrCpy $WayrillRestoreDesktop 1
          StrCpy $WayrillUnattended 1
        ${EndIf}
      ${EndIf}
    ${Loop}
    System::Call 'kernel32::LocalFree(p r1)'
  ${EndIf}
  ; An explicit quiet switch takes precedence.
  IfSilent 0 +2
  StrCpy $WayrillUnattended 0
FunctionEnd
!macro WayrillReadInstallerLog Action LogPath
  Pop $0
  StrCpy $1 ""
  ClearErrors
  FileOpen $2 "${LogPath}" r
  IfErrors wayrill_log_${Action}_missing
  wayrill_log_${Action}_next:
    ClearErrors
    FileReadUTF16LE $2 $3
    IfErrors wayrill_log_${Action}_done
    ${TrimNewLines} $3 $3
    DetailPrint $3
    StrCpy $1 "$1$3$\r$\n"
    Goto wayrill_log_${Action}_next
  wayrill_log_${Action}_done:
    FileClose $2
    Goto wayrill_log_${Action}_check
  wayrill_log_${Action}_missing:
    StrCpy $1 "Setup did not return its diagnostic log."
    DetailPrint $1
    StrCpy $0 1
  wayrill_log_${Action}_check:
!macroend
!macro WayrillCheckExit Action
  !insertmacro WayrillReadInstallerLog ${Action} "$PLUGINSDIR\Wayrill-Service.log"
  ${If} $0 != 0
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "Wayrill setup failed:$\r$\n$1"
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend
Function WayrillStageInstallerScripts
  InitPluginsDir
  SetOutPath "$PLUGINSDIR"
  File /oname=Installer-Service.ps1 "${WAYRILL_HOOK_DIR}\..\service\scripts\Installer-Service.ps1"
  File /oname=Installer-Lifecycle.ps1 "${WAYRILL_HOOK_DIR}\..\service\scripts\Installer-Lifecycle.ps1"
  File /oname=Installer-Recovery.ps1 "${WAYRILL_HOOK_DIR}\..\service\scripts\Installer-Recovery.ps1"
  File /oname=Package-Files.ps1 "${WAYRILL_HOOK_DIR}\..\service\scripts\Package-Files.ps1"
FunctionEnd

!macro WayrillInstallerAction Action Parameters Label
  Delete "$PLUGINSDIR\Wayrill-Service.log"
  ${DisableX64FSRedirection}
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\Installer-Service.ps1" -LogPath "$PLUGINSDIR\Wayrill-Service.log" -Action ${Action} ${Parameters}'
  ${EnableX64FSRedirection}
  !insertmacro WayrillCheckExit ${Label}
!macroend

Function WayrillRememberDesktopWindow
  !insertmacro WayrillInstallerAction DesktopProcess "" DesktopProcess
  ${TrimNewLines} $1 $0
  ${If} $0 == "closed"
    StrCpy $WayrillDesktopWindow "closed"
    Return
  ${EndIf}

  StrCpy $WayrillDesktopWindow "normal"
  StrCpy $5 "Wayrill"
  Call WayrillFindEditorWindow
  ${If} $1 P= 0
    Return
  ${EndIf}
  System::Call 'user32::IsWindowVisible(p r1) i.r2'
  System::Call 'user32::IsIconic(p r1) i.r3'
  System::Call 'user32::IsZoomed(p r1) i.r4'
  ${If} $2 = 0
    StrCpy $WayrillDesktopWindow "tray"
  ${ElseIf} $3 <> 0
    StrCpy $WayrillDesktopWindow "minimized"
  ${ElseIf} $4 <> 0
    StrCpy $WayrillDesktopWindow "maximized"
  ${EndIf}
FunctionEnd

Function WayrillFindEditorWindow
  ; $0 is a verified PID and $5 is the editor title prefix. Ignore helper windows.
  StrCpy $1 0
  StrLen $6 "$5 "
  ${Do}
    System::Call 'user32::FindWindowExW(p 0, p r1, p 0, p 0) p.r1'
    ${If} $1 P= 0
      ${ExitDo}
    ${EndIf}
    System::Call 'user32::GetWindowThreadProcessId(p r1, *i .r2)'
    ${If} $2 <> $0
      ${Continue}
    ${EndIf}
    System::Call 'user32::GetWindowTextW(p r1, w .r2, i ${NSIS_MAX_STRLEN})'
    StrCpy $3 $2 $6
    ${If} $2 != $5
    ${AndIf} $3 != "$5 "
      ${Continue}
    ${EndIf}
    ${ExitDo}
  ${Loop}
FunctionEnd

!macro WayrillRetireTool Tool Executable HandoffVersion
Function WayrillRetire${Tool}
  IfFileExists "$INSTDIR\${Executable}" 0 retired
  !insertmacro WayrillInstallerAction DesktopProcess "-Tool ${Tool}" Find${Tool}
  ${TrimNewLines} $1 $0
  ${If} $0 == "closed"
    Goto retired
  ${EndIf}
  StrCpy $WayrillToolPid $0
  DetailPrint "Closing Wayrill ${Tool}"
  ${GetFileVersion} "$INSTDIR\${Executable}" $2
  ${VersionCompare} "$2" "${HandoffVersion}" $2
  ${If} $2 = 2
    IfSilent legacy_cancel
    ${If} $WayrillUnattended = 1
      MessageBox MB_ICONSTOP|MB_OK "Save your work and close Wayrill ${Tool}, then try the update again."
      Goto legacy_cancel
    ${EndIf}
    MessageBox MB_ICONEXCLAMATION|MB_OKCANCEL "Save any work and finish active operations in Wayrill ${Tool}. Select OK when setup can close it. Setup will reopen it after the upgrade." IDCANCEL legacy_cancel
    StrCpy $0 $WayrillToolPid
    StrCpy $5 "Wayrill ${Tool}"
    Call WayrillFindEditorWindow
    ${If} $1 P<> 0
      System::Call 'user32::PostMessageW(p r1, i ${WM_CLOSE}, p 0, p 0)'
    ${EndIf}
  ${Else}
    nsis_tauri_utils::RunAsUser "$INSTDIR\${Executable}" "--installer-exit"
  ${EndIf}

  !insertmacro WayrillInstallerAction WaitTool "-Tool ${Tool} -ProcessId $WayrillToolPid" Wait${Tool}
  StrCpy $WayrillReopen${Tool} 1
  retired:
    Return
  legacy_cancel:
    DetailPrint "The older Wayrill ${Tool} stayed open. Save your work and close it before retrying setup."
    SetErrorLevel 1
    Abort
FunctionEnd
!macroend

!insertmacro WayrillRetireTool "Aquifer" "Aquifer\wayrill-aquifer.exe" "0.2.12.0"
!insertmacro WayrillRetireTool "Pool" "Pool\wayrill-pool.exe" "0.1.17.0"

!macro WayrillRestoreTool Tool Executable
  ${If} $WayrillReopen${Tool} = 1
  ${AndIf} ${FileExists} "$INSTDIR\${Executable}"
    nsis_tauri_utils::RunAsUser "$INSTDIR\${Executable}" ""
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  ${If} $INSTDIR != "$PROGRAMFILES64\Wayrill"
    IfSilent +2
    MessageBox MB_ICONSTOP|MB_OK "Install Wayrill in Program Files to protect its networking service."
    SetErrorLevel 1
    Abort
  ${EndIf}
  Call WayrillPrepareResources
  Call WayrillStageInstallerScripts
  Call WayrillRetireAquifer
  Call WayrillRetirePool
  Call WayrillUninstallPreviousVersion
  SetOutPath "$PLUGINSDIR"
  File /oname=installer-manifest.json "${WAYRILL_HOOK_DIR}\..\.tools\installer-service\manifest.json"
  File /oname=upgrade-protection.exe "${WAYRILL_HOOK_DIR}\..\.tools\installer-service\wayrill-service.exe"
  Delete "$PLUGINSDIR\Wayrill-Service.log"
  ${DisableX64FSRedirection}
  System::Call 'kernel32::GetCurrentProcessId() i.r4'
  StrCpy $WayrillInstallerPid $4
  StrCpy $5 ""
  ${If} $WayrillRestoreDesktop = 1
    StrCpy $5 "-SilentDesktop"
  ${EndIf}
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\Installer-Service.ps1" -Action Prepare -LogPath "$PLUGINSDIR\Wayrill-Service.log" -InstallerPid $WayrillInstallerPid $5'
  ${EnableX64FSRedirection}
  !insertmacro WayrillCheckExit Prepare
  Call WayrillCheckAquiferClosed
  Call WayrillCheckPoolClosed
  SetOutPath "$INSTDIR"
!macroend
!macro NSIS_HOOK_POSTINSTALL
  ; Hash-named DLLs are immutable and may still be mapped by open browsers.
  ; Reinstalling the same build must not try to overwrite a mapped image. The
  ; service package's full SHA-256 checks still verify any existing copy.
  SetOutPath "$INSTDIR\Service\timezone"
  SetOverwrite off
  File "${WAYRILL_HOOK_DIR}\..\.tools\installer-service\timezone\wayrill-timezone-*.dll"
  SetOutPath "$INSTDIR\Service\timezone\x86"
  File "${WAYRILL_HOOK_DIR}\..\.tools\installer-service\timezone\x86\wayrill-timezone-*.dll"
  SetOverwrite on
  ; Retire the previous Aquifer-owned redistribution, not the user's WinSCP.
  Delete "$INSTDIR\Aquifer\third-party\WinSCP-6.5.7-source.zip"
  Delete "$INSTDIR\Aquifer\licenses\WinSCP-GPL-3.txt"
  Delete "$INSTDIR\Aquifer\licenses\WinSCP-NOTICE.txt"
  ClearErrors
  ${If} $NoShortcutMode <> 1
    !insertmacro MUI_STARTMENU_WRITE_BEGIN Application
      CreateDirectory "$SMPROGRAMS\$AppStartMenuFolder"
      !insertmacro WayrillToolShortcut "Aquifer" "Aquifer\wayrill-aquifer.exe"
      !insertmacro WayrillToolShortcut "Pool" "Pool\wayrill-pool.exe"
    !insertmacro MUI_STARTMENU_WRITE_END
  ${EndIf}
  !insertmacro MUI_HEADER_TEXT "Restarting Wayrill service" "Starting the networking service and restoring the previous routing state."
  DetailPrint "Restarting Wayrill service"
  Delete "$PLUGINSDIR\Wayrill-Service.log"
  ${DisableX64FSRedirection}
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$INSTDIR\Service\scripts\Installer-Service.ps1" -Action Install -PreviousManifest "$PLUGINSDIR\previous-manifest.json" -LogPath "$PLUGINSDIR\Wayrill-Service.log" -InstallerPid $WayrillInstallerPid'
  ${EnableX64FSRedirection}
  !insertmacro WayrillCheckExit Install
  ${If} $WayrillResourcesRequested = 1
    WriteRegDWORD HKLM "SOFTWARE\Wayrill" "ResourceFiles" $WayrillResourcesMask
  ${EndIf}
  IfFileExists "$INSTDIR\Service\Installation-Recovery.txt" 0 wayrill_profile_recovery_done
    DetailPrint "Installation completed. Previous routing needs attention; see Installation-Recovery.txt."
    IfSilent wayrill_profile_recovery_done
    MessageBox MB_ICONEXCLAMATION|MB_OK "Wayrill was installed successfully, but previous routing could not be restored.$\r$\n$\r$\nOpen Wayrill to inspect Runtime and Help > Application logs. Check your saved graph before starting routing.$\r$\n$\r$\nThe error is saved in Service\Installation-Recovery.txt. The original profile was preserved. Your graph and Stash have not been reset."
  wayrill_profile_recovery_done:
  SetOutPath "$INSTDIR"
!macroend
!macro NSIS_HOOK_PREUNINSTALL
  Call un.WayrillCheckAquiferClosed
  Call un.WayrillCheckPoolClosed
  !insertmacro MUI_STARTMENU_GETFOLDER Application $AppStartMenuFolder
  !insertmacro WayrillRemoveToolShortcuts "Aquifer" "Aquifer\wayrill-aquifer.exe"
  !insertmacro WayrillRemoveToolShortcuts "Pool" "Pool\wayrill-pool.exe"
  InitPluginsDir
  CopyFiles /SILENT "$INSTDIR\Service\scripts\Installer-Service.ps1" "$PLUGINSDIR\Installer-Service.ps1"
  CopyFiles /SILENT "$INSTDIR\Service\scripts\Installer-Recovery.ps1" "$PLUGINSDIR\Installer-Recovery.ps1"
  CopyFiles /SILENT "$INSTDIR\Service\scripts\Package-Files.ps1" "$PLUGINSDIR\Package-Files.ps1"
  CopyFiles /SILENT "$INSTDIR\Service\scripts\Installer-Lifecycle.ps1" "$PLUGINSDIR\Installer-Lifecycle.ps1"
  Delete "$PLUGINSDIR\Wayrill-Service.log"
  ${DisableX64FSRedirection}
  nsExec::Exec '"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$PLUGINSDIR\Installer-Service.ps1" -Action Uninstall -LogPath "$PLUGINSDIR\Wayrill-Service.log"'
  ${EnableX64FSRedirection}
  !insertmacro WayrillCheckExit Uninstall
  SetOutPath "$INSTDIR"
!macroend
