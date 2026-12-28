Unicode True
RequestExecutionLevel admin
Name "Focuser"
BrandingText "Focuser"
VIProductVersion "${APP_VERSION}.0"
VIAddVersionKey "ProductName" "Focuser"
VIAddVersionKey "ProductVersion" "${APP_VERSION}"
VIAddVersionKey "FileDescription" "Focuser Setup"
VIAddVersionKey "FileVersion" "${APP_VERSION}"
OutFile "${OUTPUT}"
InstallDir "$PROGRAMFILES64\Focuser Machine"
ShowInstDetails show
ShowUninstDetails show
CRCCheck force

!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "x64.nsh"
!include "MUI2.nsh"
!include "nsDialogs.nsh"
!define NATIVE_UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\FocuserNativePrototype"
!define MUI_ICON "..\icons\icon.ico"
!define MUI_UNICON "${MUI_ICON}"
!define MAINBINARYSRCPATH "${PAYLOAD}\focuser-ui.exe"

Var SetupRoot
Var SetupStage
Var SetupTitle
Var VersionSummary
Var DesktopChoice
Var DesktopCheckbox
Var RemoveDataChoice
Var RemoveDataCheckbox
Var RemovalSucceeded
Var RemovalSummary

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
    DetailPrint "Could not verify the protected Program Files setup directory."
    Goto failed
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
  GetTempFileName $2 "$SetupRoot"
  IfErrors failed
  Delete "$2"
  IfErrors failed
  CreateDirectory "$2\payload"
  IfErrors failed
  !insertmacro VerifySetupPath "$$true"
  ; Cleanup owns only a stage whose protected layout passed verification.
  StrCpy $SetupStage $2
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
  ${If} $0 != 0
    Goto failed
  ${EndIf}
!macroend

Page custom SetupOptions SetupOptionsLeave
!define MUI_PAGE_HEADER_TEXT "$SetupTitle"
!define MUI_PAGE_HEADER_SUBTEXT "Verify, install and configure Focuser."
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "Focuser setup complete"
!define MUI_FINISHPAGE_TEXT "Focuser ${APP_VERSION} is installed."
!define MUI_WELCOMEFINISHPAGE_BITMAP "setup-brand.bmp"
!define MUI_FINISHPAGE_RUN
!define MUI_FINISHPAGE_RUN_TEXT "Open Focuser"
!define MUI_FINISHPAGE_RUN_FUNCTION OpenFocuser
!insertmacro MUI_PAGE_FINISH
UninstPage custom un.RemoveOptions un.RemoveOptionsLeave
!define MUI_PAGE_HEADER_TEXT "Removing Focuser"
!define MUI_PAGE_HEADER_SUBTEXT "Remove Focuser and its Windows integration."
!insertmacro MUI_UNPAGE_INSTFILES
!define MUI_UNWELCOMEFINISHPAGE_BITMAP "setup-brand.bmp"
!define MUI_FINISHPAGE_TITLE "Focuser removal complete"
!define MUI_FINISHPAGE_TEXT "$RemovalSummary$\r$\n$\r$\nYour browser extensions are still installed. You can remove them from your browser's extensions page."
!define MUI_PAGE_CUSTOMFUNCTION_PRE un.ShowRemovalCompletion
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "English"

Function SetupOptions
  !insertmacro MUI_HEADER_TEXT "$SetupTitle" "Install to the protected Program Files location."
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    MessageBox MB_ICONSTOP "Focuser could not show setup options. Close setup and try again."
    Quit
  ${EndIf}
  ${NSD_CreateLabel} 0 0 100% 25u "$VersionSummary"
  Pop $0
  ${NSD_CreateLabel} 0 33u 100% 25u "Focuser program files and Chrome and Firefox integration are installed for this computer."
  Pop $0
  ${NSD_CreateLabel} 0 61u 100% 25u "Application data, settings, and automatic startup belong to your Windows account."
  Pop $0
  ${NSD_CreateCheckbox} 0 96u 100% 13u "Create a &desktop shortcut"
  Pop $DesktopCheckbox
  ${NSD_SetState} $DesktopCheckbox $DesktopChoice
  nsDialogs::Show
FunctionEnd

Function SetupOptionsLeave
  ${NSD_GetState} $DesktopCheckbox $DesktopChoice
FunctionEnd

Function OpenFocuser
  nsExec::ExecToStack '"$SetupStage\focuser-setup.exe" --native-setup-open "${IDENTITY_SHA256}"'
  Pop $0
  Pop $1
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION "Focuser is installed. Setup could not open it. Open Focuser from the Start menu or notification area.$\r$\n$\r$\n$1"
  ${EndIf}
FunctionEnd

Function .onGUIEnd
  ${If} $SetupStage != ""
    SetOutPath "$WINDIR\System32"
    RMDir /r "$SetupStage"
    StrCpy $SetupStage ""
  ${EndIf}
FunctionEnd

Function .onInit
  ${IfNot} ${RunningX64}
    Abort
  ${EndIf}
  StrCpy $INSTDIR "$PROGRAMFILES64\Focuser Machine"
  SetRegView 64
  SetShellVarContext current
  StrCpy $VersionSummary "Incoming version: ${APP_VERSION}"
  StrCpy $DesktopChoice ${BST_UNCHECKED}

  ClearErrors
  ReadRegStr $0 HKLM "${NATIVE_UNINSTALL_KEY}" "InstallLocation"
  ${If} ${Errors}
    StrCpy $SetupTitle "Install Focuser"
  ${Else}
    IfFileExists "$DESKTOP\Focuser.lnk" 0 +2
      StrCpy $DesktopChoice ${BST_CHECKED}
    ReadRegStr $0 HKLM "${NATIVE_UNINSTALL_KEY}" "DisplayVersion"
    ${If} $0 == ""
      StrCpy $0 "Unavailable"
    ${EndIf}
    StrCpy $VersionSummary "Installed version: $0$\r$\n$VersionSummary"
    ReadRegStr $0 HKLM "${NATIVE_UNINSTALL_KEY}" "SourceSHA"
    ${If} $0 == "${SOURCE_SHA}"
      StrCpy $SetupTitle "Repair Focuser"
    ${Else}
      StrCpy $SetupTitle "Upgrade Focuser"
    ${EndIf}
  ${EndIf}
