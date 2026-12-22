// Hülle um node:test: setzt vor jedem Test den Namen im Spurschreiber (globalThis.__sgTrace).
import * as nt from 'node:test';

const real = nt.default;
let seq = 0;

function wrapFn(name, fn) {
  const n = `${String(seq += 1).padStart(3, '0')} ${name}`;
  return async function wrapped(...a) {
    globalThis.__sgTrace.begin(n);
    try {
      return await fn.apply(this, a);
    } finally {
      globalThis.__sgTrace.end();
    }
  };
}

function test(name, opts, fn) {
  if (typeof name === 'function') { fn = name; name = fn.name; opts = undefined; }
  if (typeof opts === 'function') { fn = opts; opts = undefined; }
  const w = typeof fn === 'function' ? wrapFn(name, fn) : fn;
  return opts === undefined ? real(name, w) : real(name, opts, w);
}
for (const k of ['skip', 'todo', 'only', 'mock']) test[k] = real[k];

export default test;
export { test, test as it };
export const { describe, suite, before, after, beforeEach, afterEach, mock, run } = nt;
