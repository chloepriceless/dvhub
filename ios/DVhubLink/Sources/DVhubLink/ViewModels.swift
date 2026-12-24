// ViewModels.swift — Datenmodelle der Ansichten, geprüft mit den Testdaten,
// die sich iOS und Android teilen (ios/docs/ANSICHTEN.md).
//
// Gerechnet wird auf der Box. Hier wird gelesen, und ein fehlender Wert bleibt
// nil — er wird nie 0.

import Foundation

// MARK: - Netz heute

/// Bezug und Einspeisung seit Mitternacht (Zähler der Box, nie gegeneinander verrechnet).
public struct GridToday: Equatable, Sendable {
    public let importKwh: Double?
    public let exportKwh: Double?

    /// Verlauf eines Tages, wenn er zum Zählerwert passt. Beide messen
    /// unabhängig; bei einem Widerspruch zeigt die App nur den Zählerwert.
    /// Erlaubt sind 20 % oder 0,5 kWh, dazu zehn Minuten Spitzenleistung:
    /// So weit können die beiden Abrufe auseinanderliegen.
    public static func course(_ samples: [(date: Date, watts: Double)], matching kwh: Double?) -> DayEnergy? {
        guard let kwh, let course = DayEnergy.from(samples) else { return nil }
        let tolerance = max(0.5, 0.2 * max(kwh, course.kwh)) + course.peakW / 1000 / 6
        return abs(course.kwh - kwh) <= tolerance ? course : nil
    }
}

extension StatusDetail {
    /// nil: kein Zählerwert für diesen Tag (noch keiner, oder der Stand ist von gestern).
    public func gridToday(at now: Date = Date()) -> GridToday? {
        guard let costsDay else { return nil }
        var cal = MarketTime.calendar
        if let zone = timeZone.flatMap(TimeZone.init(identifier:)) { cal.timeZone = zone }
        guard HistorySummary.dateParam(now, calendar: cal) == costsDay, importKwh != nil || exportKwh != nil else { return nil }
        return GridToday(importKwh: importKwh, exportKwh: exportKwh)
    }
}

/// Netto am Netzpunkt: + Bezug, − Einspeisung. Fehlt eine Richtung, zählt die
/// andere nur, wenn dort etwas fließt. Eine 0 allein sagt nichts über die
/// fehlende Richtung — dann ist das Netz unbekannt (nil), nicht „ausgeglichen“.
public enum GridNet {
    public static func watts(importW: Double?, exportW: Double?) -> Double? {
        switch (importW, exportW) {
        case let (i?, e?): return i - e
        case let (i?, nil) where i > 0: return i
        case let (nil, e?) where e > 0: return -e
        default: return nil
        }
    }
}

// MARK: - Erlös und Kosten heute

/// Beträge von heute aus dem Kurzstatus. Ohne Zählerwerte meldet die Box
/// dreimal 0. Ob das gemessen ist, sagt nur der Zählertag (`costs.day` in
/// /api/status und /api/costs). Lässt es sich nicht klären, gilt „unbekannt“.
public struct TodayMoney: Equatable, Sendable {
    public let net: Double?
    public let revenue: Double?
    public let cost: Double?

    public static let unknown = TodayMoney(net: nil, revenue: nil, cost: nil)

    init(net: Double?, revenue: Double?, cost: Double?) {
        self.net = net
        self.revenue = revenue
        self.cost = cost
    }

    /// `meterCounted`: Die Box nennt einen Zählertag.
    public init(status s: LiveStatus, meterCounted: Bool) {
        if Self.isAmbiguous(s), !meterCounted { self = .unknown } else {
            self.init(net: s.todayNetEur, revenue: s.todayRevenueEur, cost: s.todayCostEur)
        }
    }

    /// Alle vorhandenen Beträge sind 0 — gemessen oder gar nicht gezählt?
    public static func isAmbiguous(_ s: LiveStatus) -> Bool {
        let known = [s.todayNetEur, s.todayRevenueEur, s.todayCostEur].compactMap { $0 }
        return !known.isEmpty && known.allSatisfy { $0 == 0 }
    }

