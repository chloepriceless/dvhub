// Node-Orakel für das Schreibtor (P1, VCL-Vertrag v6): gibt die Tor-Richtlinien und die festen Wertemengen des
// Node-Tors als JSON aus. Rust prüft dagegen (crates/dvhub-gate/tests/policy_golden.rs, constants_golden.rs).
//
// Die Referenz wird NUR gelesen (import der Module, Lesen der Profile). Sie muss ein Wegwerf-Worktree auf dem
// gepinnten Stand sein, nie ein Arbeitsordner, in dem jemand arbeitet:
//
//   git -C ~/Projects/DVhub worktree add --detach "$TMPDIR/node-gate" 8c0f34ea
//   PATH=/opt/homebrew/opt/node@22/bin:$PATH \
//     DVHUB_NODE_REF="$TMPDIR/node-gate/dvhub" DVHUB_NODE_PIN=8c0f34ea \
//     node tools/node-gate-oracle/policies.mjs
//   git -C ~/Projects/DVhub worktree remove "$TMPDIR/node-gate"
//
// Schreibt testdata/gate/legacy-policies.json, testdata/gate/constants.json und testdata/gate/PIN.txt.
// `--check` vergleicht nur (Exit 1 bei Abweichung), schreibt nichts.

import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO = path.resolve(HERE, '../..');
const OUT = path.join(REPO, 'testdata/gate');

const REF = process.env.DVHUB_NODE_REF;
const PIN = process.env.DVHUB_NODE_PIN;
if (!REF || !PIN) {
  console.error('DVHUB_NODE_REF (…/dvhub eines Wegwerf-Worktrees) und DVHUB_NODE_PIN (Commit) sind Pflicht.');
  process.exit(2);
}
const head = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
if (!head.startsWith(PIN)) {
  console.error(`Referenz steht auf ${head}, erwartet ${PIN}`);
  process.exit(2);
}
const dirty = execFileSync('git', ['-C', REF, 'status', '--porcelain', '--', '.'], { encoding: 'utf8' }).trim();
if (dirty) {
  console.error(`Referenz hat lokale Änderungen:\n${dirty}`);
  process.exit(2);
}

const mod = (p) => import(pathToFileURL(path.join(REF, p)).href);
const legacy = await mod('services/gate/legacy.js');
const gate = await mod('services/gate/index.js');

// Punktnamen: jeder Schreibpunkt und jeder Sequenzschritt aus allen Herstellerprofilen der Referenz, dazu die festen
// Namen aus legacy.js (Akku-Punkte, Freigabe-Literale, Einheiten) und ein unbekannter Name (Rückfallzweig).
const points = new Set(['gridSetpointW', 'maxDischargeW', 'chargeCurrentA', 'minSocPct', 'dvFeedInLimitW',
  'feedExcessDcPv', 'dontFeedExcessAcPv', 'wMaxLimEna', 'wMaxLimPct', 'wMaxLimPctRvrtTms', 'zeroFeedIn',
  'unbekannterPunkt']);
const profileDir = path.join(REF, 'hersteller');
const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const profiles = fs.readdirSync(profileDir).filter((f) => f.endsWith('.json') && !f.startsWith('.')).sort();
for (const f of profiles) {
  const p = JSON.parse(fs.readFileSync(path.join(profileDir, f), 'utf8'));
  for (const block of ['controlWrite', 'dvControl']) {
    for (const [k, v] of Object.entries(isObj(p[block]) ? p[block] : {})) {
      if (k.startsWith('_') || !isObj(v)) continue;
      points.add(k);
      for (const steps of Object.values(isObj(v.sequence) ? v.sequence : {})) {
        for (const s of Array.isArray(steps) ? steps : []) if (isObj(s) && typeof s.point === 'string') points.add(s.point);
      }
    }
  }
}
const sorted = [...points].sort();
const inverter = (kind) => Object.fromEntries(sorted.map((pt) => [pt, legacy.inverterLegacyPolicy(pt, kind)]));

