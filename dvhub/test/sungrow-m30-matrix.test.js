// M30-Vergleichsmatrix: Entscheidung von heute gegen die UNVERÄNDERTE Basis (6bdbc5c5) im selben Moment.
//   1. Der alte Pfad wird genau wie auf der Basis geschrieben (Takt und Inhalt).
//   2. Nimmt M30 zurück, hätte es auch die Basis getan — in jedem Fall.
//   3. Datenordner beschreibbar: dieselbe Entscheidung, also nie früher und nie später.
//   4. Datenordner voll: nur /run zählt, mit der vollen Frist ab dem letzten echten Lebenszeichen mit Schreibrecht. Das
//      kann bis zu 120 s nach der Basis sein (gewollt: Die Basis nimmt dort auch ein laufendes DVhub zurück).
// Nicht enthalten: Dateien ohne bootId (v1.0.11) mit verstellter Uhr. M30 ändert daran nichts (A1-U2 a).
import test, { after } from 'node:test';
import assert from 'node:assert/strict';

import { createForcedHeartbeat, runHeartbeatAge } from '../services/inverter/sungrow-forced-guard.js';
import { watchdogShouldRelease } from '../services/inverter/sungrow-forced-safeoff.js';
import { EMS_MODE } from '../services/inverter/sungrow.js';
import { oldWatchdog } from './helpers/sungrow-m30-old-watchdog.js';

const old = oldWatchdog('6bdbc5c5');
after(() => old.remove());
const basis = await old.safeoff();
const KEY = '192.0.2.50:502:1';
const STALE = 120_000;

/** Schreibregel der Basis (sungrow.js 6bdbc5c5, touchForcedHeartbeat): Drossel 5 s monoton, at/endpointKey/bootMs/bootId. */
function basisWriter(write) {
  let last = null;
  return ({ at, mono, endpointKey, stamp }) => {
    if (last != null && mono - last >= 0 && mono - last < 5000) return;
    last = mono;
    try { write({ at, endpointKey, ...stamp() }); } catch { /* wie Basis: nur Protokoll */ }
  };
}

function scenario({ fullFrom, runWritable, lock, afterLockS, hangS, jumpMs, stepMs }) {
  const c = { wall: 1_800_000_000_000, mono: 1000, boot: 500_000 };
  const files = { data: null, run: null, basis: null };
  let lastRun = null; // Laufzeit des letzten Schreibens nach /run
  let t = 0;
  const diskFull = () => fullFrom != null && t >= fullFrom;
  const order = [];
  const hb = createForcedHeartbeat({
    dataPath: 'data', runPath: () => 'run',
    write: (file, rec) => {
      order.push(file);
      if (file === 'data' ? diskFull() : !runWritable) throw new Error('ENOSPC');
      files[file] = JSON.parse(JSON.stringify(rec));
      if (file === 'run') lastRun = c.boot;
    },
  });
  const ref = basisWriter((rec) => { if (diskFull()) throw new Error('ENOSPC'); files.basis = JSON.parse(JSON.stringify(rec)); });
  const run = (ms, allowed, touching = true) => {
    for (let done = 0; done < ms; done += stepMs) {
      c.wall += stepMs; c.mono += stepMs; c.boot += stepMs; t += stepMs;
      if (!touching) continue;
      const o = { at: c.wall, mono: c.mono, endpointKey: KEY, stamp: () => ({ bootMs: c.boot, bootId: 'a' }) };
      const r = hb.touch({ ...o, runAllowed: allowed });
      ref(o);
      assert.deepEqual(files.data, files.basis, 'alter Pfad wie auf der Basis (Takt und Inhalt)');
      if (r && allowed) assert.deepEqual(order.slice(-2), ['data', 'run'], 'erst der alte Pfad, dann /run');
      if (r && !allowed) assert.equal(order.at(-1), 'data', 'gesperrt: nie nach /run');
      // Der Stempel in /run ist nie jünger als der Moment, in dem er geschrieben wurde (auch nach dem Ende einer Sperre).
      assert.equal(files.run?.bootMs ?? null, lastRun, 'Stempel = Zeitpunkt des Schreibens');
    }
  };
  run(60_000, true);
  c.wall += jumpMs;
  if (lock.ms) run(lock.ms, false, lock.touching);
  run(afterLockS * 1000, true);
  c.wall -= jumpMs;
  run(hangS * 1000, true, false);
  return { c, files, lastRun, dataFull: fullFrom != null };
}

