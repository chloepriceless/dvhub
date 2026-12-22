// Loader-Hooks (eigener Thread, über module.register aus register.mjs). Ersetzt jedes gewählte DVhub-Modul durch eine
// Hülle:
//   import * as __vecNs from "<original>?vec-orig";
//   export * from "<original>?vec-orig";          // Konstanten, Klassen, Re-Exporte unverändert (live)
//   export function f(...a) { return __vecCall("<modul>", "f", __vecNs.f, this, a, new.target); }
// Eigene Exporte gehen vor `export *` (ECMAScript), deshalb überdecken die Hüllen-Funktionen die Originale. Das
// Original bleibt eine einzige Instanz (Modul-Zustand wie ohne Hook). Welche Exporte Funktionen sind, liest acorn aus
// dem Quelltext (aus node_modules des DVhub-Stands; ohne acorn wird nichts umhüllt).

import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ORIG = 'vec-orig';
let cfg = null;
let acorn = null;
const byPath = new Map(); // echter Pfad → Modul-Kennung

export async function initialize(data) {
  cfg = data;
  const root = fs.realpathSync(data.dvhubDir);
  for (const id of data.modules) {
    try {
      byPath.set(fs.realpathSync(path.join(root, id)), id);
    } catch {
      /* Modul fehlt an diesem Stand — der Läufer meldet es */
    }
  }
  acorn = loadAcorn(data.acornFrom || root);
}

/** acorn aus node_modules eines Ordners (DVhub bringt es über eslint mit). */
export function loadAcorn(dir) {
  try {
    return createRequire(path.join(fs.realpathSync(dir), 'package.json'))('acorn');
  } catch {
    return null;
  }
}

/** Für die Selbstprüfung: acorn direkt setzen. */
export function _setAcorn(a) {
  acorn = a;
}

function isFnNode(n) {
  return Boolean(n) && (n.type === 'ArrowFunctionExpression' || (n.type === 'FunctionExpression' && !n.generator));
}

/** Namen der Funktions-Exporte (ohne Re-Exporte aus anderen Dateien) und Art des Default-Exports. */
export function exportedFunctions(src) {
  const ast = acorn.parse(src, { ecmaVersion: 'latest', sourceType: 'module' });
  const localFns = new Set();
  for (const n of ast.body) {
    const d = n.type === 'ExportNamedDeclaration' || n.type === 'ExportDefaultDeclaration' ? n.declaration : n;
    if (!d) continue;
    if (d.type === 'FunctionDeclaration' && !d.generator && d.id) localFns.add(d.id.name);
    if (d.type === 'VariableDeclaration') {
      for (const v of d.declarations) if (v.id.type === 'Identifier' && isFnNode(v.init)) localFns.add(v.id.name);
    }
  }
  const names = new Set();
  let defaultKind = null; // null | 'fn' | 'value'
  for (const n of ast.body) {
    if (n.type === 'ExportNamedDeclaration' && !n.source) {
      const d = n.declaration;
      if (d?.type === 'FunctionDeclaration' && !d.generator) names.add(d.id.name);
      if (d?.type === 'VariableDeclaration') {
        for (const v of d.declarations) if (v.id.type === 'Identifier' && isFnNode(v.init)) names.add(v.id.name);
      }
      for (const s of n.specifiers || []) {
        if (s.local.type !== 'Identifier' || s.exported.type !== 'Identifier') continue;
        if (!localFns.has(s.local.name)) continue;
        if (s.exported.name === 'default') defaultKind = 'fn';
        else names.add(s.exported.name);
      }
    } else if (n.type === 'ExportDefaultDeclaration') {
      const d = n.declaration;
      defaultKind = (d.type === 'FunctionDeclaration' && !d.generator) || isFnNode(d) || (d.type === 'Identifier' && localFns.has(d.name)) ? 'fn' : 'value';
    } else if (n.type === 'ExportNamedDeclaration' && n.source) {
      for (const s of n.specifiers || []) if (s.exported?.name === 'default') defaultKind = 'value';
    }
  }
  return { names: [...names].sort(), defaultKind };
}

export function wrapperSource(id, origUrl, { names, defaultKind }, runtimeUrl) {
  const q = JSON.stringify;
  const L = [
    `import * as __vecNs from ${q(origUrl)};`,
    `export * from ${q(origUrl)};`,
    `import { __vecCall, __vecRegister } from ${q(runtimeUrl)};`,
  ];
  for (const n of names) {
    L.push(`export function ${n}(...a) { return __vecCall(${q(id)}, ${q(n)}, __vecNs.${n}, this, a, new.target); }`);
  }
  const reg = [...names];
  if (defaultKind === 'fn') {
    L.push(`export default function __vecDefault(...a) { return __vecCall(${q(id)}, "default", __vecNs.default, this, a, new.target); }`);
    reg.push('default: __vecDefault');
  } else if (defaultKind === 'value') {
    L.push(`export { default } from ${q(origUrl)};`);
  }
  L.push(`__vecRegister(${q(id)}, __vecNs, { ${reg.join(', ')} });`);
  return `${L.join('\n')}\n`;
}

export async function load(url, context, nextLoad) {
  if (!cfg || !acorn || !url.startsWith('file:')) return nextLoad(url, context);
  const u = new URL(url);
  if (u.searchParams.has(ORIG)) return nextLoad(url, context);
  let real;
  try {
    real = fs.realpathSync(fileURLToPath(u));
  } catch {
    return nextLoad(url, context);
  }
  const id = byPath.get(real);
  if (!id) return nextLoad(url, context);
  const orig = await nextLoad(url, context);
  if (orig.format !== 'module') return orig;
  const src = typeof orig.source === 'string' ? orig.source : Buffer.from(orig.source).toString('utf8');
  let info;
  try {
    info = exportedFunctions(src);
  } catch {
    return orig; // nicht lesbar → unverändert
  }
  const skip = new Set(cfg.exclude?.[id] || []);
  info = { ...info, names: info.names.filter((n) => !skip.has(n)) };
  u.searchParams.append(ORIG, '1');
  return { format: 'module', shortCircuit: true, source: wrapperSource(id, u.href, info, cfg.runtimeUrl) };
}
