// vrm-site.js der gepinnten Referenz: classifyVrmInstallationRef, isTransientVrmError und resolveVrmSiteId gegen einen
// Fake-fetch (kein Netz). Je Fall: Aufrufe (Pfad, Kopfzeilen), Ergebnis oder Fehler (message, code, status), Cache.
//   DVHUB_NODE_REF=<worktree>/dvhub node tools/node-vectors/vrm-site.mjs > testdata/vectors/vrm_site.json
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const REF = process.env.DVHUB_NODE_REF;
if (!REF || !fs.existsSync(path.join(REF, 'vrm-site.js'))) throw new Error('DVHUB_NODE_REF fehlt');
const V = await import(path.join(REF, 'vrm-site.js'));
const refCommit = execFileSync('git', ['-C', REF, 'rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();

const classify = ['', '  ', null, 0, 12345, ' 42 ', '12345678901', 'abcd', 'abc', 'c0619ab1b2c3', 'x'.repeat(64), 'x'.repeat(65), 'ab-cd', 'äbcd', '1e5', '0042'].map((r) => ({ ref: r, out: V.classifyVrmInstallationRef(r) }));
const transient = [{ code: 'network' }, { status: 429 }, { status: 500 }, { status: 503 }, { status: 404 }, { code: 'auth', status: 401 }, {}, null, { status: '502' }].map((e) => ({ err: e, out: V.isTransientVrmError(e) }));

// Antworten: { status, body } | { throw: 'name'|code } | { status, raw: 'kein json' }
const ME = { status: 200, body: { success: true, user: { id: 777 } } };
const LIST = (recs) => ({ status: 200, body: { success: true, records: recs } });
const SCEN = [
  { id: 'site-direkt', calls: [{ ref: '  123  ', token: '' }], replies: [] },
  { id: 'leer', calls: [{ ref: '', token: 't' }], replies: [] },
  { id: 'ungueltig', calls: [{ ref: 'a b', token: 't' }], replies: [] },
  { id: 'ungueltig-lang', calls: [{ ref: `${'ü'.repeat(70)}`, token: 't' }], replies: [] },
  { id: 'ohne-token', calls: [{ ref: 'c0619ab1b2c3', token: '' }], replies: [] },
  { id: 'gefunden-und-cache', calls: [{ ref: 'C0619AB1B2C3', token: 'tok' }, { ref: 'c0619ab1b2c3', token: 'tok', advance: 1000 }, { ref: 'c0619ab1b2c3', token: 'anders' }],
    replies: [ME, LIST([{ identifier: 'c0619ab1b2c3', idSite: 4711 }, { identifier: 'zzz', idSite: 1 }]), ME, LIST([{ identifier: ' C0619AB1B2C3 ', idSite: '815' }])] },
  { id: 'mehrdeutig', calls: [{ ref: 'abcd1234', token: 't' }], replies: [ME, LIST([{ identifier: 'abcd1234', idSite: 1 }, { identifier: 'ABCD1234', idSite: 2 }, { identifier: 'abcd1234', idSite: 1 }])] },
  { id: 'nicht-im-konto', calls: [{ ref: 'abcd1234', token: 't' }], replies: [ME, LIST([{ identifier: 'x', idSite: 1 }, null, { identifier: 'abcd1234', idSite: 'x' }])] },
  { id: 'auth', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ status: 403, body: {} }] },
  { id: 'http-404-liste', calls: [{ ref: 'abcd1234', token: 't' }], replies: [ME, { status: 404, body: {} }] },
  { id: 'netz', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ throw: 'ECONNREFUSED' }] },
  { id: 'zeitueberschreitung', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ throw: 'TimeoutError' }] },
  { id: 'kein-json', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ status: 200, raw: 'kaputt' }] },
  { id: 'json-zahl', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ status: 200, body: 5 }] },
  { id: 'ohne-nutzer-id', calls: [{ ref: 'abcd1234', token: 't' }], replies: [{ status: 200, body: { user: { id: 'x1' } } }] },
  { id: 'ttl-abgelaufen-netzfehler-behaelt', calls: [{ ref: 'abcd1234', token: 't' }, { ref: 'abcd1234', token: 't', advance: 6 * 3600 * 1000 }, { ref: 'abcd1234', token: 't', advance: 10 }],
    replies: [ME, LIST([{ identifier: 'abcd1234', idSite: 9 }]), { status: 502, body: {} }, ME, LIST([{ identifier: 'abcd1234', idSite: 10 }])] },
  { id: 'ttl-abgelaufen-auth-verwirft', calls: [{ ref: 'abcd1234', token: 't' }, { ref: 'abcd1234', token: 't', advance: 6 * 3600 * 1000 + 1 }, { ref: 'abcd1234', token: 't' }],
    replies: [ME, LIST([{ identifier: 'abcd1234', idSite: 9 }]), { status: 401, body: {} }, { throw: 'ECONNRESET' }] },
];
const out = [];
for (const sc of SCEN) {
  let clock = 1_765_000_000_000;
  const cache = new Map();
  const replies = [...sc.replies];
  const requests = [];
  const fetchImpl = async (url, opts) => {
    requests.push({ url, accept: opts.headers.accept, auth: opts.headers['x-authorization'] });
    const r = replies.shift();
    if (!r) throw Object.assign(new Error('fetch failed'), { cause: { code: 'ENOTFOUND' } });
    if (r.throw === 'TimeoutError') { const e = new Error('The operation was aborted due to timeout'); e.name = 'TimeoutError'; throw e; }
    if (r.throw) throw Object.assign(new TypeError('fetch failed'), { cause: { code: r.throw } });
    return { status: r.status, ok: r.status >= 200 && r.status < 300, json: async () => (r.raw !== undefined ? JSON.parse(r.raw) : r.body) };
  };
  const results = [];
  for (const c of sc.calls) {
    clock += c.advance || 0;
    const r0 = requests.length;
    try {
      const siteId = await V.resolveVrmSiteId({ ref: c.ref, token: c.token, fetchImpl, cache, now: () => clock });
      results.push({ call: c, siteId, requests: requests.slice(r0) });
    } catch (e) {
      results.push({ call: c, error: { message: e.message, code: e.code, status: e.status }, requests: requests.slice(r0) });
    }
  }
  out.push({ id: sc.id, replies: sc.replies, results });
}
process.stdout.write(JSON.stringify({ source: 'vrm-site.js', refCommit, apiBase: V.VRM_API_BASE, classify, transient, scenarios: out }) + '\n');
