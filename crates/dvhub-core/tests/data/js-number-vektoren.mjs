// Vektoren: f64 (Bitmuster hex) → JSON.stringify(x) aus Node 22 (V8 Number::toString), WUNSCH-P13-7.
const fixed = [0, -0, 1, -1, 101, 101.5, 0.1, 0.2, 0.1 + 0.2, 1 / 3, 2 / 3, 100, 1e20, 1e21, 1.5e21, 123456789012345680000,
  1e-6, 1e-7, 1.5e-7, 0.000001234, 5e-324, Number.MIN_VALUE, Number.MAX_VALUE, Number.MAX_SAFE_INTEGER,
  Number.MAX_SAFE_INTEGER + 2, 2 ** 53, 2 ** 64, 2 ** 70, -1e21, -123.456, 9007199254740993, 4.35, 0.5, 1e300, 1e-300,
  23.999999999999996, 1234.5678, 3.0e15, 12345678901234567890, 1e16, 1.7976931348623157e308, 2.2250738585072014e-308];
let s = 42n;
const rnd = () => { s = (s * 6364136223846793005n + 1442695040888963407n) & ((1n << 64n) - 1n); return s; };
const buf = new DataView(new ArrayBuffer(8));
const cases = [];
const push = (x) => { buf.setFloat64(0, x); cases.push([buf.getBigUint64(0).toString(16).padStart(16, '0'), JSON.stringify(x)]); };
for (const x of fixed) push(x);
for (let i = 0; i < 3000; i++) { buf.setBigUint64(0, rnd()); const x = buf.getFloat64(0); if (Number.isFinite(x)) push(x); }
for (let e = -30; e <= 30; e++) for (const m of [1, 1.25, 3.3333333333333335, 9.999999999999998, 7]) { push(m * 10 ** e); push(-m * 10 ** e); }
for (let i = 0; i < 500; i++) { const r = Number(rnd() % 100000000n) / 100; push(r); push(Math.round(r)); }
console.log(JSON.stringify({ quelle: `Node ${process.version} JSON.stringify`, faelle: cases }));
