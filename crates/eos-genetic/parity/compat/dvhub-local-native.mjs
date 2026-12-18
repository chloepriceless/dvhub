// Kompatibilität mit echtem DVhub: DVhubs EOS-Module (Abgleich, Prognose-Bridge,
// Lauf-Anstoß, Adapter, Monitor, Fähigkeitserkennung) sprechen mit der Rust-Fassade
// `dvhub-optimize serve`, als wäre sie ein lokales EOS (optimizer.eosProxy.mode = local).
//
// Je Variante (battery, ev, appliance):
//   1. Referenz: derselbe DVhub-Ablauf gegen ein echtes Akkudoktor-EOS v0.4.0rc3
//      (COMPAT_EOS_URL). Dessen optimize/plan/solution werden das feste Ergebnis
//      des Kindprozesses (DVHUB_OPTIMIZE_FAKE_RESULT) — so ist der Erfolgsweg der
//      Fassade prüfbar, bevor run_job rechnet.
//   2. Nativ: derselbe Ablauf gegen die Rust-Fassade. Geprüft: Abgleich ok, Lauf ok,
//      DVhub leitet aus Plan/Lösung einen Fahrplan ab (wie e2e dvhub-client.mjs) und
//      zwar denselben wie aus dem echten EOS; Fähigkeiten und Messschlüssel wie beim
//      echten EOS; der Auftrag an den Kindprozess trägt alle Pfade; zweiter Lauf mit
//      Warmstart.
//   3. Ohne Prüf-Hilfe (echtes run_job): Lauf liefert einen Plan, aus dem DVhub einen
//      Fahrplan macht (oder scheitert sauber mit HTTP 503).
//
//   parity/compat/run-compat.sh      (Docker: EOS-Container + Node-Container)
//
// Umgebung: COMPAT_EOS_URL (Pflicht), DVHUB_OPTIMIZE_BIN, DVHUB_DIR, COMPAT_OUT,
// COMPAT_VARIANTS (Komma-Liste), COMPAT_SAVE_NATIVE_JOBS=<ordner> (Aufträge des
// Kindprozesses als dvhub-job-native-<variante>.json ablegen).

import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { spawn } from 'node:child_process';
import { loadDvhub, makeCfg, makeCtx, driveDvhub, derivedSchedule, captureRemoteJob, writeJson, log, VARIANTS } from './lib.mjs';

const EOS_URL = process.env.COMPAT_EOS_URL;
const BIN = process.env.DVHUB_OPTIMIZE_BIN || path.join(os.homedir(), 'Projects', 'dvhub-rs', 'target-eos-fac', 'release', 'dvhub-optimize');
const OUT = process.env.COMPAT_OUT || fs.mkdtempSync(path.join(os.tmpdir(), 'dvhub-compat-'));
const ONLY = (process.env.COMPAT_VARIANTS || VARIANTS.join(',')).split(',').map((s) => s.trim()).filter(Boolean);
const SAVE_JOBS = process.env.COMPAT_SAVE_NATIVE_JOBS || '';
if (!EOS_URL) {
  console.error('COMPAT_EOS_URL fehlt (Referenz-EOS v0.4.0rc3, siehe run-compat.sh)');
  process.exit(2);
}

const dv = await loadDvhub();
const getJson = async (base, p) => {
  const r = await fetch(new URL(p, base));
  const text = await r.text();
  return { status: r.status, json: text ? JSON.parse(text) : null };
};

/** Rust-Fassade starten; liefert url + stop(). */
async function startNative({ env = {}, stateDir }) {
  const child = spawn(BIN, ['serve', '--listen', '127.0.0.1:0', '--state-dir', stateDir], {
    env: { ...process.env, ...env }, stdio: ['ignore', 'pipe', 'inherit'],
  });
  const line = await new Promise((resolve, reject) => {
    const rl = readline.createInterface({ input: child.stdout });
    rl.once('line', (l) => { rl.close(); resolve(l); });
    child.once('exit', (c) => reject(new Error(`dvhub-optimize serve beendet (${c})`)));
  });
  const info = JSON.parse(line);
  assert.equal(info.event, 'listening');
  return {
    url: info.url, pid: info.pid,
    stop: () => new Promise((r) => { child.once('exit', r); child.kill('SIGTERM'); }),
  };
}

// evSocValue (E, #1532): DVhub erkennt es an `soc_value_steps` in den Akku-/E-Auto-Vorlagen (P4/R3).
const CAP_KEYS = ['flavor', 'supported', 'inverterEfficiencyCurve', 'inverterConfigured', 'gridImportLimit',
  'timezoneOverride', 'selfConsumptionInterpolator', 'evChargeStart', 'evSocValue', 'fitnessCacheLimit'];
