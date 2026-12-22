// Golden-Vektoren für toRawForWrite (schedule-eval.js, release/1.0.10): Funktionstext wird aus
// dem echten Code geschnitten (lokal in createScheduleEvaluator) und ausgewertet. Nur lesend.
//   node tools/node-vectors/to-raw-for-write.mjs > testdata/vectors/to_raw_for_write.json
import fs from 'node:fs';
import path from 'node:path';

const REF = process.env.DVHUB_NODE_REF || path.join(process.env.HOME, 'Projects/DVhub-release-110/dvhub');
const { encodeSunspecFloat32 } = await import(path.join(REF, 'services/inverter/sunspec.js'));
const src = fs.readFileSync(path.join(REF, 'schedule-eval.js'), 'utf8');
function cut(sig) {
  const start = src.indexOf(sig);
  if (start < 0) throw new Error(`nicht gefunden: ${sig}`);
  let depth = 0;
  for (let i = src.indexOf('{', start); i < src.length; i += 1) {
    if (src[i] === '{') depth += 1;
    else if (src[i] === '}') { depth -= 1; if (depth === 0) return src.slice(start, i + 1); }
  }
  throw new Error('Ende fehlt');
}
const body = [cut('function normWriteType(conf) {'), cut('function normWordOrder(conf) {'), cut('function toRawForWrite(value, conf) {')].join('\n');
const toRawForWrite = new Function('encodeSunspecFloat32', 'Buffer', `${body}; return toRawForWrite;`)(encodeSunspecFloat32, Buffer);

const profiles = {};
for (const f of fs.readdirSync(path.join(REF, 'hersteller')).filter((n) => n.endsWith('.json') && !n.startsWith('.'))) {
  profiles[f] = JSON.parse(fs.readFileSync(path.join(REF, 'hersteller', f), 'utf8'));
}
const confs = [];
for (const [f, p] of Object.entries(profiles)) {
  for (const [name, c] of Object.entries(p.controlWrite || {})) if (c && c.enabled && c.address != null) confs.push({ id: `${f}:${name}`, name, conf: c });
  for (const name of ['feedExcessDcPv', 'dontFeedExcessAcPv']) { const c = p.dvControl?.[name]; if (c?.enabled && c.address != null) confs.push({ id: `${f}:dv.${name}`, name, conf: c }); }
}
confs.push(
  { id: 'floor-2706', name: 'dvFeedInLimitW', conf: { ...profiles['victron.json'].controlWrite.dvFeedInLimitW, roundMode: 'floor' } },
  { id: 'int32-le', name: 'x', conf: { writeType: 'int32', wordOrder: 'le', scale: 1, offset: 0 } },
  { id: 'uint32', name: 'x', conf: { writeType: 'uint32', scale: 0.1, offset: 0 } },
  { id: 'signed-alias', name: 'x', conf: { writeType: 's16', scale: 1, offset: 0 } },
  { id: 'kein-writetype-signed', name: 'x', conf: { signed: true, scale: 1, offset: 0 } },
  { id: 'float32', name: 'x', conf: { writeType: 'float32', scale: 1, offset: 0 } },
  { id: 'scale-0', name: 'x', conf: { writeType: 'int16', scale: 0 } },
);
const values = [0, -0, 1, -1, 0.5, -0.5, 1.5, -2.5, 10, 15, 24000, -40, -250, 4250, 4299.999, 32767, 32768, -32768, -32769, 65535, 65536, 100000, -100000, 12.34, 0.05, 5, 10.5, 99.99, 1e10, NaN];
const vectors = [];
for (const { id, name, conf } of confs) {
  for (const v of values) {
    let out;
    try { const r = toRawForWrite(v, conf); out = { words: r.words, scaled: Object.is(r.scaled, -0) ? 0 : r.scaled }; } catch (e) { out = { error: e.message }; }
    vectors.push({ id, name, conf, value: Number.isNaN(v) ? 'NaN' : (Object.is(v, -0) ? '-0' : v), out });
  }
}
process.stdout.write(JSON.stringify({ source: 'schedule-eval.js toRawForWrite (release/1.0.10)', count: vectors.length, vectors }) + '\n');
