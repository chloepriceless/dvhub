// Lade-Haken für die Golden-Erzeugung des internen Planers: leitet `import('highs')` aus Node auf spy.mjs um, das den
// echten HiGHS-Löser aufruft und LP-Text, Status, Zielwert und Spaltenwerte in globalThis.__highsLog mitschreibt.
const SPY = new URL('./spy.mjs', import.meta.url).href;
export async function resolve(spec, context, next) {
  if (spec === 'highs') return { url: SPY, shortCircuit: true };
  return next(spec, context);
}
