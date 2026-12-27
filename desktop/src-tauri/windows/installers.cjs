// Generate both installer inputs next to their shared Windows Script Host source.
const fs = require('node:fs')
const path = require('node:path')

function prepareInstallers(dir) {
  fs.mkdirSync(dir, { recursive: true })
  fs.copyFileSync(path.join(__dirname, 'daemon.js'), path.join(dir, 'daemon.js'))
  fs.writeFileSync(path.join(dir, 'daemon.wxs'), wix)
  fs.writeFileSync(path.join(dir, 'hooks.nsh'), nsis)
}

const wix = `<?xml version="1.0" encoding="utf-8"?>
<Wix xmlns="http://schemas.microsoft.com/wix/2006/wi">
  <Fragment>
    <!-- The group reference links this fragment into Tauri's generated product. -->
    <ComponentGroup Id="OrbisDaemonLifecycle" />
    <Binary Id="OrbisControl" SourceFile="$(sys.SOURCEFILEDIR)daemon.js" />
    <CustomAction Id="StopOrbisDaemon" BinaryKey="OrbisControl" JScriptCall="msiStop"
                  Execute="immediate" Return="check" />
    <CustomAction Id="StartOrbisDaemon" BinaryKey="OrbisControl" JScriptCall="msiStart"
                  Execute="immediate" Return="check" />
    <InstallExecuteSequence>
      <!-- After CostFinalize resolves INSTALLDIR, before files-in-use validation.
           The incoming product owns restart across RemoveExistingProducts. -->
      <Custom Action="StopOrbisDaemon" Before="InstallValidate">Installed OR WIX_UPGRADE_DETECTED</Custom>
      <Custom Action="StartOrbisDaemon" After="InstallFinalize">OrbisRestart AND NOT (REMOVE~="ALL") AND NOT UPGRADINGPRODUCTCODE</Custom>
    </InstallExecuteSequence>
  </Fragment>
</Wix>
`

const nsis = `!define ORBIS_CONTROL "\${__FILEDIR__}\\daemon.js"
Var OrbisRestart

!macro OrbisControl verb
  InitPluginsDir
  File /oname=$PLUGINSDIR\\orbis-control.js "\${ORBIS_CONTROL}"
  ClearErrors
  ExecWait '"$SYSDIR\\cscript.exe" //B //NoLogo "$PLUGINSDIR\\orbis-control.js" \${verb} "$INSTDIR\\fw-daemon.exe"' $0
  \${If} \${Errors}
    Abort "Cannot run daemon control"
  \${EndIf}
  \${If} $0 != 0
  \${AndIf} $0 != 10
    Abort "Cannot \${verb} Orbis daemon"
  \${EndIf}
!macroend

!macro NSIS_HOOK_PREINSTALL
  !insertmacro OrbisControl stop
  ReadRegStr $OrbisRestart HKCU "Software\\Orbis\\Installer" "ResumeDir"
  DeleteRegValue HKCU "Software\\Orbis\\Installer" "ResumeDir"
  \${If} $0 == 10
    StrCpy $OrbisRestart "$INSTDIR"
  \${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  \${If} $OrbisRestart == "$INSTDIR"
    !insertmacro OrbisControl start
  \${EndIf}
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  !insertmacro OrbisControl stop
  \${If} $0 == 10
    WriteRegStr HKCU "Software\\Orbis\\Installer" "ResumeDir" "$INSTDIR"
  \${Else}
    DeleteRegValue HKCU "Software\\Orbis\\Installer" "ResumeDir"
  \${EndIf}
!macroend
`

module.exports = { prepareInstallers }
