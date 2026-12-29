// HistoryFigures.swift — die Zahlenkarten der Historie, gerechnet wie die
// Weboberfläche (dvhub/public/history.js renderKpis), und der ehrliche
// Vergleich mit dem vorigen Zeitraum.
//
// Ein Unterschied zum Web ist gewollt: Dort wird ein fehlender Wert 0, hier
// bleibt er nil („–“) — und mit ihm jede Zahl, die ihn braucht.

import Foundation

public struct HistoryFigures: Equatable, Sendable {
    let values: [String: Double]
    /// Summe über einen Abschnitt statt Kennzahlen der Box: Was nur für den ganzen Zeitraum stimmt, fehlt dann.
    let isSection: Bool

    /// `values`: `kpis` der Box — oder die Summen der Zeilen eines Abschnitts.
    public init(values: [String: Double], isSection: Bool = false) {
        self.values = values
        self.isSection = isSection
    }

    /// Ohne eine einzige Viertelstunde meldet die Box lauter Nullen: Das sind keine Messwerte.
    public init(_ s: HistorySummary) {
        self.init(values: s.slotCount == 0 ? [:] : s.kpis)
    }

    /// Wie `round2` im Web: kaufmännisch, für negative Zahlen gespiegelt.
    public static func round2(_ v: Double) -> Double {
        let sign: Double = v < 0 ? -1 : 1
        return sign * (((abs(v) + .ulpOfOne) * 100) + 0.5).rounded(.down) / 100
    }

    private func v(_ k: String) -> Double? { values[k] }
    private func r(_ k: String) -> Double? { v(k).map(Self.round2) }

    // MARK: Geld

    /// Bezahlter Netzbezug (positiv).
    public var importCostEur: Double? { (v("gridCostEur") ?? v("importCostEur")).map(Self.round2) }
    public var revenueEur: Double? { r("exportRevenueEur") }
    /// „Netto Cashflow“: Einnahmen minus Netzbezug, ohne Gestehungskosten (`cashNetEur`).
    public var netEur: Double? {
        guard let revenue = v("exportRevenueEur"), let cost = importCostEur else { return nil }
        return Self.round2(revenue - cost)
    }
    /// Dasselbe ungerundet, zum Aufsummieren vieler Viertelstunden.
    public var netEurUnrounded: Double? {
        guard let revenue = v("exportRevenueEur"), let cost = v("gridCostEur") ?? v("importCostEur") else { return nil }
        return revenue - cost
    }
    public var avoidedEur: Double? { r("avoidedImportGrossEur") }
    public var avoidedPvEur: Double? { r("avoidedImportPvGrossEur") }
    public var avoidedBatteryEur: Double? { r("avoidedImportBatteryGrossEur") }
    public var pvCostEur: Double? { r("pvCostEur") }
    public var batteryCostEur: Double? { r("batteryCostEur") }
    /// Gestehungskosten (positiv).
    public var generationCostEur: Double? {
        guard let pv = v("pvCostEur"), let battery = v("batteryCostEur") else { return nil }
        return Self.round2(pv + battery)
    }
    /// Gesamtbilanz (`grossReturnEur`).
    public var grossReturnEur: Double? {
        if let g = v("grossReturnEur") { return Self.round2(g) }
        guard let net = netEur, let avoided = v("avoidedImportGrossEur"), let pv = v("pvCostEur"), let battery = v("batteryCostEur") else { return nil }
        return Self.round2(net + Self.round2(avoided - pv - battery))
    }

    // MARK: Energie

    public var pvKwh: Double? { v("pvKwh") }
    public var loadKwh: Double? { v("loadKwh") }
    public var importKwh: Double? { v("importKwh") }
    public var exportKwh: Double? { v("exportKwh") }
    /// Herkunft des Verbrauchs; die drei Anteile ergeben zusammen `loadKwh`. Der Akku schließt einen zweiten ein.
    public var loadFromPvKwh: Double? { v("pvShareKwh") }
    public var loadFromBatteryKwh: Double? { v("batteryShareKwh").map { Self.round2($0 + (v("secondBatteryShareKwh") ?? 0)) } }
    public var loadFromGridKwh: Double? { v("gridShareKwh") }
    public var exportFromPvKwh: Double? { v("solarToGridKwh") }
    public var exportFromBatteryKwh: Double? { v("batteryToGridKwh").map { Self.round2($0 + (v("secondBatteryToGridKwh") ?? 0)) } }

