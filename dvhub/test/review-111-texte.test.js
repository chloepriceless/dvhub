// Review 1.1.1 (29.12.2026), Texte und Oberfläche: Vorlage ohne Beispieltarife, leeres Ladestrom-Feld,
// Verbindungshinweis mit dem eingestellten Hersteller, Update-Liste nennt weggelassene Punkte.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../../', import.meta.url));
const read = (f) => fs.readFileSync(path.join(root, f), 'utf8');

function changes(changelog, version) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-changes-'));
  try {
    const src = path.join(dir, 'CHANGELOG.md');
    const out = path.join(dir, 'changes.json');
    fs.writeFileSync(src, changelog);
    execFileSync(process.execPath, [path.join(root, 'scripts/release/lib/release-cli.mjs'), 'changes', '--changelog', src, '--version', version, '--out', out]);
    return JSON.parse(fs.readFileSync(out, 'utf8'));
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}
const punkte = (n) => `## [9.9.9]\n${Array.from({ length: n }, (_, i) => `- Punkt ${i + 1}`).join('\n')}\n`;

test('Update-Liste: passt alles, steht alles da; sonst nennt die letzte Zeile die Zahl der weiteren Punkte', () => {
  assert.equal(changes(punkte(30), '9.9.9').at(-1), 'Punkt 30');
  const lang = changes(punkte(45), '9.9.9');
  assert.equal(lang.length, 30);
  assert.equal(lang[28], 'Punkt 29');
  assert.equal(lang[29], '… und 16 weitere, siehe Änderungsliste');
});

test('CHANGELOG 1.1.1: der Rückweg auf 1.1.0 steht ungekürzt in „Bitte vor dem Update lesen“', () => {
  const log = read('CHANGELOG.md');
  const block = log.split('## [1.1.1]')[1].split('### Bitte vor dem Update lesen')[1].split('\n### ')[0];
  const anzahl = block.split('\n').filter((l) => l.startsWith('- ')).length;
  const oben = changes(log, '1.1.1').slice(0, anzahl);
  assert.ok(oben.some((t) => /1\.1\.0/.test(t) && /SMA/.test(t) && /FoxESS/.test(t) && /LG/.test(t)), oben.join('\n'));
  assert.deepEqual(oben.filter((t) => t.endsWith('…')), [], 'kein Punkt dieses Blocks wird gekürzt');
});

test('Vorlage für neue Anlagen bringt keine Beispieltarife mit', () => {
  const example = JSON.parse(read('dvhub/config.example.json'));
  assert.equal(example.userEnergyPricing, undefined);
});

test('Direkt schreiben: Ladestrom ist nicht vorbelegt, leer sendet nichts', async () => {
  const feld = /<input id="manualChargeValue"[^>]*>/.exec(read('dvhub/public/index.html'))[0];
  assert.doesNotMatch(feld, /\svalue=/);
  const app = read('dvhub/public/app.js');
  const fn = (name) => new RegExp(`(async )?function ${name}\\([\\s\\S]*?\\n}\\n`).exec(app)[0];
  const calls = [];
  const msgs = [];
  const run = new Function('document', 'apiFetch', 'setControlMsg', 'requestDashboardRefresh',
    `${fn('readRequiredNumberInput')}${fn('manualWriteCharge')}return manualWriteCharge();`);
  await run({ getElementById: () => ({ value: '' }) }, async (...a) => calls.push(a), (m) => msgs.push(m), async () => {});
  assert.deepEqual(calls, []);
  assert.match(msgs[0], /Bitte einen Wert eingeben/);
});

test('Einstellungen nennen beim Verbindungshinweis den eingestellten Hersteller', () => {
  const js = read('dvhub/public/settings.js');
  const block = /\/\/ Connection status banner[\s\S]*?Status konnte nicht geladen werden/.exec(js)[0];
  assert.match(block, /vendorName\(status\?\.setup\?\.plant\)/);
  assert.doesNotMatch(block, /Victron-System|\|\| 'Victron'/);
});
