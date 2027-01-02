// Solcast nennt die Kennung der Dachfläche „Resource ID“. Sie hat vier Vierergruppen und ist keine UUID: Die Oberfläche
// muss sie annehmen und so heißen lassen wie bei Solcast. Der Schlüssel in der Konfiguration bleibt „siteId“.

import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import vm from 'node:vm';

const read = (p) => fs.readFileSync(new URL(p, import.meta.url), 'utf8');
const js = read('../public/integrations.js');
const from = js.indexOf('  async function saveProviderTab(');
const body = js.slice(from, js.indexOf('\n  }\n', from) + 4);

// Liefert, ob gespeichert wurde, und den Text im Banner.
async function save(siteId) {
  const banner = { textContent: '', hidden: true };
  let sent = false;
  const sandbox = {
    document: { getElementById: () => banner },
    apiFetch: async () => { sent = true; return { ok: true, status: 200 }; },
    safeJson: async () => ({ ok: true }),
    showDrawerToast: () => {},
    loadForecastTabs: async () => {},
  };
  vm.runInNewContext(`${body}\nthis.run = saveProviderTab;`, sandbox);
  await sandbox.run('solcast', { disabled: false, textContent: '' }, () => ({ apiKey: '***', siteId }), '/x');
  return { sent, text: banner.textContent };
}

test('Eine Resource ID von Solcast wird gespeichert, eine UUID weiterhin auch', async () => {
  for (const id of ['cbf6-a872-1cb2-566f', 'CBF6-A872-1CB2-566F', '12345678-abcd-1234-abcd-1234567890ab']) {
    assert.equal((await save(id)).sent, true, id);
  }
});

test('Was nicht nach einer Resource ID aussieht, wird mit Hinweis abgelehnt', async () => {
  for (const id of ['abc', 'cbf6-a872-1cb2', 'cbf6-a872-1cb2-566f/x', '../x', 'zzzz-a872-1cb2-566f']) {
    const r = await save(id);
    assert.equal(r.sent, false, id);
    assert.match(r.text, /Resource ID/, id);
  }
});

test('Überall heißt die Solcast-Kennung „Resource ID“', () => {
  const html = read('../public/integrations.html');
  const field = html.slice(html.lastIndexOf('<label', html.indexOf('id="fc-solcast-siteid"')), html.indexOf('id="fc-solcast-banner"'));
  assert.match(field, />Resource ID</);
  assert.doesNotMatch(field, /Site-ID|UUID|00000000/);
  for (const file of ['../config-model.js', '../../crates/dvhub-api/data/config-definition.json', '../services/forecast/pv-provider-setup.js',
    '../../crates/dvhub-forecast/src/pv_provider_setup.rs']) {
    const lines = read(file).split('\n').filter((l) => /solcast/i.test(l) && /Site-ID/.test(l));
    assert.deepEqual(lines, [], file);
  }
  assert.match(read('../config-model.js'), /label: 'Solcast Resource ID'/);
});
