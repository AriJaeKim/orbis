import assert from 'node:assert/strict';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

const plugin = require('../plugins/withNoDataTransfer');

test('app.json turns Android backup off and applies the data transfer rules', async () => {
  const { expo } = JSON.parse(await readFile('app.json', 'utf8'));
  assert.equal(expo.android.allowBackup, false);
  assert.deepEqual(expo.plugins.slice(0, 2),
    [['expo-secure-store', { configureAndroidBackup: false }], './plugins/withNoDataTransfer']);
});

test('the manifest points at rules that exclude every domain from backup and device transfer', async t => {
  const manifest = plugin.applyManifest({ manifest: { application: [{ $: { 'android:name': '.MainApplication' } }] } });
  assert.equal(manifest.manifest.application[0].$['android:dataExtractionRules'], '@xml/' + plugin.RULES_NAME);
  const root = await mkdtemp(join(tmpdir(), 'orbis-rules-'));
  t.after(() => rm(root, { recursive: true, force: true }));
  await plugin.writeRules(root);
  const xml = await readFile(join(root, 'app', 'src', 'main', 'res', 'xml', plugin.RULES_NAME + '.xml'), 'utf8');
  for (const name of ['cloud-backup', 'device-transfer']) {
    const section = xml.slice(xml.indexOf('<' + name + '>'), xml.indexOf('</' + name + '>'));
    assert.deepEqual([...section.matchAll(/<exclude domain="([a-z_]+)" path="\." \/>/g)].map(match => match[1]),
      plugin.DOMAINS);
  }
  assert.equal(plugin.DOMAINS.length, 9);
  assert.ok(!xml.includes('<include'));
});
