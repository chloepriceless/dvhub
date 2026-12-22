// ImportOutlook.swift — Prognose des eigenen Bezugspreises aus
// `GET /api/price/outlook` (dvhub/services/optimizer/price-outlook.js).
//
// Der Server rechnet je Viertelstunde mit Tarif, §14a-Fenstern und
// Anbieterpreisen. Die App liest nur und rechnet keinen Preis selbst aus.
// Beschreibung für beide Apps: ios/docs/ANSICHTEN.md.

import Foundation

public struct ImportOutlook: Equatable, Sendable {
    public enum Status: String, Sendable {
        case live
        /// Gespeicherte Prognose; eine neue ist gerade nicht abrufbar.
        case cached
        case unavailable
        case off
    }

    /// Spanne 10–90 % in ct/kWh.
    public struct Band: Equatable, Sendable {
        public let low: Double
        public let high: Double
    }

    /// Eine Viertelstunde der Prognose (ct/kWh brutto).
    public struct Slot: Equatable, Sendable, Identifiable {
        public let start: Date
        /// nil: Für diese Zeit lässt sich kein Bezugspreis ermitteln — eine Lücke, nie der Börsenpreis.
        public let ct: Double?
        /// nil: keine Spanne (der Preis hängt nicht von der Börse ab, oder das Band der Börse fehlt).
        public let band: Band?
        public var id: Date { start }
        public var end: Date { start.addingTimeInterval(ImportOutlook.slotSeconds) }
    }

    /// Der Server liefert immer Viertelstunden (SLOT_MS).
    public static let slotSeconds: TimeInterval = 900
    /// Ab diesem Unterschied zeichnet die Weboberfläche eine Spanne (app.js priceChartImportBandSeries).
    static let minBandCt = 0.005

    public let status: Status
    /// Stand der Prognose.
    public let issuedAt: Date?
    public let unavailableSince: Date?
    /// Ende der festen Börsenpreise.
    public let realUntil: Date?
    public let slots: [Slot]

    public var hasPrices: Bool { (status == .live || status == .cached) && slots.contains { $0.ct != nil } }

    /// nil heißt: Diese Anlage liefert keine Bezugspreis-Prognose. Ältere
    /// DVhub-Versionen geben den Pfad nicht frei (403) — das ist kein Fehler.
    public static func from(status http: Int, body: JSONValue) -> ImportOutlook? {
        guard http == 200, body.object != nil, body["ok"]?.bool != false else { return nil }
        var seen = Set<Int64>()
        let slots = (body["importSlots"]?.array ?? []).compactMap { r -> Slot? in
            guard let ms = PriceSeries.timestampMs(r["ts"]), seen.insert(ms).inserted else { return nil }
            let ct = value(r["p50"])
            var band: Band?
            if ct != nil, let lo = value(r["p10"]), let hi = value(r["p90"]), abs(hi - lo) >= minBandCt { band = Band(low: lo, high: hi) }
            return Slot(start: Date(timeIntervalSince1970: Double(ms) / 1000), ct: ct, band: band)
        }.sorted { $0.start < $1.start }
        return ImportOutlook(status: body["status"]?.string.flatMap(Status.init(rawValue:)) ?? .unavailable,
                             issuedAt: parseISODate(body["issuedAt"]?.string),
                             unavailableSince: parseISODate(body["unavailableSince"]?.string),
                             realUntil: parseISODate(body["realUntil"]?.string),
                             slots: slots)
    }

    /// Zusammenhängende Abschnitte mit Preis. Wo es schon einen festen
    /// Bezugspreis gibt, gilt der; fehlende Preise trennen die Abschnitte.
    public func runs(excluding fixed: [PricePoint] = []) -> [[Slot]] {
        guard hasPrices else { return [] }
        let known = fixed.filter { $0.importCtKwh != nil }
        var out: [[Slot]] = []
        for s in slots where s.ct != nil && !known.contains(where: { $0.contains(s.start) }) {
            if let last = out.last?.last, abs(s.start.timeIntervalSince(last.end)) < 1 {
                out[out.count - 1].append(s)
            } else {
                out.append([s])
            }
        }
        return out
    }

    private static func value(_ v: JSONValue?) -> Double? {
        guard let d = v?.number, d.isFinite else { return nil }
        return d
    }
}
