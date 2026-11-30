// Nachgebildeter Deye SUN-…SG04LP3 auf Registerebene — für test/deye-nodered-flow.test.js.
// Verhalten des Fernsteuer-Blocks nach den Gerätetests in davidrapan/ha-solarman#978 (23./24.11.2026), dem
// übersetzten Deye-EMS-Dokument und den Messbildern im Akkudoktor-Forum (Thema 38182):
//  - vor dem ersten Gebrauch lesen 1100–1115 als 65535
//  - der Watchdog zählt nur nach 1100=0 → 1101=s → 1100=1; nur ein Schreiben auf 1101 frischt ihn auf
//  - läuft er ab, setzt das Gerät 1100=0 und 1101=65535
//  - 1104=1 Akku (1105=2 Leistung, 5 Leistung+SoC), 1109 + = Entladen; 1104=2 Netz, 1111 + = Bezug, PV wird gedrosselt
// Kein Ersatz für ein echtes Gerät.

const u16 = (v) => Math.round(v) & 0xffff;
const s16 = (v) => (v > 32767 ? v - 65536 : v);
const klemm = (v, a, b) => Math.min(Math.max(v, a), b);

export class DeyeSim {
  constructor(o = {}) {
    Object.assign(this, {
      typ: 0x0500, nenn: 12000, soc: 50, last: 600, pv: 0, kwh: 15, bmsLaden: 10000, bmsEntladen: 10000,
      ct: true, fern: true, wacheGeht: true, gedreht: false, rauschen: true, verzug: 1, acPv: 0,
      nativ: 0, // Netzbezug, den der Deye ohne Fernsteuerung hält (W)
      totband: 0, // Netzleistung bis zu diesem Wert wird als genau 0 gemeldet (W)
      zusatzNetz: 0, zusatzAkku: 0, // Netz- bzw. Akkuwert zusätzlich älter (s)
      wirkung: 1, versatzAkku: 0, // Wandlung Akku ↔ Haus, Messfehler des Akkuwerts (W)
    }, o);
    this.r = new Map();
    for (let i = 1100; i <= 1121; i++) this.r.set(i, 65535);
    this.akku = 0; this.pvIst = 0; this.netz = 0; this.n = 0;
    this.wacheZaehlt = false; this.wacheNeu = false;
    this.schreibzugriffe = []; this.energieEin = 0; this.energieAus = 0; this.puffer = [];
    for (let i = 0; i < 5; i++) this.schritt();
  }

  get fernAn() { return this.r.get(1100) === 1; }