    /// Wofür der Netzbezug war (`importBreakdown`): Haus, Akku und der übrige Bezug ergeben den Zählerwert.
    public struct ImportSplit: Equatable, Sendable {
        public let homeKwh: Double, batteryKwh: Double, restKwh: Double
    }
    public var importSplit: ImportSplit? {
        guard let total = v("importKwh"), let share = v("gridShareKwh") else { return nil }
        let home = min(share, total)
        let toBatteries = (v("gridToBatteryKwh") ?? 0) + (v("secondGridToBatteryKwh") ?? 0)
        let battery = max(0, min(toBatteries, total - home))
        return ImportSplit(homeKwh: Self.round2(home), batteryKwh: Self.round2(battery), restKwh: max(0, Self.round2(total - home - battery)))
    }

    /// Anteil des Verbrauchs, der nicht aus dem Netz kam.
    public var autarkyPct: Double? {
        guard let load = v("loadKwh"), load > 0, let grid = v("gridShareKwh") else { return nil }
        return max(0, min(100, (1 - grid / load) * 100))
    }

    // MARK: Akku

    public var batteryChargeKwh: Double? { r("batteryChargeKwh") }
    public var batteryDischargeKwh: Double? { r("batteryDischargeKwh") }
    /// Um wie viel der Akku am Ende voller ist als am Anfang — keine verlorene Energie.
    public var batteryStoredDeltaKwh: Double? { v("batteryStoredDeltaKwh") }
    /// Geladen − entladen − mehr gespeichert. Ohne Ladestand am Rand unkorrigiert, wie im Web.
    public var batteryLossKwh: Double? {
        guard !isSection, let charge = v("batteryChargeKwh"), let discharge = v("batteryDischargeKwh") else { return nil }
        return Self.round2(charge - discharge - (batteryStoredDeltaKwh ?? 0))
    }
    public var batteryEfficiencyPct: Double? {
        guard !isSection, let charge = v("batteryChargeKwh"), let discharge = v("batteryDischargeKwh") else { return nil }
        let base = charge - (batteryStoredDeltaKwh ?? 0)
        return base > 0 ? Self.round2(discharge / base * 100) : nil
    }
    /// Was hineinging und weder verbraucht noch eingespeist noch gespeichert wurde.
    public var totalLossKwh: Double? {
        guard !isSection, let pvKwh, let importKwh, let loadKwh, let exportKwh else { return nil }
        return Self.round2(pvKwh + importKwh - (loadKwh + exportKwh) - (batteryStoredDeltaKwh ?? 0) - (v("secondBatteryStoredDeltaKwh") ?? 0))
    }
    public var cycles: Double? { v("cycles") }
    public var fullLoadHours: Double? { v("pvFullLoadHours") }

    // MARK: Abregelung

    public var curtailedKwh: Double? { v("curtailedPvKwh") }
    public var negativeSlots: Double? { v("negPriceQuarterHourCount") }
    public var fullLoadQuarterHours: Double? { v("volllastViertelstunden") }
    /// Förderverlängerung nach §51a in Monaten (nur im Jahr).
    public var extensionMonths: Double? { v("eegExtensionMonthsVlv") }
    public var meanSpotCt: Double? { v("avgSpotPriceCtKwh") }
    /// Abgeregelte Energie, bewertet mit dem mittleren Börsenpreis des Zeitraums.
    public var curtailedValueEur: Double? {
        guard let curtailedKwh, let meanSpotCt else { return nil }
        return curtailedKwh * meanSpotCt / 100
    }
    public var curtailedPerHourKwh: Double? {
        guard let curtailedKwh, let negativeSlots, negativeSlots > 0 else { return nil }
        return curtailedKwh / (negativeSlots * 0.25)
    }
    /// Gibt es überhaupt etwas zu zeigen?
    public var hasCurtailment: Bool { (curtailedKwh ?? 0) > 0.005 || (negativeSlots ?? 0) > 0 }

    // MARK: Direktvermarktung

    /// Börsenerlös und Marktprämie zusammen.
    public var dvRevenueEur: Double? { v("dvRevenueEur") }
    public var dvRevenueCt: Double? { v("dvRevenueCtKwh") }
    public var marketPremiumEur: Double? { v("marketPremiumEur") }
    public var marketPremiumCt: Double? { v("marketPremiumCtKwh") }
    public var marketValueCt: Double? { v("periodMarketValueCtKwh") }
    public var applicableValueCt: Double? { v("weightedApplicableValueCtKwh") }
    public var exportPvRevenueEur: Double? { v("exportPvRevenueEur") }
    /// Schließt wie die Menge (`exportFromBatteryKwh`) einen zweiten Akku ein.
    public var exportBatteryRevenueEur: Double? { v("exportBatteryRevenueEur").map { Self.round2($0 + (v("exportSecondBatteryRevenueEur") ?? 0)) } }
    /// Was die feste Einspeisevergütung gebracht hätte: Überschuss- bzw. Volleinspeisung.
    public var fixedSurplusEur: Double? { v("hypSurplusFeedInEur") }
    public var fixedFullEur: Double? { v("hypFullFeedInEur") }
    public var dvExcessEur: Double? { v("dvExcessEur") }
    public var dvCostEur: Double? { v("dvCostEur") }
    public var dvAdvantageEur: Double? { v("dvNetAdvantageEur") }
    /// `dvRevenueEur` schickt die Box auch ohne Direktvermarktung; erst Prämie oder Vergleich machen eine Karte daraus.
    public var hasDirectMarketing: Bool {
        dvRevenueEur != nil && (abs(marketPremiumEur ?? 0) > 0.004 || fixedFullEur != nil || fixedSurplusEur != nil)
    }
    /// Durchschnittlicher Satz eines Zeitraums, in dem nur die feste Einspeisevergütung galt; sonst schickt die Box ihn nicht.
    public var fixedFeedInCt: Double? { v("fixedFeedInCtKwh") }
}

