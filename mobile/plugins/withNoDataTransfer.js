const { mkdir, writeFile } = require('node:fs/promises');
const { join } = require('node:path');
const { AndroidConfig, withAndroidManifest, withDangerousMod } = require('expo/config-plugins');

// android:allowBackup="false" stops cloud backup, but Android 12+ phones from some makers still
// copy app data to a new device unless data extraction rules exclude it. The cache holds threads,
// drafts and the outbox, so nothing leaves.
const RULES_NAME = 'orbis_data_extraction_rules';
const DOMAINS = ['root', 'file', 'database', 'sharedpref', 'external',
  'device_root', 'device_file', 'device_database', 'device_sharedpref'];
const section = name => `  <${name}>\n`
  + DOMAINS.map(domain => `    <exclude domain="${domain}" path="." />\n`).join('')
  + `  </${name}>\n`;
const RULES = '<?xml version="1.0" encoding="utf-8"?>\n<data-extraction-rules>\n'
  + section('cloud-backup') + section('device-transfer') + '</data-extraction-rules>\n';

function applyManifest(manifest) {
  AndroidConfig.Manifest.getMainApplicationOrThrow(manifest).$['android:dataExtractionRules'] = '@xml/' + RULES_NAME;
  return manifest;
}

async function writeRules(androidRoot) {
  const directory = join(androidRoot, 'app', 'src', 'main', 'res', 'xml');
  await mkdir(directory, { recursive: true });
  await writeFile(join(directory, RULES_NAME + '.xml'), RULES);
}

function withNoDataTransfer(config) {
  const withRules = withDangerousMod(config, ['android', async mod => {
    await writeRules(mod.modRequest.platformProjectRoot);
    return mod;
  }]);
  return withAndroidManifest(withRules, mod => {
    mod.modResults = applyManifest(mod.modResults);
    return mod;
  });
}

module.exports = withNoDataTransfer;
Object.assign(module.exports, { applyManifest, writeRules, DOMAINS, RULES_NAME });
