// Keep dev, cargo test and non-Windows bundles independent of Windows release artifacts.
const { createRequire } = require('node:module')
const { resolve } = require('node:path')
const fs = require('node:fs')
const { prepareInstallers } = require('../desktop/src-tauri/windows/installers.cjs')

function bundleArgs(args, platform = process.platform) {
  const command = args.findIndex(arg => arg === '--' || !arg.startsWith('-'))
  const end = args.indexOf('--')
  if (platform !== 'win32' || !['build', 'bundle'].includes(args[command]) ||
      args.slice(command + 1, end < 0 ? undefined : end).includes('--no-bundle')) {
    return args
  }
  const resources = {}
  for (const name of ['fw-daemon.exe', 'fleet-watch.exe', 'fw-hook-shim.exe', 'fw-mcp.exe']) {
    const source = resolve(__dirname, '../rust/target/release', name)
    const file = fs.statSync(source)
    if (!file.isFile() || !file.size) throw new Error('Invalid Windows release binary ' + source)
    resources[source] = name
  }
  return [...args.slice(0, command + 1), '--config', JSON.stringify({ bundle: { resources } }), ...args.slice(command + 1)]
}

if (require.main === module) {
  const cli = createRequire(resolve(__dirname, '../desktop/package.json'))('@tauri-apps/cli')
  const args = process.argv.slice(2)
  const configured = bundleArgs(args)
  if (configured !== args) prepareInstallers(resolve(__dirname, '../desktop/src-tauri/target/installer'))
  cli.run(configured, 'npm run tauri').catch(error => {
    console.error(error.message)
    process.exitCode = 1
  })
}

module.exports = { bundleArgs }
