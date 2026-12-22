// Lade-Haken des Node-Spurschreibers (nur Werkzeug, läuft gegen den Node-Worktree @84694cce): leitet jeden Import von
// services/inverter/sungrow.js auf den Wickler um (der selbst die echte Datei mit `?real` lädt) und `node:test` in den
// Testdateien auf die Hülle, die je Test den Namen setzt.
let WRAP = '';
let SHIM = '';
let SUNGROW = '';
let TESTDIR = '';

export async function initialize(data) {
  ({ WRAP, SHIM, SUNGROW, TESTDIR } = data);
}

export async function resolve(specifier, context, next) {
  const parent = context.parentURL || '';
  if (specifier === 'node:test' && parent.startsWith(TESTDIR)) return { url: SHIM, shortCircuit: true };
  if (specifier === 'sg-real-sungrow') return { url: `${SUNGROW}?real`, shortCircuit: true };
  if (specifier === 'sg-mono-clock') return { url: new URL('../mono-clock.js', SUNGROW).href, shortCircuit: true };
  const r = await next(specifier, context);
  if (r.url === SUNGROW && parent !== WRAP) return { ...r, url: WRAP, shortCircuit: true };
  return r;
}
