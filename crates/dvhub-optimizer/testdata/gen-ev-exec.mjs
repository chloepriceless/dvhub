// Golden für die ausgeführte Auto-Leistung je Stufe in eos-adapter.js (Node 84694cce Z. 834):
// powerToCurrentA(rate * bc.maxChargeW, bc) * bc.voltageV * bc.phases mit bc = resolveEvccBridgeConfig(cfg).
//   node gen-ev-exec.mjs <node-ref> <out.jsonl>
import fs from 'node:fs';
const [ref, out] = process.argv.slice(2);
const { powerToCurrentA, resolveEvccBridgeConfig } = await import(`${ref}/dvhub/services/optimizer/eos-evcc-bridge.js`);
const lines = [];
const cfgs = [];
for (const evPhases of [undefined, 1, 3, '1']) for (const evMaxChargeW of [undefined, 3700, 11000, 7400, 22000, 4140])
  for (const evMinCurrentA of [undefined, 6, 8]) for (const evOnePhaseMaxCurrentA of [undefined, 16, 32])
    cfgs.push({ optimizer: { evPhases, evMaxChargeW, evMinCurrentA, evOnePhaseMaxCurrentA } });
for (const cfg of cfgs) {
  const c = JSON.parse(JSON.stringify(cfg));
  const bc = resolveEvccBridgeConfig(c);
  for (const rate of [0, 0.1, 0.25, 0.27, 0.5, 0.63, 0.75, 1]) {
    lines.push(JSON.stringify({ cfg: c, rate, w: powerToCurrentA(rate * bc.maxChargeW, bc) * bc.voltageV * bc.phases }));
  }
}
fs.writeFileSync(out, `${lines.join('\n')}\n`);
console.log(`${lines.length} Fälle`);
