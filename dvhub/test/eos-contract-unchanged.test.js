// test/eos-contract-unchanged.test.js -- Für alle heutigen EOS-Fassungen bleiben
// Anfragen (Reihenfolge, Pfad, Inhalt) und Planauswertung gleich. Die Vorlage
// stammt aus dem Code von dc4bc4b1, ohne die OHMRAKEL42-Übersetzung. Neu erzeugen
// nur, wenn sich der Vertrag mit diesen Fassungen absichtlich ändert.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import { gunzipSync } from 'node:zlib';
import { recordEosContract, recordSyncButton, EOS_VARIANTS, DVHUB_CONFIGS } from './helpers/eos-contract-recorder.js';

const baseline = JSON.parse(gunzipSync(fs.readFileSync(new URL('./fixtures/eos-contract-baseline.json.gz', import.meta.url))));

test('EOS-Vertrag: Anfragen und Planauswertung wie vor der OHMRAKEL42-Übersetzung', async () => {
  const now = await recordEosContract(new URL('../', import.meta.url));
  assert.deepEqual(Object.keys(baseline).sort(), Object.keys(EOS_VARIANTS).sort());
  for (const variant of Object.keys(EOS_VARIANTS)) {
    assert.deepEqual(now[variant].caps, baseline[variant].caps, `${variant}: Erkennung`);
    assert.equal(Object.keys(now[variant].runs).length, Object.keys(DVHUB_CONFIGS).length * 2);
    for (const [name, run] of Object.entries(now[variant].runs)) {
      const before = baseline[variant].runs[name];
      assert.deepEqual(run.requests.map((r) => `${r.method} ${r.url}`), before.requests.map((r) => `${r.method} ${r.url}`), `${variant}/${name}: Pfade`);
      assert.deepEqual(run.requests, before.requests, `${variant}/${name}: Inhalte`);
      assert.deepEqual(run.requests.filter((r) => /\/v1\/profile\/|grid_connection|\/optimization\/(interval_sec|horizon_hours|tail_horizon_hours|penalties|search|terminal_value|measurement_max_age)/.test(r.url)), [], `${variant}/${name}: kein OHM-Pfad`);
      assert.deepEqual(run.results, before.results, `${variant}/${name}: Auswertung`);
      assert.deepEqual(run.logs, before.logs, `${variant}/${name}: Protokoll`);
    }
  }
});

test('EOS-Vertrag: die Vorlage prüft wirklich etwas', () => {
  // Auto angesteckt bzw. Vorplanung mit Ladestart, dazu Ladestand im Lauf.
  const body = (r, url) => JSON.parse(r.requests.filter((q) => q.url === url).at(-1).body);
  const plugged = baseline.prod.runs.eigenerTaktMitAuto;
  assert.equal(body(plugged, '/v1/config/devices/electric_vehicles').ev11.charge_start_datetime, null);
  assert.equal(body(plugged, '/v1/optimize').soc.ev11, 40);
  const preplan = baseline.prod.runs.autoVorplanung;
  assert.ok(body(preplan, '/v1/config/devices/electric_vehicles').ev11.charge_start_datetime, 'PROD plant mit Ladestart vor');
  assert.equal(body(baseline.vanillaRc3.runs.autoVorplanung, '/v1/config/devices/max_electric_vehicles'), 1, 'rc3 meldet wie bisher an');
  const run = baseline.prod.runs.spotNetzladen;
  const urls = run.requests.map((r) => r.url);
  for (const url of ['/v1/config/optimization/algorithm', '/v1/config/optimization/genetic/interval_sec', '/v1/config/optimization/genetic/horizon_hours', '/v1/config/devices/inverters', '/v1/optimize']) {
    assert.ok(urls.includes(url), url);
  }
  assert.equal(run.results.run.ok, true);
  assert.deepEqual(run.results.setpoints.map((s) => s.planAction).filter((a, i, l) => l.indexOf(a) === i).sort(),
    ['eos_grid_charge', 'eos_grid_export', 'eos_grid_hold', 'eos_pv_export']);
});

// Bewusste Abweichung: Ist die Fassung noch unbekannt, liest der Knopf sie vor
// dem Schreiben (GET /v1/config, /v1/health), denn es könnte OHMRAKEL42 sein.
// Geschrieben wird bei jeder heutigen Fassung genau dasselbe wie in dc4bc4b1.
test('Abgleich-Knopf, heutiges EOS, lesbar: dieselben Schreibzugriffe wie in dc4bc4b1, bekannt oder noch unbekannt', async () => {
  const before = JSON.parse(fs.readFileSync(new URL('./fixtures/eos-sync-button-baseline.json', import.meta.url), 'utf8'));
  const root = new URL('../', import.meta.url);
  const unknown = await recordSyncButton(root);
  const known = await recordSyncButton(root, { known: true });
  assert.equal(Object.keys(before).length, Object.keys(EOS_VARIANTS).length * 2);
  for (const [name, old] of Object.entries(before)) {
    assert.ok(old.requests.length >= 7 && old.requests.every((r) => r.method === 'PUT'), `${name}: Vorlage enthält nur die Schreibzugriffe`);
    assert.equal(unknown[name].status, old.status, name);
    assert.deepEqual(unknown[name].requests.filter((r) => r.method === 'PUT'), old.requests, `${name}: unbekannt`);
    assert.deepEqual(unknown[name].requests.filter((r) => r.method !== 'PUT').map((r) => `${r.method} ${r.url}`), ['GET /v1/config', 'GET /v1/health'], `${name}: nur lesend dazu`);
    assert.deepEqual(unknown[name].requests.slice(0, 2).map((r) => r.method), ['GET', 'GET'], `${name}: erst lesen, dann schreiben`);
    assert.deepEqual(known[name], old, `${name}: erkannt, keine einzige Anfrage mehr`);
  }
});
