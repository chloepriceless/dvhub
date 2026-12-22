// tools/parity/lib/compare.mjs — Antworten zweier Instanzen vergleichen (Status, Kopfzeilen, JSON-Struktur und Werte).
//
// Reine Funktionen, ohne Netz; Tests in tools/parity/test/compare.test.mjs.
//
// Toleranzregeln (toleranzen.json, `regeln`): { route, pfad, art, wert?, muster?, grund }
//   route  Glob über "METHODE /pfad" oder "METHODE /pfad?query" ("*" = alle Routen, "GET /api/history/*")
//   pfad   JSON-Pfad, Punkt-getrennt: "a.b.0.c"; "*" = genau ein Segment (Schlüssel oder Index), "**" = beliebig viele,
//          Glob im Segment ("*At", "_*"). Sonderpfade: "$status", "$kopf.<name>", "$text" (Nicht-JSON-Körper).
//   art    ignorieren | typ (nur gleicher JSON-Typ) | abs (|Δ| ≤ wert) | rel (|Δ| ≤ wert·max(|a|,|b|)) |
//          zeit (Epoch-ms oder ISO-Zeit, |Δ| ≤ wert ms, Standard zeitfensterMs) | muster (beide Strings passen auf muster) |
//          menge (Array ohne Reihenfolge) | streng (keine Auto-Zeittoleranz unterhalb dieses Pfads) |
//          zeilen-menge (nur "$text": Zeilenfolge egal, nach text-ersetzen sortiert verglichen) |
//          text-ersetzen (nur "$text": Regex muster (flags) in beiden Körpern durch ersatz, Standard "<…>", ersetzen)
//   grund  Pflicht: warum die Abweichung zulässig ist.
// Die ERSTE passende Regel gilt (Reihenfolge in der Datei). Ohne Regel werden Epoch-ms-Zahlen und ISO-Zeitstrings
// innerhalb von `standard.zeitfensterMs` als „toleriert (zeit-auto)“ gezählt – sichtbar im Bericht, abschaltbar mit `streng`.

export const EPOCH_MS_MIN = 1.6e12; // 2020-09
export const EPOCH_MS_MAX = 2.2e12; // 2039-09
const ISO_RE = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2}(\.\d+)?)?(Z|[+-]\d{2}:?\d{2})$/;

export function globToRegExp(glob) {
  const esc = glob.replace(/[.+^${}()|[\]\\]/g, '\\$&').replace(/\?/g, '\\?').replace(/\*/g, '.*');
  return new RegExp(`^${esc}$`);
}

/** Pfadmuster "a.*.b" → Segmentliste. */
export function parsePattern(p) {
  return p === '' ? [] : p.split('.');
}

/** Passt das Muster (Segmentliste) auf den Pfad (Segmentliste aus Strings)? */
export function matchPath(pat, segs, i = 0, j = 0) {
  if (i === pat.length) return j === segs.length;
  if (pat[i] === '**') {
    for (let k = j; k <= segs.length; k++) if (matchPath(pat, segs, i + 1, k)) return true;
    return false;
  }
  if (j === segs.length) return false;
  const p = pat[i];
  const ok = p === '*' || p === '[]' ? true : p.includes('*') ? globToRegExp(p).test(segs[j]) : p === segs[j];
  return ok && matchPath(pat, segs, i + 1, j + 1);
}

export function compileRules(doc = {}) {
  const regeln = (doc.regeln || []).map((r, idx) => {
    if (!r.grund) throw new Error(`Toleranzregel #${idx} ohne grund: ${JSON.stringify(r)}`);
    if (!['ignorieren', 'typ', 'abs', 'rel', 'zeit', 'muster', 'menge', 'streng', 'text-ersetzen', 'zeilen-menge'].includes(r.art)) {
      throw new Error(`Toleranzregel #${idx}: unbekannte art ${r.art}`);
    }
    return { ...r, idx, routeRe: globToRegExp(r.route || '*'), pat: parsePattern(r.pfad || ''), re: r.muster ? new RegExp(r.muster, r.flags || 'g') : null };
  });
  return { regeln, zeitfensterMs: doc.standard?.zeitfensterMs ?? 120_000, kopfzeilen: doc.standard?.kopfzeilen ?? ['content-type'] };
}

