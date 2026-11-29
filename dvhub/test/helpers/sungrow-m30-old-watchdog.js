// M30: ALTE Watchdog-Stände (Skript + Entscheidung) unverändert aus git, gegen den heutigen Regler. Die Dateien liegen
// byte-gleich unter test/fixtures/sungrow-watchdog/<Stand>/; die Prüfsummen stellen sicher, dass das so bleibt. Ihre
// übrigen Importe (Konfiguration, Modbus, Register) zeigen auf den aktuellen Stand.
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const DVHUB = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const SCRIPT = 'scripts/sungrow-forced-watchdog.mjs';
const SAFEOFF = 'services/inverter/sungrow-forced-safeoff.js';
const SHA256 = {
  '6bdbc5c5': {
    [SCRIPT]: '75e8cab4da168dc22cfcb63e282daab55f23dd796791f37f8ed949339be1b83f',
    [SAFEOFF]: '2165fcdd56c25c7ff06a8f445aa2acce756dbf4d1b6ebb1c0d454259bd8ee9f3',
  },
  'v1.0.11': {
    [SCRIPT]: '200ed04dc9a485da47e44a19e8fca014076bb8c7c4bddeba18c429a65f19f9b1',
    [SAFEOFF]: '5c3f65cc3d68694e42ccbb89f4775b1edf575667189b83b0f8d335d6ca724a56',
  },
};
const CURRENT = ['config-model.js', 'transport-modbus.js', 'services/mono-clock.js', 'services/inverter/sungrow.js'];

/** Stand `rev` (6bdbc5c5 | v1.0.11) aufbauen. root = scriptRoot für box.watchdog(). */
export function oldWatchdog(rev) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-m30-alt-'));
  const put = (rel, data) => { fs.mkdirSync(path.dirname(path.join(root, rel)), { recursive: true }); fs.writeFileSync(path.join(root, rel), data); };
  put('package.json', '{"type":"module"}');
  for (const [rel, sha] of Object.entries(SHA256[rev])) {
    const data = fs.readFileSync(path.join(DVHUB, 'test', 'fixtures', 'sungrow-watchdog', rev, rel));
    assert.equal(crypto.createHash('sha256').update(data).digest('hex'), sha, `${rev}/${rel} ist nicht mehr der unveränderte alte Stand`);
    put(rel, data);
  }
  for (const rel of CURRENT) put(rel, `export * from ${JSON.stringify(pathToFileURL(path.join(DVHUB, rel)).href)};\n`);
  return { root, safeoff: () => import(pathToFileURL(path.join(root, SAFEOFF)).href), remove: () => fs.rmSync(root, { recursive: true, force: true }) };
}