const releaseCases = [
  { name: 'ohne writeSafety', cfg: {} },
  { name: 'ok true', cfg: { writeSafety: { ok: true } } },
  { name: 'Profilfehler', cfg: { writeSafety: { ok: false, reason: 'manufacturer_profile_error', manufacturer: 'sungrow' } } },
  { name: 'kaputte config.json', cfg: { writeSafety: { ok: false, reason: 'config_broken', manufacturer: 'victron' } } },
  { name: 'ungültige Config', cfg: { writeSafety: { ok: false, reason: 'config_invalid' } } },
  { name: 'ok false ohne Grund', cfg: { writeSafety: { ok: false } } },
];

const policies = {
  source: `chloepriceless/dvhub feat/vcl-tor ${head} dvhub/services/gate/legacy.js`,
  profiles,
  legacyClasses: [...legacy.LEGACY_CLASSES],
  sungrowDevices: { ...legacy.SUNGROW_GATE_DEVICES },
  inverterDevice: legacy.INVERTER_GATE_DEVICE,
  multiGxDevice: legacy.MULTI_GX_GATE_DEVICE,
  sungrow: legacy.sungrowLegacyPolicies(),
  multiGx: legacy.multiGxLegacyPolicies(),
  inverter: { modbus: inverter('modbus'), mqtt: inverter('mqtt') },
  releaseState: releaseCases.map((c) => ({ ...c, state: legacy.inverterReleaseState(c.cfg) })),
};

const hex = (n) => `0x${n.toString(16).padStart(2, '0')}`;
const constants = {
  source: `chloepriceless/dvhub feat/vcl-tor ${head} dvhub/services/gate/{constants,delivery,owner}.js`,
  outcomes: [...gate.OUTCOMES],
  deliveries: [...gate.DELIVERIES],
  kinds: [...gate.KINDS],
  actions: [...gate.ACTIONS],
  releaseStates: [...gate.RELEASE_STATES],
  loops: [...gate.LOOPS],
  preChecks: [...gate.PRE_CHECKS],
  gateOpKeys: [...gate.GATE_OP_KEYS],
  leaseRequired: [...gate.LEASE_REQUIRED].sort(),
  blockedWhenProfileInvalid: [...gate.BLOCKED_WHEN_PROFILE_INVALID].sort(),
  detail: { ...gate.DETAIL },
  releaseDetail: { ...gate.RELEASE_DETAIL },
  maxUncertain: gate.MAX_UNCERTAIN,
  modbusExceptionDelivery: Object.fromEntries(Object.entries(gate.MODBUS_EXCEPTION_DELIVERY).map(([c, d]) => [hex(Number(c)), d])),
  // Nicht gelistete Codes sind `unknown` (delivery.js classifyModbusError); einige Stichproben.
  modbusExceptionUnlisted: Object.fromEntries([0x07, 0x09, 0x0c, 0x7f, 0xff].map((c) => [hex(c), gate.classifyModbusError({ exceptionCode: c }).delivery])),
};

const files = {
  'legacy-policies.json': `${JSON.stringify(policies, null, 2)}\n`,
  'constants.json': `${JSON.stringify(constants, null, 2)}\n`,
  'PIN.txt': `Quelle: chloepriceless/dvhub feat/vcl-tor ${head}\n`
    + 'Erzeugt mit tools/node-gate-oracle/policies.mjs (Node 22) aus einem Wegwerf-Worktree; nur gelesen, nichts geändert.\n'
    + 'Beim Merge von feat/vcl-tor nach main neu ziehen und den Unterschied prüfen.\n',
};

const check = process.argv.includes('--check');
let bad = 0;
fs.mkdirSync(OUT, { recursive: true });
for (const [name, text] of Object.entries(files)) {
  const p = path.join(OUT, name);
  if (check) {
    const have = fs.existsSync(p) ? fs.readFileSync(p, 'utf8') : '';
    if (have !== text) { console.error(`✗ ${name} weicht ab`); bad = 1; } else console.log(`ok ${name}`);
  } else {
    fs.writeFileSync(p, text);
    console.log(`geschrieben ${path.relative(REPO, p)}`);
  }
}
process.exit(bad);
