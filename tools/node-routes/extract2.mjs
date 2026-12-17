// Routen aus Node @84694cce per AST (acorn aus dem Node-Worktree).
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';
const DIR = process.argv[2];
const require = createRequire(path.join(DIR, 'package.json'));
const acorn = require('acorn');
// kleiner Ersatz für acorn-walk
function kids(n) { const r = []; for (const k of Object.keys(n)) { if (k === 'loc') continue; const v = n[k]; if (Array.isArray(v)) { for (const x of v) if (x && typeof x.type === 'string') r.push(x); } else if (v && typeof v.type === 'string') r.push(v); } return r; }
const walk = {
  full(n, cb) { cb(n); for (const k of kids(n)) walk.full(k, cb); },
  ancestor(n, vis, anc = []) { const a = [...anc, n]; if (vis[n.type]) vis[n.type](n, null, a); for (const k of kids(n)) walk.ancestor(k, vis, a); },
  recursive(n, st, f) { const go = (x) => { if (f[x.type]) f[x.type](x, st, (y) => go(y)); else for (const k of kids(x)) go(k); }; go(n); },
};
const files = ['routes-api.js', ...fs.readdirSync(path.join(DIR, 'routes')).sort().filter(f => f.endsWith('.js')).map(f => `routes/${f}`)];

const isPath = (n) => (n.type === 'MemberExpression' && n.object.type === 'Identifier' && n.object.name === 'url' && n.property.name === 'pathname')
  || (n.type === 'Identifier' && (n.name === 'p' || n.name === 'pathname'));
const isMethod = (n) => (n.type === 'MemberExpression' && n.object.type === 'Identifier' && n.object.name === 'req' && n.property.name === 'method')
  || (n.type === 'Identifier' && n.name === 'method');
const str = (n) => (n.type === 'Literal' && typeof n.value === 'string' ? n.value : null);

function testInfo(test) {
  const exact = []; const prefix = []; const methods = []; const neg = [];
  walk.full(test, (n) => {
    if (n.type === 'BinaryExpression' && (n.operator === '===' || n.operator === '!==')) {
      const [a, b] = [n.left, n.right];
      if (isPath(a) && str(b) != null) (n.operator === '===' ? exact : neg).push(str(b));
      if (isMethod(a) && str(b) != null) methods.push((n.operator === '!==' ? '!' : '') + str(b));
    }
    if (n.type === 'CallExpression' && n.callee.type === 'MemberExpression' && isPath(n.callee.object)
      && n.callee.property.name === 'startsWith' && n.arguments[0] && str(n.arguments[0]) != null) prefix.push(str(n.arguments[0]));
  });
  return { exact, prefix, methods, neg };
}
function calls(node, name) {
  const out = [];
  walk.full(node, (n) => {
    if (n.type === 'CallExpression' && n.callee.type === 'Identifier' && n.callee.name === name) out.push(n);
  });
  return out;
}
const routeIf = (n) => n.type === 'IfStatement' && (() => { const t = testInfo(n.test); return t.exact.length || t.prefix.length; })();

const out = [];
for (const f of files) {
  const src = fs.readFileSync(path.join(DIR, f), 'utf8');
  const ast = acorn.parse(src, { ecmaVersion: 'latest', sourceType: 'module', locations: true });
  walk.ancestor(ast, {
    IfStatement(node, _s, ancestors) {
      if (!routeIf(node)) return;
      const t = testInfo(node.test);
      const anc = ancestors.slice(0, -1).filter(routeIf);
      // eigene Pro-Prüfungen: im Rumpf, aber nicht in tieferen Routen-ifs
      const own = (n) => {
        const res = [];
        walk.recursive(n, null, {
          IfStatement(x, st, c) { if (x !== n && routeIf(x)) return; c(x.test); c(x.consequent); if (x.alternate) c(x.alternate); },
          CallExpression(x, st, c) {
            if (x.callee.type === 'Identifier' && x.callee.name === 'requirePro' && x.arguments[2]) res.push(str(x.arguments[2]) ?? '?');
            if (x.callee.type === 'Identifier') res.push('#' + x.callee.name);
            for (const a of x.arguments) c(a); c(x.callee);
          },
        });
        return res;
      };
      const body = own(node.consequent);
      const ancBody = anc.flatMap((a) => own(a.consequent));
      const all = [...body, ...ancBody];
      out.push({
        file: f, line: node.loc.start.line, ...t,
        anc: anc.map((a) => { const x = testInfo(a.test); return [...x.exact, ...x.prefix.map((p) => p + '*')].join('|'); }),
        pro: [...new Set(all.filter((x) => !x.startsWith('#')))],
        loopback: all.includes('#isLoopbackRequest'),
        uiToken: /ui_token_required|nonceFail\(|csrfFail\(/.test(src.slice(node.consequent.start, node.consequent.end)),
        hasInner: (() => { let y = false; walk.full(node.consequent, (x) => { if (x !== node && routeIf(x)) y = true; }); return y; })(),
      });
    },
  });
}
fs.writeFileSync(process.argv[3], JSON.stringify(out, null, 1));
console.log(out.length, 'Routen-ifs');
