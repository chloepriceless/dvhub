// Golden-Fälle für das E-Auto im OHM-Abgleich (Node 84694cce, `eos-config-sync.js` `buildEosElectricVehicles` mit
// den Fähigkeiten von OHMRAKEL42: Abfahrtszeit, Ladestart, Wertstufen) und daraus `ohmVehicleBody` +
// `buildOhmDeviceTasks` (Fahrzeug-Aufgaben). Anmelde-Entscheidung und Ziele (P10) sind Eingaben des Falls.
//   node gen-ev-devices.mjs <node-ref> <ausgabe.jsonl> [anzahl]
import fs from 'node:fs';
const ref = process.argv[2];
const out = process.argv[3];
const n = Number(process.argv[4] || 300);
const S = `${ref}/dvhub/services`;
const sync = await import(`${S}/optimizer/eos-config-sync.js`);
const ohm = await import(`${S}/optimizer/eos-ohmrakel.js`);

let seed = 815;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const pick = (a) => a[Math.floor(rnd() * a.length)];
const maybe = (v, p = 0.5) => (rnd() < p ? v : undefined);
const NOW = Date.parse('2026-12-09T05:07:13Z');
const iso = (ms) => new Date(ms).toISOString();

const lines = [];
for (let i = 0; i < n; i++) {
  const cfg = {
    schedule: maybe({ timezone: pick(['Europe/Berlin', 'Europe/London']) }, 0.3),
    wallbox: maybe({ type: pick(['evcc', 'go-e', 'bogus']) }, 0.3),
    optimizer: {
      eosOptimizeEv: true,
      evCapacityWh: pick([60000, 77000, undefined, 0, '45000']),
      evMaxChargeW: pick([11000, 7400, 3680, undefined, 22000]),
      evMinSocPct: pick([undefined, 30, 0, 'x']),
      evPhases: pick([undefined, 1, 3]),
      evMinCurrentA: pick([undefined, 6, 8]),
      evMaxCurrentA: pick([undefined, 16, 32]),
      evOnePhaseMaxCurrentA: pick([undefined, 20, 32]),
      evPhaseSwitch: pick([undefined, false, true]),
      evEvccControl: pick([undefined, true]),
      evTargetMode: pick([undefined, 'percent', 'km']),
      evTargetValue: pick([undefined, 80, 250, null]),
      evConsumptionKwhPer100km: pick([undefined, 18]),
      evDepartureEnabled: pick([undefined, false, true]),
      evDepartureTime: pick([undefined, '07:30', '17:45']),
      evDepartureDays: pick([undefined, [1, 2, 3, 4, 5], [0, 6]]),
      evDepartureOnce: pick([undefined, undefined, iso(NOW + pick([3, 20, 60]) * 3600_000), iso(NOW - 3600_000)]),
    },
  };
  const targets = pick([null, null,
    { minSocPct: pick([40, 0, 72.5]), maxSocPct: pick([90, null, '85', 100]), steps: pick([null, [], [[50, 0.3], [80, 0.1]], [[0, 1]], [[60, 0.2], [55, 0.1]], [[90, 20000]]]) },
  ]);
  const chargeStartAt = pick([null, undefined, iso(NOW + 5 * 3600_000)]);
  const onePhaseCharging = rnd() < 0.3;
  const ev = sync.buildEosElectricVehicles(cfg, {
    supportsDeadline: true, supportsChargeStart: true, supportsSocValue: true,
    chargeStartAt, targets, onePhaseCharging, nowMs: NOW,
  });
  const body = ohm.ohmVehicleBody(ev[0]);
  lines.push(JSON.stringify(JSON.parse(JSON.stringify({ cfg, now: NOW, targets, chargeStartAt: chargeStartAt ?? null, onePhaseCharging, ev, body }))));
}
fs.writeFileSync(out, `${lines.join('\n')}\n`);
console.log(`${lines.length} Fälle → ${out}`);
