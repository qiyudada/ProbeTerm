; Keep the NSIS uninstaller's built-in "Delete app data" choice consistent with
; ProbeTerm's storage layout. Tauri already removes `%LOCALAPPDATA%\com.saikia.probex`
; (the old WebView identifier directory); ProbeTerm itself keeps profiles,
; captures, logs and the pinned WebView profile under `%LOCALAPPDATA%\probeX`.
!macro NSIS_HOOK_POSTUNINSTALL
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    RMDir /r "$LOCALAPPDATA\probeX"
  ${EndIf}
!macroend
