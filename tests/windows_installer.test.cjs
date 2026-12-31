const { spawnSync } = require('node:child_process')
const test = require('node:test')
const assert = require('node:assert/strict')
const fs = require('node:fs')
const vm = require('node:vm')
const path = require('node:path')
const { bundleArgs } = require('../tools/tauri.cjs')
const config = require('../desktop/src-tauri/tauri.conf.json')
const root = path.resolve(__dirname, '../desktop/src-tauri')
const windows = config.bundle.windows

test('release build maps Rust executables beside desktop and keeps Cargo arguments', t => {
  const args = ['build', '--bundles', 'msi,nsis', '--', '--locked']
  assert.deepEqual(bundleArgs(args, 'linux'), args)
  assert.deepEqual(bundleArgs(['dev'], 'win32'), ['dev'])
  const fake = t.mock.method(fs, 'statSync', () => ({ isFile: () => true, size: 1 }))
  const result = bundleArgs(args, 'win32')
  assert.deepEqual(result.slice(3), args.slice(1))
  assert.equal(result[1], '--config')
  const files = JSON.parse(result[2]).bundle.resources
  const names = ['fw-daemon.exe', 'fleet-watch.exe', 'fw-hook-shim.exe', 'fw-mcp.exe']
  assert.deepEqual(Object.values(files), names)
  for (const name of names) assert.equal(files[path.resolve(root, '../../rust/target/release', name)], name)
  fake.mock.mockImplementation(() => ({ isFile: () => true, size: 0 }))
  assert.throws(() => bundleArgs(args, 'win32'), /Invalid Windows/)
})

test('WiX and NSIS stop before replacement and preserve user data on uninstall', t => {
  const dir = fs.mkdtempSync(path.join(require('node:os').tmpdir(), 'orbis-'))
  t.after(() => fs.rmSync(dir, { recursive: true }))
  const { prepareInstallers } = require('../desktop/src-tauri/windows/installers.cjs')
  prepareInstallers(path.join(dir, 'target/installer'))
  const read = file => fs.readFileSync(path.join(dir, file), 'utf8')
  const wix = read(windows.wix.fragmentPaths[0])
  const nsis = read(windows.nsis.installerHooks)
  assert.ok(wix.includes('ComponentGroup Id="' + windows.wix.componentGroupRefs[0] + '"'))
  assert.match(wix, /StopOrbisDaemon" Before="InstallValidate"/)
  assert.match(wix, /After="InstallFinalize">OrbisRestart AND NOT \(REMOVE~="ALL"\)/)
  assert.match(nsis, /NSIS_HOOK_PREINSTALL\s+!insertmacro OrbisControl stop/)
  assert.match(nsis, /NSIS_HOOK_POSTINSTALL\s+\$\{If\} \$OrbisRestart == "\$INSTDIR"\s+!insertmacro OrbisControl start/)
  assert.match(nsis, /NSIS_HOOK_PREUNINSTALL\s+!insertmacro OrbisControl stop/)
  assert.match(nsis, /NSIS_HOOK_PREUNINSTALL[\s\S]*\$\{If\} \$0 == 10\s+WriteRegStr HKCU "Software\\Orbis\\Installer" "ResumeDir" "\$INSTDIR"/)
  assert.match(nsis, /\$\{Else\}\s+DeleteRegValue HKCU "Software\\Orbis\\Installer" "ResumeDir"/)
  assert.doesNotMatch(nsis, /\$UpdateMode == 1/)
  assert.doesNotMatch(wix + nsis + read('target/installer/daemon.js'), /\.fleet-watch|RemoveFolder|RemoveFile|RMDir/i)
})

test('upgrade resumes only an active local daemon, and aborts on stop failure', () => {
  const exe = 'C:\\Program Files\\Orbis\\fw-daemon.exe'
  const calls = []
  const context = vm.createContext({})
  vm.runInContext(fs.readFileSync(path.join(root, 'windows/daemon.js'), 'utf8'), context)
  let active = false
  context.running = file => active && file === exe
  context.control = (file, action) => { calls.push([file, action]); active = action === 'start' }
  assert.equal(context.stopRunning(exe), false)
  active = true
  assert.equal(context.stopRunning('D:\\other\\fw-daemon.exe'), false)
  assert.equal(context.stopRunning(exe), true)
  context.Session = { Property: () => 'C:\\Program Files\\Orbis\\' }
  context.msiStart()
  assert.deepEqual(calls, [[exe, 'stop'], [exe, 'start']])
  context.control = () => { throw Error('failed') }
  assert.throws(() => context.stopRunning(exe), /failed/)
})

test('global flags preserve build and bundle resource injection', t => {
  t.mock.method(fs, 'statSync', () => ({ isFile: () => true, size: 1 }))
  for (const cmd of ['build', 'bundle']) {
    const args = ['--verbose', cmd, '--', '--no-bundle']
    const result = bundleArgs(args, 'win32')
    assert.deepEqual(result.slice(0, 3), ['--verbose', cmd, '--config'])
    assert.deepEqual(result.slice(4), args.slice(2))
  }
  for (const args of [['-v', 'build', '--no-bundle'], ['dev', '--', 'build'], ['--', 'bundle']]) {
    assert.equal(bundleArgs(args, 'win32'), args)
  }
})

test('cscript reports daemon control errors to NSIS', { skip: process.platform !== 'win32' }, () => {
  const result = spawnSync('cscript.exe', ['//B', '//NoLogo', path.join(root, 'windows/daemon.js'),
    'start', 'C:\\invalid%path\\fw-daemon.exe'], { timeout: 10000 })
  assert.ifError(result.error)
  assert.equal(result.status, 1)
})

test('MSI waits for a local daemon even with a repeated separator', () => {
  let active = true
  const context = vm.createContext({
    GetObject: () => ({
      ExecQuery: () => ({}),
      ExecNotificationQuery: () => ({ NextEvent(ms) {
        assert.equal(ms, 250)
        active = false
        throw { number: 0x80043001 | 0 }
      } })
    }),
    Enumerator: function () {
      this.atEnd = () => !active
      this.item = () => ({ ExecutablePath: 'C:\\Orbis\\fw-daemon.exe' })
      this.moveNext = () => assert.fail('expected matching daemon')
    }
  })
  vm.runInContext(fs.readFileSync(path.join(root, 'windows/daemon.js'), 'utf8'), context)
  context.control = () => {}
  assert.equal(context.stopRunning('c:\\orbis\\\\fw-daemon.exe'), true)
  assert.equal(active, false)
})
