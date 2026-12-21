// Deterministische Serialisierung für Golden-Vektoren (JSON mit Markierungen).
//
// Alles, was JSON nicht ausdrücken kann, wird als Objekt mit genau einem `$`-Schlüssel geschrieben:
//   undefined → {"$undefined":true}     NaN/±Infinity/-0 → {"$num":"NaN"|"Infinity"|"-Infinity"|"-0"}
//   BigInt → {"$bigint":"123"}          Symbol → {"$symbol":"desc"}
//   Date → {"$date":"ISO"|"Invalid Date"}   Map → {"$map":[[k,v],…]}   Set → {"$set":[…]}
//   RegExp → {"$regexp":"/x/g"}         Fehler → {"$error":{"name","message",…eigene Felder}}
//   Bytes → {"$bytes":"hex","type":"Uint8Array"}   Promise → {"$promise":true}
//   Funktion → {"$fn":"…"} bzw. {"$cb":"…"} (Rückruf des Aufrufers) bzw. {"$ref":n} (früheres Ergebnis)
//   Klasse (kein schlichtes Objekt) → {"$class":"Name","props":{…}}
//   Objekt mit `$`-Schlüssel → {"$object":[[k,v],…]}   Zyklus → {"$cycle":true}   zu tief/groß → {"$trunc":true}
// Ausgabe mit sortierten Schlüsseln (`canonical`), damit Hash und Datei stabil sind.

const OrigDate = Date;
const dateToISO = OrigDate.prototype.toISOString;
const dateGetTime = OrigDate.prototype.getTime;
const objToString = Object.prototype.toString;

export const LIMITS = Object.freeze({ depth: 24, nodes: 20000, bytes: 4096 });

const TYPED = Object.freeze(Object.fromEntries([
  Int8Array, Uint8Array, Uint8ClampedArray, Int16Array, Uint16Array, Int32Array, Uint32Array,
  Float32Array, Float64Array, BigInt64Array, BigUint64Array,
].map((T) => [T.name, T])));

function isPlainObject(v) {
  if (v === null || typeof v !== 'object') return false;
  const p = Object.getPrototypeOf(v);
  return p === Object.prototype || p === null;
}

function ctorName(v) {
  try {
    const c = Object.getPrototypeOf(v)?.constructor;
    return typeof c === 'function' && c.name ? c.name : objToString.call(v).slice(8, -1);
  } catch {
    return 'Object';
  }
}

function hex(u8, max) {
  let s = '';
  const n = Math.min(u8.length, max);
  for (let i = 0; i < n; i++) s += u8[i].toString(16).padStart(2, '0');
  return s;
}

/**
 * Wert kodieren.
 * @param {unknown} value
 * @param {{ fn?: (f: Function, path: string) => object|null, ref?: (o: object) => number|null,
 *           flag?: (what: string) => void }} [hooks]
 *   fn: Etikett für Funktionen (null = {"$fn":name}); ref: Kennung für schon bekannte Objekte (Sitzungs-Ergebnisse);
 *   flag: meldet Auffälligkeiten (truncated, cycle, opaque).
 */
export function encode(value, hooks = {}) {
  let nodes = 0;
  const stack = new Set();
  const flag = hooks.flag || (() => {});

  function enc(v, depth, path) {
    nodes += 1;
    if (nodes > LIMITS.nodes || depth > LIMITS.depth) {
      flag('truncated');
      return { $trunc: true };
    }
    if (hooks.ref && v !== null && (typeof v === 'object' || typeof v === 'function')) {
      const r = hooks.ref(v);
      if (r != null) return { $ref: r };
    }
    switch (typeof v) {
      case 'undefined':
        return { $undefined: true };
      case 'boolean':
      case 'string':
        return v;
      case 'number':
        if (Number.isNaN(v)) return { $num: 'NaN' };
        if (v === Infinity) return { $num: 'Infinity' };
        if (v === -Infinity) return { $num: '-Infinity' };
        if (v === 0 && 1 / v < 0) return { $num: '-0' };
        return v;
      case 'bigint':
        return { $bigint: v.toString() };
      case 'symbol':
        return { $symbol: v.description ?? '' };
      case 'function': {
        const lab = hooks.fn ? hooks.fn(v, path) : null;
        return lab || { $fn: v.name || 'anonymous' };
      }
      default:
        break;
    }
    if (v === null) return null;
    if (stack.has(v)) {
      flag('cycle');
      return { $cycle: true };
    }
    stack.add(v);
    try {
      return encObject(v, depth, path);
    } finally {
      stack.delete(v);
    }
  }

  function encObject(v, depth, path) {
    if (Array.isArray(v)) {
      const out = new Array(v.length);
      for (let i = 0; i < v.length; i++) out[i] = enc(v[i], depth + 1, `${path}[${i}]`);
      return out;
    }
    if (v instanceof OrigDate) {
      const t = dateGetTime.call(v);
      return { $date: Number.isNaN(t) ? 'Invalid Date' : dateToISO.call(v) };
    }
    if (v instanceof Map) {
      const out = [];
      let i = 0;
      for (const [k, x] of v) {
        out.push([enc(k, depth + 1, `${path}<k${i}>`), enc(x, depth + 1, `${path}<v${i}>`)]);
        i += 1;
      }
      return { $map: out };
    }
    if (v instanceof Set) {
      const out = [];
      let i = 0;
      for (const x of v) out.push(enc(x, depth + 1, `${path}<${i++}>`));
      return { $set: out };
    }
    if (v instanceof RegExp) return { $regexp: String(v) };
    if (v instanceof Error) {
      const e = { name: safeGet(v, 'name'), message: safeGet(v, 'message') };
      for (const k of Object.keys(v)) if (k !== 'name' && k !== 'message' && k !== 'stack') e[k] = enc(safeGet(v, k), depth + 1, `${path}.${k}`);
      if (Object.hasOwn(v, 'cause')) e.cause = enc(v.cause, depth + 1, `${path}.cause`);
      return { $error: e };
    }
    if (ArrayBuffer.isView(v)) {
      const u8 = new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
      if (u8.length > LIMITS.bytes) flag('truncated');
      return { $bytes: hex(u8, LIMITS.bytes), type: ctorName(v) };
    }
    if (v instanceof ArrayBuffer) {
      if (v.byteLength > LIMITS.bytes) flag('truncated');
      return { $bytes: hex(new Uint8Array(v), LIMITS.bytes), type: 'ArrayBuffer' };
    }
    if (typeof v.then === 'function' && v instanceof Promise) return { $promise: true };
    if (v instanceof WeakMap || v instanceof WeakSet || v instanceof WeakRef) return { $class: ctorName(v), props: {} };
    const keys = Object.keys(v);
    const props = Object.create(null); // auch ein Schlüssel `__proto__` bleibt eine eigene Eigenschaft
    let dollar = false;
    for (const k of keys) {
      if (k.startsWith('$')) dollar = true;
      props[k] = enc(safeGet(v, k), depth + 1, `${path}.${k}`);
    }
    if (!isPlainObject(v)) {
      flag('opaque');
      return { $class: ctorName(v), props: dollar ? { $object: Object.entries(props) } : props };
    }
    return dollar ? { $object: Object.entries(props) } : props;
  }

  return enc(value, 0, '');
}

