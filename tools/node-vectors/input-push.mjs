// services/input-push.js der gepinnten Referenz: parsePushFields über Grenz- und Zufallseingaben, verifyKey/readKey
// über Schlüsseldateien.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/input-push.mjs > testdata/vectors/input_push.json
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'services/input-push.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const P = await import(path.join(REF, 'services/input-push.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const FIELDS = Object.keys(P.PUSH_FIELDS);
const RAWS = [0, -0, 1, -1, 100, 100.5, 101, -0.5, 1e6, 1000001, -1e6, -1000001, 1e21, 0.1, 1.25, '12', ' 12 ', '12,5', '1,2,3', '-3', '+3',
  '3.', '.5', '1e3', '', 'abc', null, true, false, [], [5], { a: 1 }, '٣', '１２', '0x10', '00012', '-0', ' 7 ', '7\n'];
let seed = 11;
const rnd = () => { seed = (seed * 1103515245 + 12345) % 2147483648; return seed / 2147483648; };
const cases = [];
for (const f of FIELDS) for (const r of RAWS) cases.push({ [f]: r });
cases.push({}, { uiToken: 'x', soc_pct: 5 }, { constructor: 1 }, { __proto__x: 1 }, { toString: 2, grid_w: 3 }, { '1': 2, grid_w: 1, '0': 3 });
for (let i = 0; i < 150; i += 1) {
  const o = {};
  const n = 1 + Math.floor(rnd() * 4);
  for (let j = 0; j < n; j += 1) o[rnd() < 0.9 ? FIELDS[Math.floor(rnd() * FIELDS.length)] : 'xx'] = RAWS[Math.floor(rnd() * RAWS.length)];
  cases.push(o);
}
const parse = cases.map((input) => ({ input, ...P.parsePushFields(input) }));

const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'p05-push-'));
const KEY = 'ab'.repeat(32);
const keyFiles = [KEY, `${KEY}\n`, `  ${KEY}  `, KEY.toUpperCase(), KEY.slice(0, 63), `${KEY}0`, '', null];
const CANDS = [KEY, ` ${KEY} `, KEY.toUpperCase(), KEY.slice(0, 63), '', 5, null, `${KEY}\n`];
const keys = keyFiles.map((content) => {
  const f = path.join(dir, P.PUSH_KEY_FILE);
  if (content === null) fs.rmSync(f, { force: true }); else fs.writeFileSync(f, content);
  const ip = P.createInputPush({ getDataDir: () => dir });
  return { content, readKey: ip.readKey(), hasKey: ip.hasKey(), verify: CANDS.map((c) => ({ candidate: c, ok: ip.verifyKey(c) })) };
});
fs.rmSync(dir, { recursive: true, force: true });
process.stdout.write(JSON.stringify({ source: 'services/input-push.js', refCommit, header: P.PUSH_HEADER, keyFile: P.PUSH_KEY_FILE, fields: P.PUSH_FIELDS, parse, keys }) + '\n');
