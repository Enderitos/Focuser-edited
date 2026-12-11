; Focuser NSIS Installer Hooks
; 1. Creates a scheduled task to run Focuser at logon with highest privileges (no UAC prompt)
; 2. Registers the native messaging host for Chrome, Edge, and Firefox
; 3. On uninstall, takes Focuser's block out of the hosts file
; 4. On uninstall, removes the data directory the bundle identifier does not cover

!include "StrFunc.nsh"
${StrRep}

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

!macro FocuserRegisterHost KEY NAME
  ClearErrors
  WriteRegStr HKLM "${KEY}" "" "$INSTDIR\native-messaging\${NAME}"
  ${If} ${Errors}
    MessageBox MB_ICONSTOP "Could not register Focuser native messaging."
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

!macro FocuserCheckHost KEY NAME
  ReadRegStr $0 HKLM "${KEY}" ""
  ${If} $0 != ""
  ${AndIf} $0 != "$INSTDIR\native-messaging\${NAME}"
    MessageBox MB_ICONSTOP "Another machine-wide Focuser native messaging host is registered."
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

!macro FocuserRemoveHost KEY NAME
  ReadRegStr $0 HKLM "${KEY}" ""
  ${If} $0 == "$INSTDIR\native-messaging\${NAME}"
    DeleteRegValue HKLM "${KEY}" ""
    DeleteRegKey /ifempty HKLM "${KEY}"
  ${EndIf}
!macroend

!macro FocuserNativeHosts OPERATION
  !insertmacro ${OPERATION} "Software\Google\Chrome\NativeMessagingHosts\com.focuser.native" "com.focuser.native.json"
  !insertmacro ${OPERATION} "Software\Microsoft\Edge\NativeMessagingHosts\com.focuser.native" "com.focuser.native.json"
  !insertmacro ${OPERATION} "Software\BraveSoftware\Brave-Browser\NativeMessagingHosts\com.focuser.native" "com.focuser.native.json"
  !insertmacro ${OPERATION} "Software\Mozilla\NativeMessagingHosts\com.focuser.native" "com.focuser.native.firefox.json"
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro FocuserVerifyInstallPath
  SetRegView 64
  ; The installer must not download and elevate a bootstrapper from temp.
  ; Require the machine runtime before retiring any working startup task.
  ReadRegStr $0 HKLM "${FOCUSER_WEBVIEW_RUNTIME}" "pv"
  ${If} $0 == ""
  ${OrIf} $0 == "0.0.0.0"
    MessageBox MB_ICONSTOP "Install the Microsoft WebView2 Evergreen Runtime for all users before installing Focuser Machine."
    SetErrorLevel 1
    Abort
  ${EndIf}
  SetOutPath "$INSTDIR"
  !insertmacro FocuserNativeHosts FocuserCheckHost
  SetRegView 32
  !insertmacro FocuserNativeHosts FocuserCheckHost
  SetRegView 64
  ; Use the new, verified package image to retire the task. Never invoke any
  ; legacy binary, even when the older application is still present.
  File /oname=focuser-migration.exe "${MAINBINARYSRCPATH}"
  nsExec::ExecToLog '"$INSTDIR\focuser-migration.exe" --retire-startup-task'
  Pop $0
  Delete "$INSTDIR\focuser-migration.exe"
  Push $0
  !insertmacro FocuserRequireSuccess
!macroend

!macro NSIS_HOOK_POSTINSTALL
  SetRegView 64

  ; ─── Register Native Messaging Host for browsers ──────────────────

  ; Build JSON-safe path (replace \ with /)
  ${StrRep} $1 "$INSTDIR\focuser-native.exe" "\" "/"

  ; Write Chrome/Edge native messaging manifest
  CreateDirectory "$INSTDIR\native-messaging"
  FileOpen $0 "$INSTDIR\native-messaging\com.focuser.native.json" w
  FileWrite $0 '{"name":"com.focuser.native","description":"Focuser Native Messaging Host","path":"$1","type":"stdio","allowed_origins":["chrome-extension://kdkmjbjegdcjdlbciifigfkifookbppg/"]}'
  FileClose $0

  ; Write Firefox native messaging manifest
  FileOpen $0 "$INSTDIR\native-messaging\com.focuser.native.firefox.json" w
  FileWrite $0 '{"name":"com.focuser.native","description":"Focuser Native Messaging Host","path":"$1","type":"stdio","allowed_extensions":["focuser@focuser-app"]}'
  FileClose $0

  !insertmacro FocuserNativeHosts FocuserRegisterHost
  SetRegView 32
  !insertmacro FocuserNativeHosts FocuserRegisterHost
  SetRegView 64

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
    !insertmacro CheckIfAppIsRunning "$INSTDIR\focuser-ui.exe" "Focuser Machine"
    nsExec::ExecToLog '"$INSTDIR\focuser-ui.exe" --remove-hosts-blocks'
    !insertmacro FocuserRequireSuccess
  ${EndIf}

  !insertmacro FocuserNativeHosts FocuserRemoveHost
  SetRegView 32
  !insertmacro FocuserNativeHosts FocuserRemoveHost
  SetRegView 64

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