// Bewusst anders: kein notify_url (die Fassade antwortet erst mit dem fertigen Plan).
const CAP_INFO = ['solutionNotify', 'startOnBoundary'];

async function capsOf(base) {
  const cfg = await getJson(base, '/v1/config');
  const health = await getJson(base, '/v1/health');
  return dv.detectEosCapabilities(cfg.json, health.json || {});
}

const deviceKeys = (keys) => (keys || []).filter((k) => /-soc-factor$|\.cycles_completed$/.test(k)).sort();
// Was DVhub aus Plan/Lösung macht, ohne Zeitpunkt des Abrufs.
const schedShape = (sched) => (sched || []).map((s) => JSON.stringify(Object.fromEntries(Object.entries(s).sort())));

const summary = [];
let failed = false;

for (const variant of ONLY) {
  const res = { variant };
  summary.push(res);
  const dir = path.join(OUT, variant);
  fs.mkdirSync(dir, { recursive: true });
  let native = null;
  try {
    // ---------------------------------------------------------------- 1. Referenz
    const refCfg = makeCfg(variant, { mode: 'local', url: EOS_URL });
    const refCtx = makeCtx(variant, refCfg);
    const t0 = Date.now();
    const ref = await driveDvhub(dv, refCtx, { reason: `ref-${variant}` });
    assert.equal(ref.sync.ok, true, `Referenz-Abgleich: ${JSON.stringify(ref.sync.errors)}`);
    assert.equal(ref.run.ok, true, `Referenz-Lauf: ${JSON.stringify(ref.run)}`);
    res.refRunS = Math.round((Date.now() - t0) / 100) / 10;
    const refOut = {
      optimize: refCtx.lastOptimize ?? null,
      plan: (await getJson(EOS_URL, '/v1/energy-management/plan')).json,
      solution: (await getJson(EOS_URL, '/v1/energy-management/optimization/solution')).json,
    };
    const refDerived = await derivedSchedule(ref.adapter, ref.monitor);
    assert.ok(refDerived.sched?.length > 0, 'Referenz: Fahrplan-Slots');
    const refCaps = await capsOf(EOS_URL);
    const refKeys = (await getJson(EOS_URL, '/v1/measurement/keys')).json;
    const refHealth = (await getJson(EOS_URL, '/v1/health')).json;
    assert.ok(refOut.optimize && Array.isArray(refOut.optimize.start_solution), 'Referenz: optimize-Antwort mit start_solution');
    const fake = {
      optimize: refOut.optimize,
      plan: refOut.plan, solution: refOut.solution, runMs: Math.round(res.refRunS * 1000),
      diagnostics: { source: 'akkudoktor-eos', health: refHealth },
    };
    const fakeFile = path.join(dir, 'fake-result.json');
    writeJson(fakeFile, fake);
    log(`${variant}: Referenz-EOS ${res.refRunS} s, ${refDerived.sched.length} Slots, ${refDerived.setpoints?.length ?? 0} Regel-Slots`);

    // ---------------------------------------------------------------- 2. Nativ
    const rec = path.join(dir, 'native-record.json');
    native = await startNative({ stateDir: path.join(dir, 'state'), env: { DVHUB_OPTIMIZE_FAKE_RESULT: fakeFile, DVHUB_OPTIMIZE_FAKE_RECORD: rec } });
    const natCfg = makeCfg(variant, { mode: 'local', url: native.url });
    const natCtx = makeCtx(variant, natCfg);
    assert.equal(dv.resolveEosProxy(natCfg).mode, 'local');
    const nat = await driveDvhub(dv, natCtx, { reason: `native-${variant}` });
    assert.equal(nat.sync.ok, true, `Abgleich gegen die Fassade: ${JSON.stringify(nat.sync.errors)}`);
    // Bewusst nicht angeboten (CAP_INFO): ems/notify_url, Fitness-Cache-Grenze.
    const DELIBERATE = ['ems/notify_url'];
    assert.deepEqual(nat.sync.applied, ref.sync.applied.filter((p) => !DELIBERATE.includes(p)), 'gleiche Abgleich-Pfade wie gegen echtes EOS');
    assert.equal(nat.push.ok, ref.push.ok, `Prognose-Push: ${JSON.stringify(nat.push?.errors)} / EOS ${JSON.stringify(ref.push?.errors)}`);
    assert.deepEqual(nat.push.errors, ref.push.errors, 'Prognose-Push: gleiche Fehler wie gegen echtes EOS');
    assert.deepEqual(nat.push.pushed, ref.push.pushed, 'Prognose-Push: gleiche Importe');
    assert.equal(nat.run.ok, true, `Lauf über DVhub: ${JSON.stringify(nat.run)}`);
    res.syncPaths = nat.sync.applied.length;

    const natDerived = await derivedSchedule(nat.adapter, nat.monitor);
    assert.ok(natDerived.sol && natDerived.sol.rows.length > 0, 'Lösung beim Monitor');
    assert.ok(Array.isArray(natDerived.sched) && natDerived.sched.length > 0, 'Fahrplan-Slots');
    assert.ok(Array.isArray(natDerived.setpoints), 'Regel-Slots');
    assert.deepEqual(schedShape(natDerived.sched), schedShape(refDerived.sched), 'gleicher Fahrplan wie aus dem echten EOS');
    assert.deepEqual(natDerived.setpoints, refDerived.setpoints, 'gleiche Regel-Slots wie aus dem echten EOS');
    assert.deepEqual(natDerived.sol.rows, refDerived.sol.rows, 'gleiche Lösungszeilen');
    res.slots = natDerived.sched.length;
    res.setpoints = natDerived.setpoints.length;

    // Fähigkeiten und Messschlüssel wie beim echten EOS.
    const natCaps = await capsOf(native.url);
    for (const k of CAP_KEYS) assert.equal(natCaps[k], refCaps[k], `Fähigkeit ${k}: Fassade ${natCaps[k]} / EOS ${refCaps[k]}`);
    assert.equal(natCaps.supported, true);
    res.capsDiff = Object.fromEntries(CAP_INFO.filter((k) => natCaps[k] !== refCaps[k]).map((k) => [k, { native: natCaps[k], eos: refCaps[k] }]));
    const natKeys = (await getJson(native.url, '/v1/measurement/keys')).json;
    assert.deepEqual(deviceKeys(natKeys), deviceKeys(refKeys), 'Messschlüssel der Geräte');
    assert.equal(natCtx.state.optimizer.eos?.supported, true, 'state.optimizer.eos.supported');

    // Auftrag an den Kindprozess: alle Pfade (auch prediction/hours, ems/*), Prognosen, SoC.
    const first = JSON.parse(fs.readFileSync(rec, 'utf8'));
    const job = first.job;
    for (const p of ['prediction/hours', 'optimization/genetic/horizon_hours', 'ems/mode', 'devices/batteries', 'feedintariff/direct_marketing_enabled']) {
      assert.ok(p in job.config, `Pfad ${p} im Auftrag`);
    }
    assert.deepEqual(Object.keys(job.predictions).sort(), ['ElecPriceImport', 'FeedInTariffImport', 'LoadImport', 'PVForecastImport']);
    assert.equal(job.optimize.soc.battery1, 48);
    if (variant === 'ev') assert.equal(job.optimize.soc.ev11, 35);
    if (variant === 'appliance') assert.ok(job.measurements.some((m) => /\.cycles_completed$/.test(m.key)), 'Gerätezähler');
    res.jobPaths = Object.keys(job.config).length;
    res.nativeOnlyPaths = Object.keys(job.config).filter((p) => !p.startsWith('devices/') && !['general/timezone_override', 'optimization/algorithm', 'optimization/genetic/interval_sec', 'optimization/genetic/horizon_hours', 'optimization/genetic/generations', 'optimization/genetic/individuals', 'optimization/self_consumption_interpolator', 'pvforecast/provider', 'load/provider', 'elecprice/provider', 'feedintariff/provider', 'feedintariff/direct_marketing_enabled'].includes(p));

    // Derselbe DVhub-Ablauf gegen DVhubs Node-Fassade (Fernbetrieb): gleiche Daten im Auftrag.
    // Seit DVhub 1.0.10 ist der Fernbetrieb abgeschaltet (resolveEosProxy liefert immer 'local'):
    // dann gibt es keine Node-Fassade zum Vergleich, der Schritt wird sichtbar übersprungen.
    if (dv.resolveEosProxy(makeCfg(variant, { mode: 'remote' })).mode !== 'remote') {
      res.sameAsNodeFacade = 'übersprungen: DVhub ohne Fernbetrieb (seit 1.0.10)';
    } else {
      const remote = await captureRemoteJob(dv, variant);
      assert.equal(remote.jobs, 1, 'Node-Fassade: ein Auftrag');
      const rj = remote.job;
      // Felder, die nur die native Fassade (wie Prod-EOS) anbietet und DVhub deshalb nur ihr schickt.
      const NATIVE_ONLY_FIELDS = {
        'devices/inverters': ['max_grid_import_power_w'],
        'devices/batteries': ['charge_start_datetime', 'soc_value_steps'],
        'devices/electric_vehicles': ['charge_start_datetime', 'soc_value_steps'],
      };
      const strip = (p, v) => {
        const drop = NATIVE_ONLY_FIELDS[p];
        if (!drop || !v || typeof v !== 'object') return v;
        return Object.fromEntries(Object.entries(v).map(([id, d]) => [id, Object.fromEntries(Object.entries(d || {}).filter(([k]) => !drop.includes(k)))]));
      };
      for (const [p, v] of Object.entries(rj.config)) assert.deepEqual(strip(p, job.config[p]), strip(p, v), `Pfad ${p} wie bei der Node-Fassade`);
      assert.deepEqual(job.predictions, rj.predictions, 'Prognosen wie bei der Node-Fassade');
      const mv = (ms) => ms.map((m) => [m.key, m.value]).sort();
      assert.deepEqual(mv(job.measurements), mv(rj.measurements), 'Messwerte wie bei der Node-Fassade');
      assert.deepEqual(job.optimize, rj.optimize, 'optimize-Rumpf wie bei der Node-Fassade');
      res.sameAsNodeFacade = true;
    }

    if (SAVE_JOBS) {
      const { config, predictions, measurements, optimize } = job;
      writeJson(path.join(SAVE_JOBS, `dvhub-job-native-${variant}.json`), {
        _capture: {
          variant, capturedAt: new Date().toISOString(), dvhubVersion: dv.version,
          source: 'dvhub-optimize serve (DVhub-Modus local) → Auftrag an den Kindprozess (alle Pfade)',
          reference: '_reference_eos: Antworten von Akkudoktor-EOS v0.4.0rc3 auf dieselben DVhub-Aufrufe (ungeseedeter GA, kein Bit-Vergleich)',
        },
        config, predictions, measurements, optimize,
        _reference_eos: { health: refHealth, runS: res.refRunS, optimize: refOut.optimize, plan: refOut.plan, solution: refOut.solution },
      });
    }

    // Zweiter Lauf (gleicher Steuerzeitraum): DVhub schickt keine Gene, die Fassade gibt
    // die eigenen letzten mit (RunOptions.last_start_solution).
    const run2 = await nat.trigger.trigger(`native-${variant}-warm`);
    assert.equal(run2.ok, true, JSON.stringify(run2));
    const second = JSON.parse(fs.readFileSync(rec, 'utf8'));
    if (second.job.optimize.start_solution) {
      res.warm = 'dvhub';
    } else {
      assert.ok(Array.isArray(second.options.lastStartSolution?.genes) && second.options.lastStartSolution.genes.length > 0, 'Warmstart der Fassade');
      res.warm = 'facade';
    }
    await native.stop();
    native = null;

    // ---------------------------------------------------------------- 3. echtes run_job
    native = await startNative({ stateDir: path.join(dir, 'state-real') });
    const realCfg = makeCfg(variant, { mode: 'local', url: native.url });
    const realCtx = makeCtx(variant, realCfg);
    const real = await driveDvhub(dv, realCtx, { reason: `real-${variant}` });
    assert.equal(real.sync.ok, true);
    if (real.run.ok) {
      const d = await derivedSchedule(real.adapter, real.monitor);
      assert.ok(d.sched?.length > 0, 'echtes run_job: Fahrplan-Slots');
      res.realRunJob = `ok, ${d.sched.length} Slots`;
    } else {
      assert.match(String(real.run.error), /HTTP 503/, JSON.stringify(real.run));
      assert.equal(await real.adapter.getOptimizationSolution(5), null, 'ohne Lauf kein Plan');
      res.realRunJob = `scheitert sauber (${real.run.error})`;
    }
    res.ok = true;
    log(`${variant}: OK ${JSON.stringify(res)}`);
  } catch (e) {
    failed = true;
    res.ok = false;
    res.error = String(e?.message || e).slice(0, 800);
    console.error(`${variant}:`, e);
  } finally {
    await native?.stop();
  }
}

writeJson(path.join(OUT, 'summary.json'), { at: new Date().toISOString(), dvhubVersion: dv.version, eos: EOS_URL, results: summary });
log(`Zusammenfassung → ${path.join(OUT, 'summary.json')}`);
log(failed ? 'dvhub-local-native: FEHLER' : 'dvhub-local-native: OK');
process.exit(failed ? 1 : 0);
