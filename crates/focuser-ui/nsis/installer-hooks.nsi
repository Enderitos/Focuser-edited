; Focuser NSIS Installer Hooks
; 1. Creates a scheduled task to run Focuser at logon with highest privileges (no UAC prompt)
; 2. Registers the native messaging host for Chrome, Edge, and Firefox
; 3. On uninstall, takes Focuser's block out of the hosts file
; 4. On uninstall, removes the data directory the bundle identifier does not cover

!macro FocuserRequireSuccess
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP "Focuser machine installation could not verify or update a protected Windows resource. See the installer details."
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

; Verify the fixed destination before extracting or starting any app code.
; The System32 PowerShell command uses only fixed input and .NET APIs.
!macro FocuserVerifyInstallPath
  ${If} $INSTDIR != "$PROGRAMFILES64\Focuser Machine"
    MessageBox MB_ICONSTOP "Focuser Machine must be installed in the default Program Files location."
    SetErrorLevel 1
    Abort
  ${EndIf}
  SetOutPath "$WINDIR\System32"
  StrCpy $1 "$WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
  IfFileExists "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" 0 +2
    StrCpy $1 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  ; Mask: write/append/attributes, delete or delete-child, write DACL/owner,
  ; and generic write/all. On the volume root, only replacement rights matter.
  nsExec::ExecToLog `"$1" -NoP -NonI -C "$$ErrorActionPreference='Stop';$$s=[Security.Principal.SecurityIdentifier];$$t=@('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464');function v($$f,$$m){if($$f.Attributes-band 1024){throw 'Reparse point'};$$a=$$f.GetAccessControl();if($$a.GetOwner($$s).Value-notin $$t){throw 'Unsafe owner'};foreach($$r in $$a.GetAccessRules(1,1,$$s)){if($$r.AccessControlType-eq 0-and !($$r.PropagationFlags-band 2)-and ($$r.FileSystemRights-band $$m)-and $$r.IdentityReference.Value-notin $$t){throw 'Unsafe ACL'}}};function walk($$d){v $$d 0x500D0156;if($$d-is [IO.DirectoryInfo]){foreach($$f in $$d.GetFileSystemInfos()){walk $$f}}};$$p=[IO.DirectoryInfo][Environment]::GetFolderPath('ProgramFiles');v $$p.Parent 0x500C0040;v $$p 0x500D0156;walk ([IO.DirectoryInfo]::new($$p.FullName+'\Focuser Machine'))"`
  !insertmacro FocuserRequireSuccess
!macroend

!define FOCUSER_WEBVIEW_RUNTIME "SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}"

!macro NSIS_HOOK_PREINSTALL
  !insertmacro FocuserVerifyInstallPath
  SetRegView 64
  !ifndef FOCUSER_NATIVE_TEST
  ; The installer must not download and elevate a bootstrapper from temp.
  ; Require the machine runtime before retiring any working startup task.
  ReadRegStr $0 HKLM "${FOCUSER_WEBVIEW_RUNTIME}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    MessageBox MB_ICONSTOP "Install the Microsoft WebView2 Evergreen Runtime for all users before installing Focuser Machine."
    SetErrorLevel 1
    Abort
  ${EndIf}
  !endif
  SetOutPath "$INSTDIR"
  ; Use the new, verified package image to retire the task. Never invoke any
  ; legacy binary, even when the older application is still present.
  File /oname=focuser-migration.exe "${MAINBINARYSRCPATH}"
  nsExec::ExecToLog '"$INSTDIR\focuser-migration.exe" --prepare-machine-install'
  Pop $0
  Delete "$INSTDIR\focuser-migration.exe"
  Push $0
  !insertmacro FocuserRequireSuccess
!macroend

!macro NSIS_HOOK_POSTINSTALL
  nsExec::ExecToLog '"$INSTDIR\focuser-ui.exe" --register-machine-startup'
  !insertmacro FocuserRequireSuccess
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  SetRegView 64
  !insertmacro FocuserVerifyInstallPath
  SetOutPath "$INSTDIR"
  nsExec::ExecToLog '"$INSTDIR\focuser-ui.exe" --retire-startup-task'
  !insertmacro FocuserRequireSuccess
  ${If} $UpdateMode <> 1
    !ifndef FOCUSER_NATIVE_TEST
    !insertmacro CheckIfAppIsRunning "$INSTDIR\focuser-ui.exe" "Focuser Machine"
    !endif
    nsExec::ExecToLog '"$INSTDIR\focuser-ui.exe" --remove-hosts-blocks'
    !insertmacro FocuserRequireSuccess
  ${EndIf}

  ; Remove native messaging manifests
  Delete "$INSTDIR\native-messaging\com.focuser.native.json"
  Delete "$INSTDIR\native-messaging\com.focuser.native.firefox.json"
  RMDir "$INSTDIR\native-messaging"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; Tauri's "Delete app data" only clears paths named after the bundle id.
  ; The database lives under ProjectDirs, %APPDATA%\focuser\Focuser, so
  ; without this the checkbox left every block list behind.
  ;
  ; $UpdateMode is not optional: installing over an existing copy runs the
  ; uninstaller first, and this would wipe the user's rules on every update.
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    RMDir /r "$APPDATA\focuser\Focuser"
    RMDir "$APPDATA\focuser"
    RMDir /r "$LOCALAPPDATA\focuser\Focuser"
    RMDir "$LOCALAPPDATA\focuser"
    RMDir "$LOCALAPPDATA\Focuser"
  ${EndIf}
!macroend
