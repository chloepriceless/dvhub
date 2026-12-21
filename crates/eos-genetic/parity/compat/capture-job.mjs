// Echte DVhub-Aufträge mitschneiden: DVhubs Module sprechen mit DVhubs eigener
// Node-Fassade für den Fernbetrieb (createEosRemoteFacade); ein Schein-fetch
// fängt den Auftrag ab (POST /v1/jobs, gzip) und antwortet mit einem leeren
// Ergebnis. Lizenznachweis ist ein Platzhalter und wird nicht gespeichert.
//
//   node parity/compat/capture-job.mjs [ausgabeordner]
//
// Ergebnis: parity/fixtures/dvhub-job-<variante>.json (battery, ev, appliance).
// Diese Aufträge sind im Format, das der Rechendienst bekommt (nur die
// REMOTE_FORWARD_PATHS als config, Prognosen gefenstert). Die native Fassade
// sammelt dieselben Daten, behält aber ALLE Konfigurationspfade.

import assert from 'node:assert/strict';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { loadDvhub, captureRemoteJob, writeJson, log, VARIANTS } from './lib.mjs';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const OUT = process.argv[2] || path.join(HERE, '..', 'fixtures');

const dv = await loadDvhub();

let failed = false;
for (const variant of VARIANTS) {
  try {
    const { job, jobs, drive: r } = await captureRemoteJob(dv, variant);
    assert.equal(r.sync.ok, true, `Abgleich: ${JSON.stringify(r.sync.errors)}`);
    assert.equal(jobs, 1, `genau ein Auftrag (${jobs}); Lauf: ${JSON.stringify(r.run)}`);
    const providers = Object.keys(job.predictions);
    assert.ok(providers.includes('PVForecastImport') && providers.includes('ElecPriceImport'), `Prognosen: ${providers}`);
    if (variant === 'ev') assert.ok(job.config['devices/electric_vehicles']?.ev11, 'Auto angemeldet');
    if (variant === 'appliance') {
      assert.equal(job.config['devices/max_home_appliances'], 1, 'Gerät angemeldet');
      assert.ok(job.measurements.length >= 1, 'Zähler des Geräts als Messwert');
    }
    const out = {
      _capture: {
        variant, capturedAt: new Date().toISOString(), dvhubVersion: dv.version,
        source: 'createEosRemoteFacade → POST /v1/jobs (Lizenz entfernt)',
      },
      ...job,
    };
    const file = path.join(OUT, `dvhub-job-${variant}.json`);
    writeJson(file, out);
    const rows = Object.fromEntries(providers.map((p) => [p, Object.keys(job.predictions[p].data).length]));
    log(`${variant}: ${Object.keys(job.config).length} Pfade, Prognosen ${JSON.stringify(rows)}, ${job.measurements.length} Messwerte, optimize ${JSON.stringify(job.optimize).slice(0, 80)} → ${file}`);
  } catch (e) {
    failed = true;
    console.error(`${variant}:`, e);
  }
}
process.exit(failed ? 1 : 0);
