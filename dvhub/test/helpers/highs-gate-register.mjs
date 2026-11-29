// Leitet `import('highs')` auf highs-gate.mjs um. Außerdem gibt `market-automation-builder.js?frisch=<n>` seine Kennung
// an milp-optimizer.js weiter: Jeder frische Planer hat einen noch nicht geladenen Löser, wie nach dem Start.
import { register } from 'node:module';

const gate = new URL('./highs-gate.mjs', import.meta.url).href;
register(`data:text/javascript,${encodeURIComponent(`
export async function resolve(specifier, context, next) {
  const parent = context.parentURL || '';
  if (specifier === 'highs' && !parent.includes('/highs-gate.mjs')) return { url: ${JSON.stringify(gate)}, shortCircuit: true };
  const r = await next(specifier, context);
  const frisch = /[?]frisch=([0-9]+)$/.exec(parent);
  return frisch && r.url.endsWith('/milp-optimizer.js') ? { ...r, url: r.url + frisch[0] } : r;
}`)}`);