// MARK: - Vergleich mit dem vorigen Zeitraum

/// Zwei gleich lange Abschnitte nebeneinander. Ein laufender Zeitraum steht nie gegen einen ganzen:
/// Verglichen werden dann nur die abgeschlossenen Viertelstunden, Tage bzw. Monate, die es in beiden gibt.
public struct HistoryComparison: Equatable, Sendable {
    public enum Scope: Equatable, Sendable {
        /// Beide Zeiträume sind abgeschlossen.
        case whole
        /// Laufender Tag: bis zu dieser Uhrzeit (Minuten seit Mitternacht).
        case untilMinute(Int)
        /// Laufende Woche oder laufender Monat: Tage 1 bis n; laufendes Jahr: Monate 1 bis n.
        case first(Int)
    }

    public let scope: Scope
    public let current: HistoryFigures
    public let previous: HistoryFigures

    /// So viel eines Zeitraums muss gemessen sein, damit ein Vergleich etwas aussagt.
    static let minCoverage = 0.95

    /// Unterschied einer Zahl; nil, wenn sie in einem der beiden Abschnitte fehlt.
    public func delta(_ figure: KeyPath<HistoryFigures, Double?>) -> Double? {
        guard let a = current[keyPath: figure], let b = previous[keyPath: figure] else { return nil }
        // Ein Akku-Verlust mit und einer ohne Ladestand-Korrektur sind zwei verschiedene Größen.
        if figure == \.batteryLossKwh || figure == \.batteryEfficiencyPct || figure == \.totalLossKwh,
           current.batteryStoredDeltaKwh == nil || previous.batteryStoredDeltaKwh == nil { return nil }
        return a - b
    }

    /// Das Datum, mit dem man den vorigen Zeitraum abruft.
    public static func previousDate(_ d: Date, view: HistoryPeriod, calendar: Calendar = .current) -> Date {
        HistorySummary.shift(d, view: view, by: -1, calendar: calendar)
    }

    /// nil: Es gibt keinen ehrlichen Vergleich (noch nichts abgeschlossen, Lücken, anderer Zeitraum).
    /// Abgeschlossen ist, was es schon war, als die Zahlen geholt wurden (`current.loadedAt`), nicht erst jetzt.
    public static func make(current: HistorySummary, previous: HistorySummary, now: Date, calendar: Calendar = .current) -> HistoryComparison? {
        let now = min(now, current.loadedAt ?? now)
        guard current.view == previous.view,
              let a = HistorySummary.interval(current.view, date: current.date, calendar: calendar),
              let b = HistorySummary.interval(previous.view, date: previous.date, calendar: calendar),
              b.end == a.start, a.start <= now else { return nil }
        // Hat eine Seite zu große Lücken, wäre schon die Summe falsch.
        guard covered(previous, b, until: b.end), covered(current, a, until: min(now, a.end)) else { return nil }
        if now >= a.end {
            guard !current.kpis.isEmpty, !previous.kpis.isEmpty else { return nil }
            return HistoryComparison(scope: .whole, current: HistoryFigures(current), previous: HistoryFigures(previous))
        }
        return current.view == .day ? day(current, previous, now: now, calendar: calendar) : rows(current, previous, now: now, calendar: calendar)
    }

    private static func covered(_ s: HistorySummary, _ i: DateInterval, until end: Date) -> Bool {
        // Ältere Versionen nennen die Zahl nicht: Dann zählen nur die Zeilen.
        guard let n = s.slotCount else { return true }
        let expected = (end.timeIntervalSince(i.start) / EnergyDay.slotSeconds).rounded(.down)
        return expected < 1 || Double(n) >= expected * minCoverage
    }