    /// Nennt das Kostenobjekt der Box einen Zählertag? nil: Es sagt nichts dazu.
    public static func meterCounted(_ costs: JSONValue) -> Bool? {
        guard let day = costs["day"] else { return nil }
        return day.string != nil
    }
}

/// Gemerkte Antwort auf „Hat der Zähler heute gezählt?“ je Anlage, damit
/// Widgets nicht bei jedem Abruf nachfragen. Enthält keine Zugangsdaten.
public struct MeterCheck: Codable, Equatable, Sendable {
    public let boxId: String
    public let counted: Bool
    public let at: Date
    /// „Nicht gezählt“ (oder keine Antwort) gilt so lange, dann wird neu gefragt.
    static let retryAfter: TimeInterval = 3600

    public init(boxId: String, counted: Bool, at: Date) {
        self.boxId = boxId
        self.counted = counted
        self.at = at
    }

    /// „Gezählt“ gilt bis zum Tagesende, „nicht gezählt“ eine Stunde.
    func answer(for box: String, now: Date) -> Bool? {
        guard box == boxId, at <= now, MarketTime.key(at) == MarketTime.key(now) else { return nil }
        if counted { return true }
        return now.timeIntervalSince(at) < Self.retryAfter ? false : nil
    }

    /// Beträge eines Stands. `ask` (GET /api/costs) läuft nur, wenn alle Beträge
    /// 0 sind und es keine gemerkte Antwort gibt. Auch „keine Antwort“ wird gemerkt.
    public static func resolve(status: LiveStatus, boxId: String, cached: MeterCheck?, now: Date,
                               ask: () async -> JSONValue?) async -> (TodayMoney, MeterCheck?) {
        guard TodayMoney.isAmbiguous(status) else { return (TodayMoney(status: status, meterCounted: true), cached) }
        if let known = cached?.answer(for: boxId, now: now) { return (TodayMoney(status: status, meterCounted: known), cached) }
        let counted = (await ask()).flatMap(TodayMoney.meterCounted) ?? false
        return (TodayMoney(status: status, meterCounted: counted), MeterCheck(boxId: boxId, counted: counted, at: now))
    }
}

// MARK: - EOS-Plan (/api/eos/plan)

/// Fahrplan von EOS. Rechnung wie leitstand-charts.js eosPlanSeries.
public struct EosPlan: Equatable, Sendable {
    /// Ein Abschnitt des Plans; Leistungen sind Mittelwerte in kW.
    public struct Row: Equatable, Sendable, Identifiable {
        public let start: Date
        public let end: Date
        public let socPct: Double?
        public let pvKw: Double?
        public let loadKw: Double?
        public let feedInKw: Double?
        public let importKw: Double?
        public let priceCt: Double?
        /// Der Preis ist geschätzt (ab `estimatedFrom`).
        public let priceEstimated: Bool
        public let label: String?
        /// Art der Vorgabe (`zeitplanAction`): „hold“, „grid_charge“, „unknown“ …; ältere Versionen nennen sie nicht.
        public let action: String?
        public var id: Date { start }
        public func contains(_ d: Date) -> Bool { d >= start && d < end }
        public func kwh(_ kw: Double?) -> Double? { kw.map { $0 * end.timeIntervalSince(start) / 3600 } }
    }

    public enum Answer: Equatable, Sendable {
        case plan(EosPlan)
        case proRequired
        case off
        case notAnswering
        case noPlan
        case unavailable(status: Int)
    }

    public let rows: [Row]
    /// Wann EOS gerechnet hat.
    public let generatedAt: Date?
    /// Wann DVhub den Plan geholt hat.
    public let fetchedAt: Date?
    /// false: Nach einem Neustart rechnet EOS neu, dies ist noch der vorige Plan.
    public let isCurrent: Bool
    /// Ab hier sind die Preise geschätzt.
    public let estimatedFrom: Date?

