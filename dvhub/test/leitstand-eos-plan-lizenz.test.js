// Issue #60 (29.12.2026): ohne Lizenz sagt der EOS-Fahrplan, warum er leer ist.
// /api/eos/plan antwortet 403 {error:'pro_required', reason?}; wer eine Lizenz
// hat (reason gesetzt), darf nicht lesen, dass eine fehlt.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

const read = (f) => fs.readFileSync(path.resolve(import.meta.dirname, '../public/', f), 'utf8');

function element(tag) {
  return {
    tag, style: {}, hidden: false, className: '', children: [], _text: '', href: '',
    set textContent(v) { this._text = String(v); this.children = []; },
    get textContent() { return this._text + this.children.map((c) => (typeof c === 'string' ? c : c.textContent)).join(''); },
    append(...n) { this.children.push(...n); },
    appendChild(n) { this.children.push(n); return n; },
    removeChild() {}, get firstChild() { return null; },
  };
}

function page({ plan, eosEnabled = true }) {
  const els = {};
  const byId = (id) => (els[id] ||= element('div'));
  const sandbox = {
    console, Date, Math, Number, JSON, Intl, Set, Map, Promise, URL, Headers,
    document: {
      readyState: 'loading', addEventListener() {}, getElementById: byId,
      createElement: element, documentElement: element('html'),
    },
    setInterval() {}, setTimeout() {}, Chart: function () {},
    navigator: {},
  };
  sandbox.window = sandbox;
  sandbox.getComputedStyle = () => ({ getPropertyValue: () => '' });
  sandbox.globalThis = sandbox;
  sandbox.location = { href: 'http://box/', pathname: '/' };
  sandbox.addEventListener = () => {};
  sandbox.dispatchEvent = () => {};
  sandbox.localStorage = { getItem: () => null, setItem() {}, removeItem() {} };
  sandbox.sessionStorage = sandbox.localStorage;
  sandbox.history = { replaceState() {} };
  const res = (status, body) => ({ ok: status < 400, status, headers: { get: () => null }, json: async () => body, clone() { return this; } });
  sandbox.fetch = async (url) => {
    if (String(url).includes('/api/eos/plan')) return plan instanceof Error ? Promise.reject(plan) : res(...plan);
    if (String(url).includes('/api/eos/status')) return res(200, { ok: true, enabled: eosEnabled });
    return res(404, {});
  };
  const ctx = vm.createContext(sandbox);
  vm.runInContext(read('common.js'), ctx);
  vm.runInContext(read('leitstand-charts.js'), ctx);
  return { api: sandbox.DVhubLeitstand, els };
}

async function emptyText(opts) {
  const { api, els } = page(opts);
  api.renderEosPlanChart(await api.fetchEosPlan());
  const box = els.eosPlanSkeleton;
  return { box, text: box.textContent, link: box.children.find((c) => c.tag === 'a') };
}

const denied = (extra) => [403, { error: 'pro_required', feature: 'forecast-inspector-eos', ...extra }];
const OLD = 'Kein EOS-Fahrplan verfügbar';

test('ohne Lizenz: Grund und Link zur Lizenzseite', async () => {
  const r = await emptyText({ plan: denied() });
  assert.match(r.text, /Der EOS-Fahrplan braucht DVhub Pro\./);
  assert.equal(r.link.href, '/settings.html#license');
  assert.equal(r.link.textContent, 'Lizenz aktivieren');
  // .chart-skeleton hat pointer-events:none — ohne Freigabe wäre der Link tot.
  assert.equal(r.box.style.pointerEvents, 'auto');
});

for (const [reason, erwartet] of [
  ['license_unverified_offline', /nicht online prüfen/],
  ['bound_to_other_box', /nicht an diese Box gebunden/],
  ['machine_slot_taken', /nicht an diese Box gebunden/],
  ['adopted_from_other_box', /nicht an diese Box gebunden/],
  ['capacity_exceeded', /größer, als deine Lizenz erlaubt \(bis 30 kWp\)/],
  ['plant_exceeds_license', /Gemessen wurde mehr PV-Leistung, als deine Lizenz erlaubt \(bis 30 kWp\)\. Bitte prüfe die PV-Messung/],
  ['etwas_neues', /mit deiner Lizenz gerade nicht verfügbar/],
]) {
  test(`mit Lizenz (${reason}): nennt den Grund, nicht „fehlt“`, async () => {
    const r = await emptyText({ plan: denied({ reason, maxKwp: 30 }) });
    assert.match(r.text, erwartet);
    assert.doesNotMatch(r.text, /braucht DVhub Pro/);
    assert.equal(r.link.textContent, 'Zur Lizenz');
  });
}

test('EOS aus oder nicht eingerichtet: bisheriger Text, auch ohne Lizenz', async () => {
  const r = await emptyText({ plan: denied(), eosEnabled: false });
  assert.equal(r.text, OLD);
  assert.equal(r.link, undefined);
});

for (const [name, plan] of [
  ['401', [401, { error: 'unauthorized' }]],
  ['403 ohne pro_required', [403, { error: 'forbidden' }]],
  ['500', [500, { error: 'pro_required' }]],
  ['kein Netz', new Error('offline')],
]) {
  test(`${name}: kein Lizenzproblem behaupten`, async () => {
    const r = await emptyText({ plan });
    assert.equal(r.text, OLD);
    assert.equal(r.link, undefined);
  });
}
