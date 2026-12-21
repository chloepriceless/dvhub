// Aus dem Stamm des Rust-Repos bei laufendem lokalen P20-Prüfstand mit Node 22 starten.
// Nur lesende Anfragen an die beiden Loopback-Adressen des Prüfstands.
// Der Test vergleicht alle Zeilen einschließlich Mehrfachvorkommen, unabhängig von der Reihenfolge.
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { isDeepStrictEqual } from 'node:util'
const { CFG } = await import(pathToFileURL(resolve('tools/parity/stack.mjs')))

async function laden(port, from, to, limit) {
  const rows = []
  const cursors = new Set()
  const query = new URLSearchParams({ from, to, limit: String(limit) })
  do {
    const response = await fetch('http://127.0.0.1:' + port + '/api/history/raw?' + query, {
      headers: { authorization: 'Bearer ' + CFG.token },
      signal: AbortSignal.timeout(15000), redirect: 'error'
    })
    if (!response.ok) throw new Error('HTTP ' + response.status)
    const page = await response.json()
    if (!page.ok || !Array.isArray(page.rows)) throw new Error('Ungültige Seite')
    rows.push(...page.rows.map(row => JSON.stringify(row)))
    if (!page.next_cursor) return rows.sort()
    if (limit === 10000) throw new Error('Testzeitraum für die Referenz zu groß')
    if (cursors.has(page.next_cursor)) throw new Error('Cursor wiederholt sich')
    cursors.add(page.next_cursor)
    query.set('cursor', page.next_cursor)
  } while (cursors.size < 100)
  throw new Error('Mehr als 100 Seiten im Testzeitraum')
}

for (const [label, port] of [['A', CFG.ports.A.http], ['B', CFG.ports.B.http]]) {
  if (process.argv.includes('--rust-only') && label !== 'B') continue
  for (const [from, to, limits] of [
    ['2026-12-01T00:00:00Z', '2026-12-01T01:00:00Z', [1, 2, 3]],
    ['2026-11-24T00:00:00Z', '2026-12-02T00:00:00Z', [499, 500, 1000]]
  ]) {
    const all = await laden(port, from, to, 10000)
    if (!all.length || !all.some((x,i) => i > 0 && JSON.parse(x)[0] === JSON.parse(all[i-1])[0])) {
      throw new Error('Prüfdaten mit mehreren Signalen je Zeitpunkt fehlen')
    }
    for (const limit of limits) {
      const result = await laden(port, from, to, limit)
      const ok = isDeepStrictEqual(all,result)
      console.log(label, from, 'limit', limit, 'Zeilen', result.length, 'von', all.length, ok ? 'OK' : 'ABWEICHUNG')
      if (!ok) process.exitCode = 1
    }
  }
}
