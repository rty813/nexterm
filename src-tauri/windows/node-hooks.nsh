; NSIS installer hooks (src-tauri/tauri.bundle.json): the remote node programs installed next to
; nexterm.exe as sidecars get their own Start menu entry, and a running node GUI is closed first
; so its exe can be replaced on upgrade.

!macro NSIS_HOOK_PREINSTALL
  nsExec::Exec 'taskkill /IM nexterm-node-gui.exe /F'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTINSTALL
  CreateShortcut "$SMPROGRAMS\Nexterm Node.lnk" "$INSTDIR\nexterm-node-gui.exe"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  nsExec::Exec 'taskkill /IM nexterm-node-gui.exe /F'
  Pop $0
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete "$SMPROGRAMS\Nexterm Node.lnk"
!macroend