FunctionEnd

Function un.onInit
  ${IfNot} ${RunningX64}
  ${OrIf} $INSTDIR != "$PROGRAMFILES64\Focuser Machine"
    MessageBox MB_ICONSTOP "Open Focuser from Settings > Apps > Installed apps to uninstall it from the protected Program Files location." /SD IDOK
    SetErrorLevel 1
    Abort
  ${EndIf}
  StrCpy $RemoveDataChoice ${BST_UNCHECKED}
  IfSilent 0 done
  ${un.GetParameters} $0
  ; Match an entire, unquoted option. Only an explicit silent opt-in erases data.
  ${un.GetOptionsS} " $0 " " /REMOVEAPPDATA=1 " $1
  IfErrors done
  StrCpy $RemoveDataChoice ${BST_CHECKED}
  done:
FunctionEnd

Function un.RemoveOptions
  !insertmacro MUI_HEADER_TEXT "Uninstall Focuser" "Choose whether to keep your application data."
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    MessageBox MB_ICONSTOP "Focuser could not show removal options. Close the uninstaller and try again."
    SetErrorLevel 1
    Quit
  ${EndIf}
  ${NSD_CreateLabel} 0 0 100% 27u "Focuser and its Windows integration will be removed. Your browser extensions will stay installed."
  Pop $0
  ${NSD_CreateLabel} 0 29u 100% 28u "If Focuser is protected by an active lock, wait for the lock to end or unlock Focuser before uninstalling."
  Pop $0
  ${NSD_CreateCheckbox} 0 62u 100% 13u "Also remove my application &data"
  Pop $RemoveDataCheckbox
  ${NSD_SetState} $RemoveDataCheckbox $RemoveDataChoice
  ${NSD_CreateLabel} 0 80u 100% 41u "This permanently removes saved block lists, schedules, allowances, Intentional Override settings, statistics, and preferences for this Windows account. Leave the box unchecked to keep your data."
  Pop $0
  nsDialogs::Show
FunctionEnd

Function un.RemoveOptionsLeave
  ${NSD_GetState} $RemoveDataCheckbox $RemoveDataChoice
FunctionEnd

Function un.ShowRemovalCompletion
  ${If} $RemovalSucceeded != 1
    Abort
  ${EndIf}
FunctionEnd

Section "Focuser"
  DetailPrint "Verifying the protected setup workspace"
  !insertmacro CreateSetupStage
  DetailPrint "Preparing Focuser ${APP_VERSION}"
  SetOutPath "$SetupStage\payload"
  ClearErrors
  File "${MAINBINARYSRCPATH}"
  File "${PAYLOAD}\focuser-native.exe"
  File "${PAYLOAD}\focuser-cli.exe"
  File "${IDENTITY_FILE}"
  WriteUninstaller "$SetupStage\payload\uninstall.exe"
  IfErrors failed
  !insertmacro RunSetup "install"
  ReadRegStr $0 HKLM "${NATIVE_UNINSTALL_KEY}" "SourceSHA"
  ${If} $0 != "${SOURCE_SHA}"
    DetailPrint "A pending transaction was completed. Run this installer again to install the requested build."
    Goto failed
  ${EndIf}
  DetailPrint "Updating shortcuts for your Windows account"
  nsExec::ExecToLog '"$SetupStage\focuser-setup.exe" --native-setup-shortcuts $DesktopChoice'
  Pop $0
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION "Focuser is installed. Setup could not update its shortcuts. Check for a conflicting Focuser shortcut or unavailable Desktop and Start Menu folders, then rerun setup to retry." /SD IDOK
  ${EndIf}
  IfSilent 0 done
    Call .onGUIEnd
  Goto done
  failed:
    Call .onGUIEnd
    MessageBox MB_ICONSTOP "Focuser setup stopped. Open Show details for the cause and recovery steps before retrying." /SD IDOK
    SetErrorLevel 1
    Abort
  done:
SectionEnd

Section "Uninstall"
  DetailPrint "Verifying the protected setup workspace"
  !insertmacro CreateSetupStage
  SetOutPath "$WINDIR\System32"
  nsExec::ExecToLog '"$SetupStage\focuser-setup.exe" --native-setup-uninstall "${IDENTITY_SHA256}" $RemoveDataChoice'
  Pop $0
  ${If} $0 != 0
    Goto failed
  ${EndIf}
  RMDir /r "$SetupStage"
  StrCpy $RemovalSucceeded 1
  StrCpy $RemovalSummary "Focuser was removed. Your application data was kept."
  ${If} $RemoveDataChoice == ${BST_CHECKED}
    StrCpy $RemovalSummary "Focuser and your application data were removed."
  ${EndIf}
  Goto done
  failed:
    ${If} $SetupStage != ""
      SetOutPath "$WINDIR\System32"
      RMDir /r "$SetupStage"
    ${EndIf}
    MessageBox MB_ICONSTOP "Focuser could not finish removal. Open Show details for the cause and recovery instructions." /SD IDOK
    SetErrorLevel 1
    Abort
  done:
SectionEnd
