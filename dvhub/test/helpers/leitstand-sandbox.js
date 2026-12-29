// Führt public/leitstand-charts.js wie im Browser aus (DOM, Chart.js, fetch und
// localStorage nachgestellt), damit Tests sehen, was Kachel und Diagramm zeigen.
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';

export const H = 3600000;
const src = fs.readFileSync(path.resolve(import.meta.dirname, '../../public/leitstand-charts.js'), 'utf8');

function element() {
  const listeners = {};
  return {
    style: {}, dataset: {}, textContent: '', innerHTML: '', title: '', value: '',
    firstChild: { style: {} }, classList: { toggle() {}, remove() {}, add() {} },
    appendChild() {}, closest: () => null,
    addEventListener(type, fn) { listeners[type] = fn; },
    emit(type) { return listeners[type]?.({ target: this }); },
  };
}

const settle = async () => { for (let i = 0; i < 20; i++) await new Promise((r) => setImmediate(r)); };

export async function runLeitstand({ now, responses, stored = {} }) {
  const elements = new Map();
  const el = (id) => { if (!elements.has(id)) elements.set(id, element()); return elements.get(id); };
  const requests = [];
  let chart = null;
  let tick = null;
  const zoomResets = [];
  class Chart {
    constructor(canvas, config) {
      this.canvas = canvas; this.data = config.data; this.options = config.options;
      if (canvas === el('forecastComparisonChart')) chart = this;
    }
    update() {}
    resetZoom(mode) { zoomResets.push(mode); }
    getDatasetMeta() { return {}; }
    static getChart() { return null; }
  }
  class FixedDate extends Date {
    constructor(...a) { super(...(a.length ? a : [now])); }
    static now() { return now; }
  }
  const storage = {
    getItem: (k) => (k in stored ? stored[k] : null),
    setItem: (k, v) => { stored[k] = String(v); },
  };
  const sandbox = {
    console, Date: FixedDate, Math, Number, JSON, Intl, Set, Map, Promise, encodeURIComponent, Chart,
    window: { localStorage: storage },
    document: { readyState: 'complete', addEventListener() {}, getElementById: el, createElement: element, createTextNode: () => ({}), querySelector: () => null },
    setInterval(fn) { tick = fn; }, setTimeout() {},
    fetch: async (url) => {
      requests.push(url);
      const body = responses[url.split('?')[0]];
      return { ok: !!body, json: async () => (typeof body === 'function' ? body(url) : body) };
    },
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(src, sandbox, { filename: 'leitstand-charts.js' });
  await settle();
  return {
    el, requests, stored, chart, settle, zoomResets,
    // Der 30-s-Takt der Seite.
    async refresh() { tick(); await settle(); }, lib: sandbox.window.DVhubLeitstand,
    async choose(value) { el('forecastHorizonSelect').value = value; el('forecastHorizonSelect').emit('change'); await settle(); },
  };
}
