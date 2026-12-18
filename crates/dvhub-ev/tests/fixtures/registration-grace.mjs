if (!process.env.NODE_REF_DIR) throw new Error('NODE_REF_DIR fehlt');
const { computeEvRegistration } = await import(`${process.env.NODE_REF_DIR}/services/optimizer/ev-registration.js`);
const cfg = { optimizer: { eosOptimizeEv: true, evDepartureEnabled: true, evCapacityWh: 60000,
  evWeeklyDepartures: [1,2,3,4,5,6,7].map((d) => ({ day: d, departure: '07:00', minSocPct: 70, tripSocPct: 15, homeFrom: '17:30', homeFromPrevDay: true })) } };
const arr = Date.parse('2026-12-08T16:30:00Z'); // 17:30 Berlin
const out = {};
for (const m of [-10, 0, 25, 29, 31, 35]) out[m] = computeEvRegistration({}, cfg, { chargeStartSupported: false, plugged: false, nowMs: arr + m * 60_000 });
console.log(JSON.stringify({ cfg, arr, out }));