    public static func answer(status: Int, body: JSONValue) -> Answer {
        if HistorySummary.isProRequired(status: status, body: body) { return .proRequired }
        guard status == 200 else { return .unavailable(status: status) }
        guard body["available"]?.bool != false, let output = body["output"], output.object != nil else {
            switch body["reason"]?.string {
            case "eos_off": return .off
            case "eos_not_answering": return .notAnswering
            default: return .noPlan
            }
        }
        let minutes = output["slotMinutes"]?.number.flatMap { $0 > 0 ? $0 : nil } ?? 15
        let from = parseISODate(body["control"]?["estimatedFrom"]?.string)
        let rows = (output["rows"]?.array ?? []).compactMap { r -> Row? in
            guard let start = parseISODate(r["ts_utc"]?.string) else { return nil }
            func kw(_ key: String) -> Double? { r[key]?.number.map { $0 / (minutes / 60) / 1000 } }
            return Row(start: start, end: start.addingTimeInterval(minutes * 60), socPct: r["socPct"]?.number,
                       pvKw: kw("pvWh"), loadKw: kw("loadWh"), feedInKw: kw("gridFeedinWh"), importKw: kw("gridConsumptionWh"),
                       priceCt: r["priceCtKwh"]?.number,
                       priceEstimated: r["priceEstimated"]?.bool == true || from.map { start >= $0 } == true,
                       label: r["zeitplanLabel"]?.string, action: r["zeitplanAction"]?.string)
        }.sorted { $0.start < $1.start }
        guard !rows.isEmpty else { return .noPlan }
        return .plan(EosPlan(rows: rows, generatedAt: parseISODate(output["generatedAt"]?.string),
                             fetchedAt: parseISODate(body["plan"]?["fetchedAt"]?.string),
                             isCurrent: body["plan"]?["current"]?.bool != false, estimatedFrom: from))
    }

    /// Lückenlose Abschnitte einer Reihe: Ein fehlender Wert oder eine fehlende Zeile trennt sie.
    public func runs(_ value: KeyPath<Row, Double?>) -> [[Row]] {
        var out: [[Row]] = []
        for r in rows where r[keyPath: value] != nil {
            if let last = out.last?.last, abs(r.start.timeIntervalSince(last.end)) < 1 { out[out.count - 1].append(r) } else { out.append([r]) }
        }
        return out
    }
}

// MARK: - E-Auto: Ladeplan (/api/ev → plan)

/// Was EOS für das Auto geplant hat (ev-departure.js summarizeEvPlan).
public struct ChargePlan: Equatable, Sendable {
    public struct Slot: Equatable, Sendable, Identifiable {
        public let start: Date
        /// nil: EOS plant hier kein Auto (nicht dasselbe wie 0 W).
        public let powerW: Double?
        /// Ladestand zu Beginn des Abschnitts.
        public let socPct: Double?
        public var id: Date { start }
    }

    public struct Window: Equatable, Sendable, Identifiable {
        public var start: Date
        public var end: Date
        public var maxW: Double
        public var kwh: Double
        public var id: Date { start }
    }

    /// Zeit mit gleicher Ladeleistung (ev-tile.js evSteps).
    public struct Step: Equatable, Sendable, Identifiable {
        public var start: Date
        public var end: Date
        public let powerW: Double
        public var id: Date { start }
    }

    public var slots: [Slot]
    public var slotMinutes: Double
    public var windows: [Window]
    /// Energie bis zur Abfahrt.
    public var energyKwh: Double?
    public var socAtDeparture: Double?
    public var targetReachedAt: Date?
    public var generatedAt: Date?

    var slotSeconds: TimeInterval { slotMinutes * 60 }

