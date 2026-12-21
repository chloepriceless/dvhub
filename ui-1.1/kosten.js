// Die Tagesbilanz und die Stundenmatrix unterscheiden Messlücken von echten Nullwerten.
window.DVhubKosten = {
  anzeigen(el, c) {
    if (!el) return;
    const teile = [];
    if (c.missingSeconds > 0) teile.push(Math.ceil(c.missingSeconds / 60) + ' min ohne Messung');
    if (c.unpricedImportWh > 0) teile.push(Math.ceil(c.unpricedImportWh) + ' Wh Bezug ohne Preis');
    if (c.unpricedExportWh > 0) teile.push(Math.ceil(c.unpricedExportWh) + ' Wh Einspeisung ohne Preis');
    // Lücken bis zu einem Tag sind aus der Leistung davor und danach geschätzt, nicht offen.
    const n = c.estimatedSlots > 0 ? c.estimatedSlots : 0;
    const geschaetzt = n ? n + (n === 1 ? ' Viertelstunde' : ' Viertelstunden') + ' aus der Leistung davor und danach geschätzt' : '';
    const offen = teile.length ? 'Tagesbilanz unvollständig – ' + teile.join(', ') : '';
    el.textContent = offen && geschaetzt ? offen + '; ' + geschaetzt : offen || (geschaetzt ? 'Tagesbilanz: ' + geschaetzt : '');
    el.hidden = !el.textContent;
  },
  preisDaten(matrix) {
    // Ältere Antworten kennen hasData noch nicht.
    return matrix.filter(c => c && c.hasData !== false && Number.isFinite(c.v));
  },
  farbwert(v, domain) {
    const min = domain?.min ?? 0;
    const max = domain?.max ?? 0;
    return max > min ? Math.min(1, Math.max(0, (v - min) / (max - min))) : 0.5;
  },
};
