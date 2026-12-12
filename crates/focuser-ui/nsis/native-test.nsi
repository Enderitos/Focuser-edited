Unicode True
RequestExecutionLevel admin
Name "Focuser Machine (Native Prototype)"
OutFile "${OUTPUT}"
InstallDir "$PROGRAMFILES64\Focuser Machine"
ShowInstDetails show
ShowUninstDetails show

!include "LogicLib.nsh"
!include "x64.nsh"
!define FOCUSER_NATIVE_TEST
!define MAINBINARYSRCPATH "${PAYLOAD}\focuser-ui.exe"
!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\FocuserNativePrototype"

Var UpdateMode

!include "installer-hooks.nsi"

Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

Function .onInit
  ${IfNot} ${RunningX64}
    Abort
  ${EndIf}
  StrCpy $INSTDIR "$PROGRAMFILES64\Focuser Machine"
  IfFileExists "$INSTDIR\." 0 ready
    MessageBox MB_ICONSTOP "Quit and uninstall the previous Focuser Machine build before installing this prototype. Keep app data during uninstall."
    SetErrorLevel 1
    Abort
  ready:
FunctionEnd

Section "Native prototype"
  ; The shared verifier expects a directory to inspect. Create it before
  ; extracting any code, then verify it and its ancestors.
  CreateDirectory "$INSTDIR"
  !insertmacro NSIS_HOOK_PREINSTALL

  SetOutPath "$INSTDIR"
  File "${MAINBINARYSRCPATH}"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  IfErrors failed

  SetRegView 64
  WriteRegStr HKLM "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKLM "${UNINSTALL_KEY}" "DisplayName" "Focuser Machine (Native Prototype)"
  WriteRegStr HKLM "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKLM "${UNINSTALL_KEY}" "NoRepair" 1
  IfErrors failed

  File "${PAYLOAD}\focuser-native.exe"
  File "${PAYLOAD}\focuser-cli.exe"
  IfErrors failed
  !insertmacro NSIS_HOOK_POSTINSTALL
  Goto done
  failed:
    MessageBox MB_ICONSTOP "Prototype setup could not write its files or uninstall information. See the installer details."
    SetErrorLevel 1
    Abort
  done:
SectionEnd

Section "Uninstall"
  StrCpy $UpdateMode 0
  ; The shared retire helper checks that Focuser has quit before touching its
  ; startup task and native hosts. Uninstall always retains the user database.
  !insertmacro NSIS_HOOK_PREUNINSTALL
  SetOutPath "$WINDIR\System32"
  ClearErrors
  Delete "$INSTDIR\focuser-cli.exe"
  Delete "$INSTDIR\focuser-native.exe"
  IfErrors failed
  Delete "$INSTDIR\focuser-ui.exe"
  IfErrors failed
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKLM "${UNINSTALL_KEY}"
  Goto done
  failed:
    MessageBox MB_ICONSTOP "Could not remove all prototype files. Close Focuser and retry uninstall."
    SetErrorLevel 1
    Abort
  done:
SectionEnd