    public var steps: [Step] {
        var out: [Step] = []
        for s in slots {
            let w = max(0, s.powerW ?? 0)
            if let last = out.last, last.powerW == w, abs(last.end.timeIntervalSince(s.start)) < 1 {
                out[out.count - 1].end = s.start.addingTimeInterval(slotSeconds)
            } else {
                out.append(Step(start: s.start, end: s.start.addingTimeInterval(slotSeconds), powerW: w))
            }
        }
        return out.filter { $0.powerW > 0 }
    }

    static func from(_ v: JSONValue) -> ChargePlan? {
        guard v["hasEv"]?.bool == true else { return nil }
        let slots = (v["slots"]?.array ?? []).compactMap { s in
            parseISODate(s["ts"]?.string).map { Slot(start: $0, powerW: s["powerW"]?.number, socPct: s["socPct"]?.number) }
        }.sorted { $0.start < $1.start }
        let windows = (v["windows"]?.array ?? []).compactMap { w -> Window? in
            guard let a = parseISODate(w["start"]?.string), let b = parseISODate(w["end"]?.string), b > a,
                  let maxW = w["maxW"]?.number, let kwh = w["kwh"]?.number else { return nil }
            return Window(start: a, end: b, maxW: maxW, kwh: kwh)
        }
        return ChargePlan(slots: slots, slotMinutes: v["slotMinutes"]?.number.flatMap { $0 > 0 ? $0 : nil } ?? 15, windows: windows,
                          energyKwh: v["energyKwh"]?.number, socAtDeparture: v["socAtDeparture"]?.number,
                          targetReachedAt: parseISODate(v["targetReachedAt"]?.string), generatedAt: parseISODate(v["generatedAt"]?.string))
    }

    /// Plant EOS Ladung, die vor der Ankunft beginnt? (EOS rundet den frühesten
    /// Ladestart auf — bei richtiger Vorplanung kommt das nicht vor.)
    func charges(before arrival: Date) -> Bool {
        slots.contains { $0.start < arrival && ($0.powerW ?? 0) > 0 } || windows.contains { $0.start < arrival }
    }
}

extension EVState {
    /// Was die Karte „Ladeplan von EOS“ zeigt; Reihenfolge wie ev-tile.js renderSummary.
    public enum ChargePlanState: Equatable, Sendable {
        case notPlanned
        /// Vorplanen geht nicht (Grund von der Box).
        case blocked(String)
        case waitingForPlug
        case notRegistered(String?)
        case noPlan(String?)
        /// Der Plan passt nicht zur Wirklichkeit (z. B. Ladung vor der Ankunft). Dann zeigt die App
        /// nichts davon und rechnet nichts um. Eine spätere Kennzeichnung der Box führt auch hierher.
        case unreliable
        case plan(ChargePlan)
    }

    public func chargePlanState(at now: Date = Date()) -> ChargePlanState {
        guard optimizeEv else { return .notPlanned }
        if registered == false {
            if let preplanBlocked { return .blocked(preplanBlocked) }
            if onlyWhenPlugged, vehicle.plugged != true { return .waitingForPlug }
            return .notRegistered(registrationReason)
        }
        guard let chargePlan else { return .noPlan(planError) }
        let here = vehicle.plugged == true || vehicle.connected == true
        if !here, let arrivalAt, arrivalAt > now, chargePlan.charges(before: arrivalAt) { return .unreliable }
        return .plan(chargePlan)
    }
}

// MARK: - Historie: Arbeitspreis

/// Was der Netzbezug gekostet hat. Die Zahlen rechnet die Box
/// (history-tariff.js); Auswahl der Felder wie history.js renderTariffCard.
public struct TariffReport: Equatable, Sendable {
    /// Vergleich mit einem Festpreis bei gleichen Mengen. `savingsEur` ist negativ, wenn der dynamische Tarif teurer war.
    public struct Comparison: Equatable, Sendable {
        public let savingsEur: Double
        public let fixedEur: Double?
        public let actualEur: Double?
        public let fixedCt: Double?
        public let importKwh: Double?
    }

