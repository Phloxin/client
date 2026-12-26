; Custom NSIS uninstall hooks for Pylon native installers.
;
; Replaces electron-builder's default handleUninstallResult checks so a silent
; update whose old uninstaller fails (for example, a file in the old install is
; held open) never blocks on a modal error dialog, and relaunches the intact
; old Pylon when --force-run was requested ("Restart & Install").

!macro customUnInstallCheck
  ${if} ${Errors}
    DetailPrint `Uninstall was not successful. Not able to launch uninstaller!`
  ${elseif} $R0 != 0
    DetailPrint `Uninstall was not successful. Uninstaller error code: $R0.`
    ${ifNot} ${Silent}
      MessageBox MB_OK|MB_ICONEXCLAMATION "$(uninstallFailed): $R0"
      SetErrorLevel 2
      Quit
    ${else}
      ${if} ${isForceRun}
        ${if} ${FileExists} "$appExe"
          ${StdUtils.ExecShellAsUser} $0 "$appExe" "open" ""
        ${endif}
      ${endif}
      SetErrorLevel 2
      Quit
    ${endif}
  ${endif}
!macroend

!macro customUnInstallCheckCurrentUser
  ; Runs only during an all-users install after the existing all-users version
  ; has already been removed. Quitting here would leave no Pylon installed, so
  ; log any failure and continue installing the new version.
  ${if} ${Errors}
    DetailPrint `Current-user uninstall could not be launched; continuing all-users install.`
  ${elseif} $R0 != 0
    DetailPrint `Current-user uninstall exited with code $R0; continuing all-users install.`
  ${endif}
!macroend
