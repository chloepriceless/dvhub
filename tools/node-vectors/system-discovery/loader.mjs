// Lenkt `multicast-dns` auf den Ersatz um (nur im Generator).
export async function resolve(specifier, context, next) {
  if (specifier === 'multicast-dns') return { url: new URL('./fake-multicast-dns.mjs', import.meta.url).href, shortCircuit: true };
  return next(specifier, context);
}
