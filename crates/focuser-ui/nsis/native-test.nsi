Unicode True
RequestExecutionLevel admin
Name "Focuser Machine (Native Prototype)"
OutFile "${OUTPUT}"
InstallDir "$PROGRAMFILES64\Focuser Machine"
ShowInstDetails show
ShowUninstDetails show
CRCCheck force

!include "LogicLib.nsh"
!include "x64.nsh"
!define MAINBINARYSRCPATH "${PAYLOAD}\focuser-ui.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\FocuserNativePrototype"

Var SetupRoot
Var SetupStage

; Check Program Files before creating anything, then check the setup tree
; before extracting elevated code. Never invoke anything from user temp.
!macro VerifySetupPath IncludeWorkspace
  SetOutPath "$WINDIR\System32"
  StrCpy $1 "$WINDIR\System32\WindowsPowerShell\v1.0\powershell.exe"
  IfFileExists "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe" 0 +2
    StrCpy $1 "$WINDIR\Sysnative\WindowsPowerShell\v1.0\powershell.exe"
  nsExec::ExecToLog `"$1" -NoP -NonI -C "$$ErrorActionPreference='Stop';$$t=@('S-1-5-18','S-1-5-32-544','S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464');$$s=[Security.Principal.SecurityIdentifier];function v($$f,$$m){if($$f.Attributes-band 1024){throw 'Reparse point'};$$a=$$f.GetAccessControl();if($$a.GetOwner($$s).Value-notin $$t){throw 'Unsafe owner'};foreach($$r in $$a.GetAccessRules(1,1,$$s)){if($$r.AccessControlType-eq 0-and !($$r.PropagationFlags-band 2)-and ($$r.FileSystemRights-band $$m)-and $$r.IdentityReference.Value-notin $$t){throw 'Unsafe ACL'}}};function walk($$d){v $$d 0x500D0156;if($$d-is [IO.DirectoryInfo]){foreach($$f in $$d.GetFileSystemInfos()){walk $$f}}};$$p=[IO.DirectoryInfo][Environment]::GetFolderPath('ProgramFiles');for($$a=$$p.Parent;$$null-ne $$a;$$a=$$a.Parent){v $$a 0x500C0040};v $$p 0x500D0156;if(${IncludeWorkspace}){walk ([IO.DirectoryInfo]::new($$p.FullName+'\Focuser Machine Setup'))}"`
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONSTOP "Focuser could not verify the protected Program Files setup directory. See setup details."
    SetErrorLevel 1
    Abort
  ${EndIf}
!macroend

!macro CreateSetupStage
  !insertmacro VerifySetupPath "$$false"
  StrCpy $SetupRoot "$PROGRAMFILES64\Focuser Machine Setup"
  ClearErrors
  CreateDirectory "$SetupRoot"
  IfErrors failed
  !insertmacro VerifySetupPath "$$true"
  ClearErrors
  GetTempFileName $SetupStage "$SetupRoot"
  IfErrors failed
  Delete "$SetupStage"
  CreateDirectory "$SetupStage\payload"
  IfErrors failed
  !insertmacro VerifySetupPath "$$true"
  SetOutPath "$SetupStage"
  ClearErrors
  File /oname=focuser-setup.exe "${MAINBINARYSRCPATH}"
  IfErrors failed
!macroend

!macro RunSetup Operation
  ; Dropping the stage as current directory lets the helper move its payload.
  SetOutPath "$WINDIR\System32"
  nsExec::ExecToLog '"$SetupStage\focuser-setup.exe" --native-setup-${Operation} "${IDENTITY_SHA256}"'
  Pop $0
  ; Clean up only our own extraction. The helper owns the durable journal
  ; and prior build, which remain available after interruption or failure.
  RMDir /r "$SetupStage"
  ${If} $0 != 0
    Goto failed
  ${EndIf}
!macroend

!macro AskForQuit
  IfSilent +3
  MessageBox MB_OKCANCEL|MB_ICONINFORMATION "If Focuser is running, select OK and then use Quit from its tray menu. If a browser or Focuser CLI command holds the installation, close it. Setup will wait up to 90 seconds." IDOK +2
  Abort
!macroend

Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Function .onInit
  ${IfNot} ${RunningX64}
    Abort
  ${EndIf}
  StrCpy $INSTDIR "$PROGRAMFILES64\Focuser Machine"
FunctionEnd

Function un.onInit
  ${IfNot} ${RunningX64}
  ${OrIf} $INSTDIR != "$PROGRAMFILES64\Focuser Machine"
    Abort
  ${EndIf}
FunctionEnd

Section "Native prototype"
  SetRegView 64
  ReadRegStr $0 HKLM "${UNINSTALL_KEY}" "InstallLocation"
  ${If} $0 == "$INSTDIR"
    !insertmacro AskForQuit
  ${EndIf}
  !insertmacro CreateSetupStage
  SetOutPath "$SetupStage\payload"
  ClearErrors
  File "${MAINBINARYSRCPATH}"
  File "${PAYLOAD}\focuser-native.exe"
  File "${PAYLOAD}\focuser-cli.exe"
  File "${IDENTITY_FILE}"
  WriteUninstaller "$SetupStage\payload\uninstall.exe"
  IfErrors failed
  !insertmacro RunSetup "install"
  Goto done
  failed:
    MessageBox MB_ICONSTOP "Focuser setup stopped. See setup details for the cause and any recovery instructions."
    SetErrorLevel 1
    Abort
  done:
SectionEnd

Section "Uninstall"
  !insertmacro AskForQuit
  !insertmacro CreateSetupStage
  !insertmacro RunSetup "uninstall"
  Goto done
  failed:
    MessageBox MB_ICONSTOP "Focuser uninstall stopped. See setup details for the cause and any recovery instructions."
    SetErrorLevel 1
    Abort
  done:
SectionEnd