    public enum CompareState: Equatable, Sendable {
        case fixedOnly, noPrices, noReference, noImport, compared
    }

    /// Mengengewichteter Arbeitspreis über alle Tarife im Zeitraum.
    public let averageCt: Double?
    public let importKwh: Double?
    /// Nur dieser Teil des Bezugs hat einen Preis.
    public let pricedKwh: Double?
    public let importCostEur: Double?
    public let hasDynamic: Bool
    /// Gezahlt je kWh im dynamischen Tarif.
    public let dynamicAverageCt: Double?
    /// Mittel aller Viertelstunden im dynamischen Tarif, gleich wie viel bezogen wurde.
    public let slotAverageCt: Double?
    public let comparison: Comparison?
    public let compareState: CompareState
    /// Anteil des Bezugs mit geschätztem Anbieterpreis.
    public let estimatedSharePct: Double?
    public let estimatedImportKwh: Double?
    public let estimatedExcluded: Bool
    /// Grundgebühr im Zeitraum, getrennt vom Arbeitspreis; nil, wenn sie für einen Tag fehlt.
    public let baseFeeEur: Double?
    public let costWithFeeEur: Double?
    /// Was die §14a-Fenster im dynamischen Tarif gespart haben; nil ohne Fenster.
    public let p14aSavedEur: Double?
    /// Marktprämie der Einspeisung — steht für sich und steckt in keinem anderen Wert.
    public let marketPremiumEur: Double?

    /// Lastverschiebung in ct/kWh: positiv = günstiger als der Durchschnitt der Viertelstunden.
    public var shiftCt: Double? {
        guard let slotAverageCt, let dynamicAverageCt else { return nil }
        return ((slotAverageCt - dynamicAverageCt) * 100).rounded() / 100
    }

    static func from(kpis k: JSONValue) -> TariffReport? {
        let t = k["tariff"].flatMap { $0.object != nil ? $0 : nil }
        guard t != nil || k["userImportPriceWeightedCtKwh"] != nil else { return nil }
        func n(_ key: String) -> Double? { k[key]?.number }
        // Ältere Versionen ohne kpis.tariff: dieselben Werte stehen flach in kpis.
        let cmp: JSONValue? = t != nil ? t?["fixedCompare"] : nil
        let savings = t != nil ? cmp?["savingsEur"]?.number : n("fixedCompareSavingsEur")
        let fixedCt = t != nil ? cmp?["ctKwh"]?.number : n("fixedCompareCtKwh")
        let comparison = savings.map {
            Comparison(savingsEur: $0, fixedEur: t != nil ? cmp?["fixedEur"]?.number : n("fixedCompareFixedEur"),
                       actualEur: t != nil ? cmp?["actualEur"]?.number : n("fixedCompareActualEur"), fixedCt: fixedCt,
                       importKwh: t != nil ? cmp?["importKwh"]?.number : n("fixedCompareImportKwh"))
        }
        let dynamic = (n("variableTariffSlotCount") ?? 0) > 0
        let state: CompareState
        if !dynamic { state = .fixedOnly }
        else if comparison == nil { state = (n("variablePriceSlotCount") ?? 0) == 0 ? .noPrices : .noReference }
        else { state = fixedCt == nil ? .noImport : .compared }
        let fee = t?["baseFee"]
        let feeComplete = (fee?["days"]?.number ?? 0) > 0 && fee?["missingDays"]?.number == 0
        let p14a = t?["p14a"].flatMap { ($0["slots"]?.number ?? 0) > 0 ? $0 : nil }
        return TariffReport(
            averageCt: n("userImportPriceWeightedCtKwh"), importKwh: n("importKwh"), pricedKwh: n("userImportPriceWeightKwh"),
            importCostEur: n("importPricedCostEur") ?? n("gridCostEur") ?? n("importCostEur"), hasDynamic: dynamic,
            dynamicAverageCt: dynamic ? (t != nil ? t?["avgImportCtKwh"]?.number : n("variableImportCtKwh")) : nil,
            slotAverageCt: t != nil ? t?["avgSlotCtKwh"]?.number : n("variablePriceAvgCtKwh"),
            comparison: comparison, compareState: state,
            estimatedSharePct: t?["estimatedSharePct"]?.number, estimatedImportKwh: t?["estimatedImportKwh"]?.number,
            estimatedExcluded: t?["excludeEstimated"]?.bool == true,
            baseFeeEur: feeComplete ? fee?["eur"]?.number : nil, costWithFeeEur: t?["allCostWithFeeEur"]?.number,
            p14aSavedEur: p14a?["savedDynamicEur"]?.number, marketPremiumEur: n("marketPremiumEur"))
    }
}

