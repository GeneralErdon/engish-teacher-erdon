; The all-in-one NSIS installer's hooks (tauri.local.conf.json: bundle.windows.nsis.installerHooks).

; voice-tutor 0.2 shipped the api with its own CPython in backend\python (276 MiB). An install over
; it leaves that folder behind, and nothing reads it now: the api is backend\vt-api.exe. (An MSI
; major upgrade removes 0.2's files by itself.)
!macro NSIS_HOOK_POSTINSTALL
  RMDir /r "$INSTDIR\backend\python"
!macroend