    /// Laufender Tag: abgeschlossene Viertelstunden, je Uhrzeit nur, wenn beide Tage sie haben.
    private static func day(_ cur: HistorySummary, _ prev: HistorySummary, now: Date, calendar: Calendar) -> HistoryComparison? {
        func byMinute(_ s: HistorySummary) -> [Int: HistoryRow] {
            Dictionary(s.rows.compactMap { r in
                r.date.map { d in
                    let c = calendar.dateComponents([.hour, .minute], from: d)
                    return ((c.hour ?? 0) * 60 + (c.minute ?? 0), r)
                }
            }, uniquingKeysWith: { a, _ in a })
        }
        let done = byMinute(cur).filter { $0.value.date.map { $0.addingTimeInterval(EnergyDay.slotSeconds) <= now } ?? false }
        let before = byMinute(prev)
        guard let last = done.keys.max() else { return nil }
        let common = done.keys.filter { before[$0] != nil }
        guard Double(common.count) >= Double((last + 15) / 15) * minCoverage else { return nil }
        return HistoryComparison(scope: .untilMinute(last + 15), current: sum(common.compactMap { done[$0] }), previous: sum(common.compactMap { before[$0] }))
    }

    /// Laufende Woche, laufender Monat, laufendes Jahr: abgeschlossene Tage bzw. Monate.
    private static func rows(_ cur: HistorySummary, _ prev: HistorySummary, now: Date, calendar: Calendar) -> HistoryComparison? {
        let unit: Calendar.Component = cur.view == .year ? .month : .day
        func byPosition(_ s: HistorySummary, closedOnly: Bool) -> [Int: HistoryRow] {
            guard let start = HistorySummary.interval(s.view, date: s.date, calendar: calendar)?.start else { return [:] }
            return Dictionary(s.rows.compactMap { r in
                guard let d = HistorySummary.localDate(r.key, calendar: calendar), let end = calendar.date(byAdding: unit, value: 1, to: d),
                      let n = calendar.dateComponents([unit], from: start, to: d).value(for: unit), n >= 0, !closedOnly || end <= now else { return nil }
                return (n + 1, r)
            }, uniquingKeysWith: { a, _ in a })
        }
        let done = byPosition(cur, closedOnly: true), before = byPosition(prev, closedOnly: false)
        // Von vorn lückenlos: „1.–21.“ stimmt nur, wenn kein Tag dazwischen fehlt.
        var n = 0
        while done[n + 1] != nil, before[n + 1] != nil { n += 1 }
        guard n > 0 else { return nil }
        // Bricht es ab, obwohl beide Seiten weitergehen müssten, fehlt ein Tag.
        let previousLength = HistorySummary.interval(prev.view, date: prev.date, calendar: calendar)
            .flatMap { calendar.dateComponents([unit], from: $0.start, to: $0.end).value(for: unit) } ?? 0
        guard n >= min(done.keys.max() ?? 0, previousLength) else { return nil }
        return HistoryComparison(scope: .first(n), current: sum((1...n).compactMap { done[$0] }), previous: sum((1...n).compactMap { before[$0] }))
    }

    /// Summe je Feld — nur, wenn jede Zeile es hat. Sätze (ct/kWh, Stunden je kWp) lassen sich nicht summieren.
    private static func sum(_ rows: [HistoryRow]) -> HistoryFigures {
        guard let first = rows.first else { return HistoryFigures(values: [:], isSection: true) }
        var out: [String: Double] = [:]
        for key in first.values.keys where key.hasSuffix("Kwh") && !key.hasSuffix("CtKwh") || key.hasSuffix("Eur") || key == "cycles" {
            var total = 0.0, complete = true
            for r in rows {
                guard let v = r.values[key] else { complete = false; break }
                total += v
            }
            if complete { out[key] = total }
        }
        return HistoryFigures(values: out, isSection: true)
    }
}

extension HistorySummary {
    /// Ändert sich nicht mehr: nach dem Ende des Zeitraums geholt.
    public func isFinal(calendar: Calendar = .current) -> Bool {
        guard let loadedAt, let period = Self.interval(view, date: date, calendar: calendar) else { return true }
        return loadedAt >= period.end
    }

    /// Der Zeitraum im Kalender (Wochen beginnen wie auf der Box am Montag).
    public static func interval(_ view: HistoryPeriod, date: String, calendar: Calendar = .current) -> DateInterval? {
        guard let d = localDate(date, calendar: calendar) else { return nil }
        switch view {
        case .day: return calendar.dateInterval(of: .day, for: d)
        case .month: return calendar.dateInterval(of: .month, for: d)
        case .year: return calendar.dateInterval(of: .year, for: d)
        case .week:
            let back = (calendar.component(.weekday, from: d) + 5) % 7
            guard let start = calendar.date(byAdding: .day, value: -back, to: d), let end = calendar.date(byAdding: .day, value: 7, to: start) else { return nil }
            return DateInterval(start: start, end: end)
        }
    }
}