test('Matrix: nie eine Rücknahme, die die Basis nicht macht; Platte frei = gleiche Entscheidung; Platte voll = volle Frist', () => {
  let n = 0;
  const seen = { gleich: 0, spaeter: 0, verhindert: 0, ruecknahme: 0 };
  for (const fullFrom of [null, 0, 30_000, 60_000, 100_000])
    for (const runWritable of [true, false])
      for (const lock of [{ ms: 0 }, { ms: 50_000, touching: true }, { ms: 200_000, touching: true }, { ms: 50_000, touching: false }, { ms: 200_000, touching: false }])
        for (const afterLockS of [0, 2, 10, 200])
          for (const hangS of [0, 4, 60, 114, 116, 118, 120, 122, 126, 300])
            for (const jumpMs of [0, -7_200_000, 7_200_000])
              for (const stepMs of [1000, 2000]) {
                // Der Ablauf hängt nicht von Systemstart und Verbindung des Watchdogs ab: einmal durchlaufen, viermal beurteilen.
                const s = scenario({ fullFrom, runWritable, lock, afterLockS, hangS, jumpMs, stepMs });
                for (const bootId of ['a', 'b'])
                  for (const masterKey of [KEY, '192.0.2.51:502:1']) {
                    const what = () => JSON.stringify({ fullFrom, runWritable, lock, afterLockS, hangS, jumpMs, bootId, masterKey, stepMs });
                    const common = { liveMode: EMS_MODE.FORCED, markerOwned: true, nowMs: s.c.wall, boot: { bootMs: s.c.boot, bootId }, staleMs: STALE };
                    const b = basis.watchdogShouldRelease({ ...common, heartbeat: s.files.basis, heartbeatAt: s.files.basis?.at ?? null });
                    const runAgeMs = runHeartbeatAge(s.files.run, { boot: common.boot, masterKey });
                    const m = watchdogShouldRelease({ ...common, heartbeat: s.files.data, heartbeatAt: s.files.data?.at ?? null, runAgeMs });
                    let expected = b.release; // Datenordner beschreibbar: wie die Basis
                    if (s.dataFull && b.release) {
                      const runCounts = s.lastRun != null && bootId === 'a' && masterKey === KEY;
                      expected = !(runCounts && s.c.boot - s.lastRun < STALE); // voll: ganze Frist ab dem letzten Lebenszeichen in /run
                    }
                    if (m.release && !b.release) assert.fail(`M30 nimmt zurück, die Basis nicht: ${what()}`);
                    if (m.release !== expected) assert.fail(`Entscheidung ${m.release}, erwartet ${expected} (Basis ${b.release}): ${what()}`);
                    n += 1;
                    if (m.release) seen.ruecknahme += 1;
                    if (m.release === b.release) seen.gleich += 1;
                    else if (hangS > 0) seen.spaeter += 1; else seen.verhindert += 1;
                  }
              }
  // Die Matrix muss jede Art von Ergebnis wirklich enthalten, sonst prüft sie nichts.
  assert.equal(n, 48_000, 'vollständige Matrix');
  for (const [k, v] of Object.entries(seen)) assert.ok(v > 0, `kein Fall „${k}“ in der Matrix`);
  console.log(`Matrix: ${n} Fälle, ${JSON.stringify(seen)}`);
});