  /** Eine Sekunde weiter. */
  schritt() {
    this.n += 1;
    if (this.fernAn && this.wacheZaehlt) {
      const rest = this.r.get(1101) - 1;
      this.r.set(1101, rest);
      if (rest <= 0) { this.r.set(1100, 0); this.r.set(1101, 65535); this.wacheZaehlt = false; }
    }
    const darfLaden = this.soc >= 100 ? 0 : this.bmsLaden;
    const darfEntladen = this.soc <= 0 ? 0 : this.bmsEntladen;
    let pv = Math.min(this.pv, this.nenn * 1.3);
    let soll; // + = Entladen
    const haus = this.last - this.acPv;
    if (!this.fernAn) soll = haus - pv - this.nativ; // Eigenverbrauch, Überschuss darf ins Netz
    else if (this.r.get(1104) === 1) {
      const p = (s16(this.r.get(1109)) * this.nenn) / 1000;
      const ziel = this.r.get(1110) / 10;
      soll = this.gedreht ? -p : p;
      if (this.r.get(1105) === 5 && ((p > 0 && this.soc <= ziel) || (p < 0 && this.soc >= ziel))) soll = 0;
    } else {
      const netzSoll = (s16(this.r.get(1111)) * this.nenn) / 1000;
      soll = haus - pv - netzSoll;
      const geht = klemm(soll, -darfLaden, darfEntladen);
      if (geht > soll) pv = Math.max(0, pv - (geht - soll)); // Akku nimmt nicht genug: PV drosseln
    }
    soll = klemm(soll, -darfLaden, darfEntladen);
    this.akku += (soll - this.akku) * 0.7;
    if (Math.abs(soll - this.akku) < 5) this.akku = soll;
    this.akku = klemm(this.akku, -darfLaden, darfEntladen);
    this.pvIst = pv;
    this.netz = haus - pv - (this.akku > 0 ? this.akku * this.wirkung : this.akku / this.wirkung);
    this.soc = klemm(this.soc - (this.akku / 3600 / 1000 / this.kwh) * 100, 0, 100);
    if (this.netz > 0) this.energieEin += this.netz / 3600; else this.energieAus -= this.netz / 3600;
    const z = this.rauschen ? ((this.n * 7) % 5) - 2 : 0;
    const gemeldet = Math.abs(this.netz) <= this.totband ? 0 : this.netz + z;
    this.puffer.push({ akku: this.akku, pv: this.pvIst, netz: this.totband ? gemeldet : this.netz + z, last: this.last });
    while (this.puffer.length > 20) this.puffer.shift();
    const vor = (sek) => this.puffer[Math.max(0, this.puffer.length - 1 - sek)];
    const m = { ...vor(this.verzug), netz: vor(this.verzug + this.zusatzNetz).netz, akku: vor(this.verzug + this.zusatzAkku).akku + this.versatzAkku };
    const f = this.typ === 0x0500 ? 1 : 10;
    const setze = (a, v) => this.r.set(a, u16(v));
    setze(0, this.typ); setze(20, (this.nenn * 10) & 0xffff); setze(21, Math.floor((this.nenn * 10) / 65536));
    setze(586, 1250); setze(587, f === 1 ? 5250 : 4000); setze(588, Math.floor(this.soc)); setze(590, m.akku / f);
    for (let i = 0; i < 3; i++) {
      const teil = i === 0 ? m.netz - 2 * Math.trunc(m.netz / 3) : Math.trunc(m.netz / 3);
      setze(616 + i, this.ct ? teil : 0);
      setze(622 + i, this.ct ? teil : 0);
      setze(650 + i, m.last / 3);
    }
    // Netzspannung und Frequenz schwanken an jedem echten Gerät, auch wenn die Leistung genau gleich bleibt.
    for (let i = 0; i < 3; i++) setze(598 + i, 2300 + ((this.n * 3 + i) % 7));
    setze(609, 5000 + (this.n % 3));
    setze(653, m.last); setze(672, m.pv / 2 / f); setze(673, m.pv / 2 / f);
  }

  /** Modbus-PDU → Antwort-PDU. Wie V105: nur FC 3 und FC 16. */
  pdu(p) {
    const fc = p[0];
    const addr = p.length >= 5 ? p.readUInt16BE(1) : 0;
    const anzahl = p.length >= 5 ? p.readUInt16BE(3) : 0;
    const fehler = (code) => Buffer.from([fc | 0x80, code]);
    if (fc === 3) {
      if (!this.fern && addr >= 1100) return fehler(2);
      const b = Buffer.alloc(2 + anzahl * 2);
      b[0] = 3; b[1] = anzahl * 2;
      for (let i = 0; i < anzahl; i++) b.writeUInt16BE(this.r.get(addr + i) ?? 0, 2 + i * 2);
      return b;
    }
    if (fc !== 16) return fehler(1);
    for (let i = 0; i < anzahl; i++) {
      const a = addr + i; const v = p.readUInt16BE(6 + i * 2);
      this.schreibzugriffe.push({ n: this.n, a, v });
      if (a === 1101) {
        this.r.set(a, v);
        if (!this.fernAn) this.wacheNeu = true;
      } else if (a === 1100) {
        if (v === 1 && !this.fernAn) this.wacheZaehlt = this.wacheGeht && this.wacheNeu && this.r.get(1101) !== 65535;
        if (v !== 1) { this.wacheZaehlt = false; this.wacheNeu = false; }
        this.r.set(a, v);
      } else this.r.set(a, v);
    }
    return Buffer.from([16, addr >> 8, addr & 255, 0, anzahl]);
  }

  /** Modbus-TCP-Rahmen → Antwortrahmen. */
  rahmen(b) {
    const a = this.pdu(b.subarray(7));
    const kopf = Buffer.from(b.subarray(0, 7));
    kopf.writeUInt16BE(a.length + 1, 4);
    return Buffer.concat([kopf, a]);
  }
}
