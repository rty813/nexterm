; NSIS installer hooks (src-tauri/tauri.bundle.json): the remote node programs installed next to
; nexterm.exe as sidecars get their own Start menu entry, and running node programs from this
; folder (GUI and command line) are stopped first so their exes can be replaced.
; node-msi.wxs does the same for the MSI.
;
; An in-app update has already stopped them and the new nexterm.exe starts them again
; (src/node_upgrade.rs); for a manual install this only frees the files.

!macro NEXTERM_STOP_NODES
  ; Only copies started from $INSTDIR: a node program elsewhere is not ours to stop.
  ; taskkill is the fallback when PowerShell is unavailable.
  nsExec::Exec `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "$$d = '$INSTDIR\'.ToLower(); Get-Process nexterm-node,nexterm-node-gui -ErrorAction SilentlyContinue | Where-Object { $$_.Path -and $$_.Path.ToLower().StartsWith($$d) } | Stop-Process -Force -ErrorAction SilentlyContinue"`
  Pop $0
  ${If} $0 != 0
    nsExec::Exec 'taskkill /IM nexterm-node-gui.exe /F'
    Pop $0
  ${EndIf}
  Sleep 300
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro NEXTERM_STOP_NODES
!macroend

!macro NSIS_HOOK_POSTINSTALL
  CreateShortcut "$SMPROGRAMS\Nexterm Node.lnk" "$INSTDIR\nexterm-node-gui.exe"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro NEXTERM_STOP_NODES
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$SMPROGRAMS\Nexterm Node.lnk"
!macroend
