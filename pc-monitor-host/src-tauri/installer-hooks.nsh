; The adb server SideDeck starts keeps running after the app closes and holds
; adb\adb.exe open, so Windows refuses to replace or delete it. Close the app
; first (otherwise it would start adb again), then stop the server and wait
; for the file to be free.
!macro ReleaseAdb
  !insertmacro CheckIfAppIsRunning "${MAINBINARYNAME}.exe" "${PRODUCTNAME}"
  ${If} ${FileExists} "$INSTDIR\adb\adb.exe"
    nsExec::Exec /TIMEOUT=8000 '"$INSTDIR\adb\adb.exe" kill-server'
    Pop $0
    ${For} $1 1 20
      ClearErrors
      FileOpen $0 "$INSTDIR\adb\adb.exe" a
      ${IfNot} ${Errors}
        FileClose $0
        ${ExitFor}
      ${EndIf}
      Sleep 250
    ${Next}
    ClearErrors
  ${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro ReleaseAdb
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro ReleaseAdb
!macroend