// MARK: - Doppelachse: ct/kWh links, kW rechts

/// Zwei Achsen mit gemeinsamer Nulllinie und gemeinsamen Rasterlinien.
/// Gezeichnet wird in ct; Leistungen rechnet `plot(kw:)` auf diese Achse um.
/// Gewählt wird die Teilung (1, 2, 2,5 oder 5 × Zehnerpotenz), die die Fläche
/// am besten ausnutzt, mit höchstens `maxSteps` Abschnitten.
public struct DualAxis: Equatable, Sendable {
    public let ctStep: Double
    public let kwStep: Double
    public let stepsUp: Int
    public let stepsDown: Int

    public var ctDomain: ClosedRange<Double> { -Double(stepsDown) * ctStep ... Double(stepsUp) * ctStep }
    /// Rasterlinien in ct (zugleich die Lage der kW-Beschriftung).
    public var ctTicks: [Double] { (-stepsDown...stepsUp).map { Double($0) * ctStep } }
    public var kwTicks: [Double] { (-stepsDown...stepsUp).map { Double($0) * kwStep } }

    public func plot(kw: Double) -> Double { kw / kwStep * ctStep }

    public static func fit(ct: ClosedRange<Double>?, kw: ClosedRange<Double>?, maxSteps: Int = 7) -> DualAxis? {
        guard ct != nil || kw != nil else { return nil }
        func bounds(_ r: ClosedRange<Double>?) -> (down: Double, up: Double)? {
            guard let r, r.lowerBound.isFinite, r.upperBound.isFinite else { return nil }
            return (max(0, -r.lowerBound), max(0, r.upperBound))
        }
        let c = bounds(ct), k = bounds(kw)
        guard c != nil || k != nil else { return nil }
        func candidates(_ b: (down: Double, up: Double)?) -> [Double] {
            guard let b else { return [1] }
            let span = max(b.down + b.up, 0.5)
            let base = pow(10, floor(log10(span)) - 1)
            return [1, 2, 2.5, 5, 10, 20, 25, 50].map { $0 * base }
        }
        func steps(_ v: Double, _ step: Double) -> Int { Int((v / step - 1e-9).rounded(.up)) }
        var best: (axis: DualAxis, score: Double)?
        for cs in candidates(c) {
            for ks in candidates(k) {
                let up = max(1, c.map { steps($0.up, cs) } ?? 0, k.map { steps($0.up, ks) } ?? 0)
                let down = max(c.map { steps($0.down, cs) } ?? 0, k.map { steps($0.down, ks) } ?? 0)
                let n = up + down
                guard n <= maxSteps else { continue }
                // Wie viel der Höhe jede Reihe nutzt; bei Gleichstand gewinnt das feinere Raster.
                let useCt = c.map { max($0.down + $0.up, 1e-6) / (Double(n) * cs) } ?? 1
                let useKw = k.map { max($0.down + $0.up, 1e-6) / (Double(n) * ks) } ?? 1
                let score = useCt * useKw + Double(n) * 1e-6
                if best == nil || score > best!.score + 1e-12 { best = (DualAxis(ctStep: cs, kwStep: ks, stepsUp: up, stepsDown: down), score) }
            }
        }
        return best?.axis
    }
}