/** Regeln, die für eine Anfrage gelten (Route ohne oder mit Query). */
export function rulesFor(compiled, routeKey, fullKey = routeKey) {
  return compiled.regeln.filter((r) => r.routeRe.test(routeKey) || r.routeRe.test(fullKey));
}

const typeOf = (v) => (v === null ? 'null' : Array.isArray(v) ? 'array' : typeof v);
const isEpochMs = (v) => typeof v === 'number' && Number.isFinite(v) && v >= EPOCH_MS_MIN && v <= EPOCH_MS_MAX;
const isoMs = (v) => (typeof v === 'string' && ISO_RE.test(v) ? Date.parse(v) : NaN);
const ZEIT_IM_TEXT = /\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})|\b1[6-9]\d{11}\b|\b2[01]\d{11}\b/g;
/** Unterscheiden sich zwei Texte nur in eingebetteten Zeitstempeln (ISO oder Epoch-ms) innerhalb des Fensters? */
export function nurZeitImText(a, b, fensterMs) {
  const za = a.match(ZEIT_IM_TEXT) || [];
  const zb = b.match(ZEIT_IM_TEXT) || [];
  if (!za.length || za.length !== zb.length) return false;
  if (a.replace(ZEIT_IM_TEXT, "§") !== b.replace(ZEIT_IM_TEXT, "§")) return false;
  const ms = (x) => (/^\d+$/.test(x) ? Number(x) : Date.parse(x));
  return za.every((x, i) => Math.abs(ms(x) - ms(zb[i])) <= fensterMs);
}

const short = (v) => {
  const s = JSON.stringify(v);
  return s === undefined ? 'undefined' : s.length > 160 ? `${s.slice(0, 157)}…` : s;
};
const canon = (v) => JSON.stringify(v, (_k, x) => (x && typeof x === 'object' && !Array.isArray(x) ? Object.fromEntries(Object.keys(x).sort().map((k) => [k, x[k]])) : x));

function ruleAt(rules, segs) {
  return rules.find((r) => r.art !== 'text-ersetzen' && r.art !== 'zeilen-menge' && !r.pfad.startsWith('$') && matchPath(r.pat, segs)) || null;
}
function strictAt(rules, segs) {
  return rules.some((r) => r.art === 'streng' && segs.length >= r.pat.length && matchPath([...r.pat, '**'], segs));
}

/**
 * Zwei JSON-Werte vergleichen. Rückgabe: Liste von Unterschieden
 * { pfad, art: wert|typ|fehlt-in-a|fehlt-in-b|laenge, a, b, toleriert, regel }.
 */
