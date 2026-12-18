// Golden-Fälle für die Haushaltsgeräte im OHM-/GENETIC-Konfig-Abgleich (Node 84694cce, `eos-config-sync.js` sync()
// Zeilen 798–836): planbare Geräte aus `loadSchedulableDevices(cfg)`, `buildEosHomeAppliances`, `ohmHomeAppliances`.
//   node gen-sync-appliances.mjs <node-ref> <ausgabe.jsonl> [anzahl]
import fs from 'node:fs';
const ref = process.argv[2];
const out = process.argv[3];
const n = Number(process.argv[4] || 60);
const S = `${ref}/dvhub/services`;
const sched = await import(`${S}/devices/schedulable.js`);
const dev = await import(`${S}/optimizer/eos-devices.js`);
const ohm = await import(`${S}/optimizer/eos-ohmrakel.js`);
const sync = await import(`${S}/optimizer/eos-config-sync.js`);

let seed = 99;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const NOW = Date.parse('2026-12-09T05:07:13Z');
const IDS = ['dw-1', 'dw_1', 'Waschmaschine', 'ä ö', 'x'.repeat(60), 'trockner.2', '---', 'dw-1 '];
const lines = [];
for (let i = 0; i < n; i++) {
  const count = pick([0, 1, 1, 2, 3, 4]);
  const devices = [];
  const used = new Set();
  for (let k = 0; k < count; k++) {
    let id = pick(IDS); while (used.has(id)) id = `${pick(IDS)}${k}`; used.add(id);
    const kind = pick(['deferrable', 'deferrable', 'deferrable', 'modulating']);
    const d = { id, name: `Gerät ${k}`, schedulable: true, kind, adapter: 'shelly-http', shelly: { host: '127.0.0.1' },
      endpoint: { type: 'shelly', shellyDeviceId: id } };
    if (kind === 'deferrable') {
      d.plan = { energyWh: pick([500, 1234.5, 800, 1000.4, 2000]), durationH: pick([1, 1.5, 2, 2.2, 3, 0.4]),
        deadline: pick([undefined, '18:00', '06:30', '9:05', '23:59', '04:00']), earliestStart: pick([undefined, '08:00', '20:30', '12:00']) };
    } else {
      d.plan = { maxPowerW: 2000, minPowerW: 300, capacityWh: 3000 };
    }
    if (rnd() < 0.15) d.enabled = false;
    devices.push(d);
  }
  const cfg = { timeZone: pick(['Europe/Berlin', undefined, 'UTC']), devices };
  const loaded = sched.loadSchedulableDevices(cfg).devices;
  const list = loaded.filter((d) => d.kind === 'deferrable' && d.enabled !== false);
  const row = { cfg, now: NOW, schedulable: loaded };
  if (list.length) {
    const built = dev.buildEosHomeAppliances(list, { timeZone: cfg.timeZone || 'Europe/Berlin', nowMs: NOW });
    const map = Object.fromEntries(built.appliances.map((a) => [a.device_id, a]));
    row.idMap = built.idMap;
    row.ohm = [{ section: 'devices/max_home_appliances', body: built.appliances.length }, { section: 'devices/home_appliances', body: ohm.ohmHomeAppliances(map) }];
    row.genetic = [{ section: 'devices/max_home_appliances', body: built.appliances.length }, { section: 'devices/home_appliances', body: map }];
  } else {
    row.idMap = {};
    row.ohm = row.genetic = [{ section: 'devices/max_home_appliances', body: 0 }, { section: 'devices/home_appliances', body: {} }];
  }
  lines.push(JSON.stringify(JSON.parse(JSON.stringify(row))));
}
fs.writeFileSync(out, `${lines.join('\n')}\n`);
console.log(`${lines.length} Fälle → ${out}`);
