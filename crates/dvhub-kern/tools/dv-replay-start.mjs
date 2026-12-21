// Anfangszustand je Paritätsfall der Node-Szenarien @84694cce: ctrl, Victron-/Zähler-Felder, Laufzeit-Zeitplan,
// Merker-Dateien und Rig-Daten (Box der Hooks). Die Aufzeichnung testdata/replay/node-84694cce/{dv,ct} trägt sie
// nicht; der Rust-Nachlauf (tests/replay_dv.rs) setzt sie vor dem ersten Ereignis.
//   node tools/dv-replay-start.mjs <node-dvhub-dir> tests/data/dv-replay-start.json            (dv: mainScenarios)
//   node tools/dv-replay-start.mjs <node-dvhub-dir> tests/data/ct-replay-start.json ct         (ct: controlTargetScenarios)
// (in eine Datei: die Node-Helfer laden node:test, dessen Bericht sonst auf stdout landet)
import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
const [dir, out, kind = 'dv'] = process.argv.slice(2);
const mod = kind === 'ct' ? 'test/helpers/ct-parity-scenarios.js' : 'test/helpers/dv-parity-scenarios.js';
const m = await import(pathToFileURL(path.join(dir, mod)).href);
const scenarios = kind === 'ct' ? m.controlTargetScenarios() : m.mainScenarios();
const res = {};
for (const [name, sc] of Object.entries(scenarios)) {
  const s = sc.setup(() => {});
  const st = s.state();
  const { fieldUpdatedAt, updatedAt, errors, ...victron } = st.victron;
  const stale = Object.entries(fieldUpdatedAt || {}).filter(([, t]) => t < Date.now() - 60_000).map(([k]) => k);
  const gc = s.ctx?.gridConnection;
  res[name] = {
    ctrl: st.ctrl,
    victron,
    staleFields: stale,
    meter: st.meter ? { ok: st.meter.ok, grid_total_w: st.meter.grid_total_w } : null,
    schedule: st.schedule ? { rules: st.schedule.rules ?? [], config: st.schedule.config ?? {} } : null,
    files: s.files ?? {},
    data: s.data ?? null,
    clock: sc.clock ?? null,
    readOnly: sc.readOnly === true,
    epex: s.ctx?.epexNowNext ? s.ctx.epexNowNext() : null,
    gridConnection: gc ? { ceilingW: gc.batteryCeilingW(), floorW: gc.dischargeFloorW(), restoreW: gc.persistedRestoreW() } : null,
    transport: s.transport?.broker ? 'mqtt-stub' : 'modbus',
  };
  s.transport?.close?.();
}
fs.writeFileSync(out, JSON.stringify(res, null, 1) + '\n');