export function compareJson(a, b, rules, { zeitfensterMs = 120_000 } = {}, segs = [], out = []) {
  const rule = ruleAt(rules, segs);
  const pfad = segs.join('.') || '(Wurzel)';
  const push = (art, tol, regel) => out.push({ pfad, art, a: short(a), b: short(b), toleriert: tol, regel });
  if (rule?.art === 'ignorieren') return out;
  const ta = typeOf(a);
  const tb = typeOf(b);
  if (ta !== tb) { push('typ', false, null); return out; }
  if (rule?.art === 'typ') {
    if (canon(a) !== canon(b)) push('wert', true, `typ: ${rule.grund}`);
    return out;
  }
  if (ta === 'number') {
    if (a === b || (Number.isNaN(a) && Number.isNaN(b))) return out;
    const d = Math.abs(a - b);
    if (rule?.art === 'abs') return d <= rule.wert ? (push('wert', true, `abs ${rule.wert}: ${rule.grund}`), out) : (push('wert', false, `abs ${rule.wert} überschritten`), out);
    if (rule?.art === 'rel') {
      const lim = rule.wert * Math.max(Math.abs(a), Math.abs(b));
      return d <= lim ? (push('wert', true, `rel ${rule.wert}: ${rule.grund}`), out) : (push('wert', false, `rel ${rule.wert} überschritten`), out);
    }
    if (rule?.art === 'zeit') {
      const w = rule.wert ?? zeitfensterMs;
      return d <= w ? (push('wert', true, `zeit ${w} ms: ${rule.grund}`), out) : (push('wert', false, `zeit ${w} ms überschritten`), out);
    }
    if (!rule && isEpochMs(a) && isEpochMs(b) && d <= zeitfensterMs && !strictAt(rules, segs)) { push('wert', true, 'zeit-auto'); return out; }
    push('wert', false, null);
    return out;
  }
  if (ta === 'string') {
    if (a === b) return out;
    if (rule?.art === 'muster') {
      const re = new RegExp(rule.muster);
      return re.test(a) && re.test(b) ? (push('wert', true, `muster: ${rule.grund}`), out) : (push('wert', false, `muster ${rule.muster} verletzt`), out);
    }
    const ia = isoMs(a);
    const ib = isoMs(b);
    if (rule?.art === 'zeit' && !Number.isNaN(ia) && !Number.isNaN(ib)) {
      const w = rule.wert ?? zeitfensterMs;
      return Math.abs(ia - ib) <= w ? (push('wert', true, `zeit ${w} ms: ${rule.grund}`), out) : (push('wert', false, `zeit ${w} ms überschritten`), out);
    }
    if (!rule && !Number.isNaN(ia) && !Number.isNaN(ib) && Math.abs(ia - ib) <= zeitfensterMs && !strictAt(rules, segs)) { push('wert', true, 'zeit-auto'); return out; }
    if (!rule && !strictAt(rules, segs) && nurZeitImText(a, b, zeitfensterMs)) { push('wert', true, 'zeit-auto-text'); return out; }
    push('wert', false, null);
    return out;
  }
  if (ta === 'boolean' || ta === 'null') {
    if (a !== b) push('wert', false, null);
    return out;
  }
  if (ta === 'array') {
    let xa = a;
    let xb = b;
    if (rule?.art === 'menge') {
      xa = [...a].sort((p, q) => canon(p).localeCompare(canon(q)));
      xb = [...b].sort((p, q) => canon(p).localeCompare(canon(q)));
    }
    if (xa.length !== xb.length) out.push({ pfad, art: 'laenge', a: `${xa.length} Elemente`, b: `${xb.length} Elemente`, toleriert: false, regel: null });
    const n = Math.min(xa.length, xb.length);
    for (let k = 0; k < n; k++) compareJson(xa[k], xb[k], rules, { zeitfensterMs }, [...segs, String(k)], out);
    return out;
  }
  // Objekt: Reihenfolge der Schlüssel zählt nicht, fehlende Schlüssel schon (fehlend ≠ null).
  const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
  for (const k of keys) {
    const child = [...segs, k];
    const inA = Object.hasOwn(a, k);
    const inB = Object.hasOwn(b, k);
    if (inA && inB) { compareJson(a[k], b[k], rules, { zeitfensterMs }, child, out); continue; }
    const r = ruleAt(rules, child);
    if (r?.art === 'ignorieren') continue;
    out.push({ pfad: child.join('.'), art: inA ? 'fehlt-in-b' : 'fehlt-in-a', a: inA ? short(a[k]) : '–', b: inB ? short(b[k]) : '–', toleriert: false, regel: null });
  }
  return out;
}