function safeGet(o, k) {
  try {
    return o[k];
  } catch {
    return { $throwingGetter: true };
  }
}

/** JSON mit sortierten Schlüsseln (auf jeder Ebene), für Hash und Datei. */
export function canonical(v) {
  if (Array.isArray(v)) return `[${v.map(canonical).join(',')}]`;
  if (v !== null && typeof v === 'object') {
    const ks = Object.keys(v).sort();
    return `{${ks.map((k) => `${JSON.stringify(k)}:${canonical(v[k])}`).join(',')}}`;
  }
  return JSON.stringify(v);
}

/**
 * Kodierten Wert zurück in einen JS-Wert (für den Node-Abspieler).
 * @param {unknown} v
 * @param {{ fn?: (tag: object) => unknown, ref?: (n: number) => unknown }} [hooks]
 */
export function decode(v, hooks = {}) {
  if (Array.isArray(v)) return v.map((x) => decode(x, hooks));
  if (v === null || typeof v !== 'object') return v;
  const ks = Object.keys(v);
  if (ks.length >= 1 && ks[0].startsWith('$')) {
    const t = ks.find((k) => k.startsWith('$'));
    switch (t) {
      case '$undefined':
        return undefined;
      case '$num':
        return v.$num === '-0' ? -0 : Number(v.$num);
      case '$bigint':
        return BigInt(v.$bigint);
      case '$symbol':
        return Symbol(v.$symbol);
      case '$date':
        return new OrigDate(v.$date === 'Invalid Date' ? NaN : v.$date);
      case '$map':
        return new Map(v.$map.map(([k, x]) => [decode(k, hooks), decode(x, hooks)]));
      case '$set':
        return new Set(v.$set.map((x) => decode(x, hooks)));
      case '$regexp': {
        const m = /^\/(.*)\/([a-z]*)$/s.exec(v.$regexp);
        return m ? new RegExp(m[1], m[2]) : new RegExp(v.$regexp);
      }
      case '$error': {
        const { name, message, cause, ...rest } = v.$error;
        const e = new Error(message);
        if (name !== undefined) Object.defineProperty(e, 'name', { value: name, writable: true, configurable: true, enumerable: false });
        for (const [k, x] of Object.entries(rest)) e[k] = decode(x, hooks);
        if (cause !== undefined) e.cause = decode(cause, hooks);
        return e;
      }
      case '$bytes': {
        const u8 = Uint8Array.from(v.$bytes.match(/../g) || [], (h) => parseInt(h, 16));
        if (v.type === 'Buffer') return Buffer.from(u8);
        if (v.type === 'ArrayBuffer') return u8.buffer;
        if (v.type === 'DataView') return new DataView(u8.buffer);
        const T = TYPED[v.type];
        return T && u8.byteLength % T.BYTES_PER_ELEMENT === 0 ? new T(u8.buffer) : u8;
      }
      case '$object':
        return Object.fromEntries(v.$object.map(([k, x]) => [k, decode(x, hooks)]));
      case '$fn':
      case '$cb':
        return hooks.fn ? hooks.fn(v) : () => undefined;
      case '$ref':
        return hooks.ref ? hooks.ref(v.$ref) : undefined;
      case '$class':
        return decode(v.props, hooks);
      default:
        break;
    }
  }
  const out = {};
  for (const k of ks) {
    const x = decode(v[k], hooks);
    if (k === '__proto__') Object.defineProperty(out, k, { value: x, enumerable: true, writable: true, configurable: true });
    else out[k] = x;
  }
  return out;
}