/** Instanzeigene Zeichenketten (Rig-Pfad, DB-Name) im Körper durch Platzhalter ersetzen (nur Text-/JSON-Körper). */
export function normalize(resp, pairs = []) {
  const ct = resp.headers["content-type"] || "";
  if (!pairs.length || !(/json/i.test(ct) || /^text\//i.test(ct) || /csv|javascript/i.test(ct))) return resp;
  let t = resp.body.toString("utf8");
  for (const [von, nach] of pairs) t = t.split(von).join(nach);
  return { ...resp, body: Buffer.from(t, "utf8") };
}

const isJsonType = (ct) => /\bjson\b/i.test(ct || '');
const isTextType = (ct) => /^text\/|javascript|xml|csv|svg/i.test(ct || '');

/**
 * Zwei HTTP-Antworten vergleichen.
 * resp = { status, headers: {name: value} (klein geschrieben), body: Buffer }
 * Rückgabe: { urteil: gleich|toleriert|abweichend, unterschiede: [...] }
 */
export function compareResponses(ra, rb, compiled, routeKey, fullKey = routeKey, norm = null) {
  if (norm) { ra = normalize(ra, norm.a); rb = normalize(rb, norm.b); }
  const rules = rulesFor(compiled, routeKey, fullKey);
  const diffs = [];
  const special = (name) => rules.find((r) => r.pfad === name) || null;
  if (ra.status !== rb.status) {
    const r = special('$status');
    if (r?.art !== 'ignorieren') diffs.push({ pfad: '$status', art: 'status', a: String(ra.status), b: String(rb.status), toleriert: false, regel: null });
  }
  for (const h of compiled.kopfzeilen) {
    const va = ra.headers[h] ?? null;
    const vb = rb.headers[h] ?? null;
    if (va === vb) continue;
    const r = special(`$kopf.${h}`);
    if (r?.art === 'ignorieren') continue;
    if (r?.art === 'muster' && va !== null && vb !== null && new RegExp(r.muster).test(va) && new RegExp(r.muster).test(vb)) {
      diffs.push({ pfad: `$kopf.${h}`, art: 'kopf', a: va, b: vb, toleriert: true, regel: `muster: ${r.grund}` });
      continue;
    }
    diffs.push({ pfad: `$kopf.${h}`, art: 'kopf', a: String(va), b: String(vb), toleriert: false, regel: null });
  }
  const cta = ra.headers['content-type'] || '';
  const ctb = rb.headers['content-type'] || '';
  let ja;
  let jb;
  let parsed = false;
  if (isJsonType(cta) && isJsonType(ctb)) {
    try { ja = JSON.parse(ra.body.toString('utf8')); jb = JSON.parse(rb.body.toString('utf8')); parsed = true; } catch { parsed = false; }
  }
  if (parsed) {
    compareJson(ja, jb, rules, { zeitfensterMs: compiled.zeitfensterMs }, [], diffs);
  } else if (isTextType(cta) && isTextType(ctb) || (!cta && !ctb) || (isJsonType(cta) && isJsonType(ctb))) {
    let ta = ra.body.toString('utf8');
    let tb = rb.body.toString('utf8');
    const textRule = special('$text');
    if (textRule?.art !== 'ignorieren') {
      for (const r of rules.filter((x) => x.art === 'text-ersetzen')) { ta = ta.replace(r.re, r.ersatz ?? '<…>'); tb = tb.replace(r.re, r.ersatz ?? '<…>'); }
      if (rules.some((x) => x.art === 'zeilen-menge' && x.pfad === '$text')) { ta = ta.split('\n').sort().join('\n'); tb = tb.split('\n').sort().join('\n'); }
      const la = ta.split('\n');
      const lb = tb.split('\n');
      const nurZeit = ta !== tb && la.length === lb.length && la.every((x, i) => x === lb[i] || nurZeitImText(x, lb[i], compiled.zeitfensterMs));
      if (nurZeit) {
        diffs.push({ pfad: '$text', art: 'text', a: '…', b: '…', toleriert: true, regel: 'zeit-auto-text' });
      } else if (ta !== tb) {
        let k = 0;
        while (k < la.length && k < lb.length && la[k] === lb[k]) k++;
        diffs.push({ pfad: `$text:Zeile ${k + 1}`, art: 'text', a: short(la[k] ?? '(Ende)'), b: short(lb[k] ?? '(Ende)'), toleriert: false, regel: null });
      } else if (rules.some((x) => x.art === 'text-ersetzen' || x.art === 'zeilen-menge') && ra.body.toString('utf8') !== rb.body.toString('utf8')) {
        diffs.push({ pfad: '$text', art: 'text', a: '…', b: '…', toleriert: true, regel: 'text-ersetzen' });
      }
    }
  } else if (Buffer.compare(ra.body, rb.body) !== 0) {
    const r = special('$text');
    if (r?.art !== 'ignorieren') diffs.push({ pfad: '$bytes', art: 'bytes', a: `${ra.body.length} B`, b: `${rb.body.length} B`, toleriert: false, regel: null });
  }
  const urteil = diffs.some((d) => !d.toleriert) ? 'abweichend' : diffs.length ? 'toleriert' : 'gleich';
  return { urteil, unterschiede: diffs };
}
