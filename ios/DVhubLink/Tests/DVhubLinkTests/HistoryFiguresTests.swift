import XCTest
@testable import DVhubLink

/// Zahlenkarten der Historie: gerechnet wie dvhub/public/history.js, Vergleich nur mit demselben Abschnitt.
final class HistoryFiguresTests: XCTestCase {
    private let cal: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "Europe/Berlin")!
        return c
    }()
    private func at(_ y: Int, _ m: Int, _ d: Int, _ h: Int = 0, _ min: Int = 0) -> Date {
        cal.date(from: DateComponents(year: y, month: m, day: d, hour: h, minute: min))!
    }

    // MARK: Rechnung wie im Web

    func testMoneyLikeWeb() {
        let f = HistoryFigures(values: ["exportRevenueEur": 12.345, "gridCostEur": 4.561, "importCostEur": 99, "pvCostEur": 1.2, "batteryCostEur": 0.8,
                                        "avoidedImportGrossEur": 9.5, "avoidedImportPvGrossEur": 6, "avoidedImportBatteryGrossEur": 3.5, "netEur": 5.8])
        XCTAssertEqual(f.importCostEur, 4.56, "gridCostEur geht vor importCostEur")
        XCTAssertEqual(f.netEur, 7.79, "Einnahmen − gerundeter Netzbezug, ohne Gestehungskosten (nicht das Feld netEur)")
        XCTAssertEqual(try XCTUnwrap(f.netEurUnrounded), 7.784, accuracy: 1e-9)
        XCTAssertEqual(f.generationCostEur, 2)
        XCTAssertEqual(f.grossReturnEur, 15.29, "ohne grossReturnEur: Netto + (vermieden − Gestehung)")
        XCTAssertEqual(HistoryFigures(values: ["grossReturnEur": -3.456]).grossReturnEur, -3.46)
        XCTAssertEqual(HistoryFigures(values: ["importCostEur": 3]).importCostEur, 3)
    }

    func testRoundingIsSymmetric() {
        XCTAssertEqual(HistoryFigures.round2(1.005), 1.01)
        XCTAssertEqual(HistoryFigures.round2(-1.005), -1.01)
        XCTAssertEqual(HistoryFigures.round2(0), 0)
    }

    func testMissingValueStaysMissing() {
        let f = HistoryFigures(values: ["exportRevenueEur": 2])
        XCTAssertNil(f.netEur, "ohne Bezugskosten kein Netto")
        XCTAssertNil(f.importSplit)
        XCTAssertNil(f.batteryLossKwh)
        XCTAssertNil(f.grossReturnEur)
        XCTAssertNil(f.autarkyPct)
        XCTAssertFalse(f.hasCurtailment)
        XCTAssertFalse(f.hasDirectMarketing)
        let empty = HistorySummary(view: .day, date: "2026-12-01", kpis: ["exportRevenueEur": 0, "gridCostEur": 0, "pvKwh": 0], rows: [], dayPrices: [], slotCount: 0)
        XCTAssertNil(HistoryFigures(empty).pvKwh, "Tag ohne eine einzige Viertelstunde: keine Nullen")
        XCTAssertNil(HistoryFigures(empty).netEur)
    }

    func testImportSplitAddsUpToMeter() {
        let f = HistoryFigures(values: ["importKwh": 10, "gridShareKwh": 6, "gridToBatteryKwh": 2.5, "secondGridToBatteryKwh": 0.5])
        XCTAssertEqual(f.importSplit, .init(homeKwh: 6, batteryKwh: 3, restKwh: 1))
        let capped = HistoryFigures(values: ["importKwh": 5, "gridShareKwh": 6, "gridToBatteryKwh": 2])
        XCTAssertEqual(capped.importSplit, .init(homeKwh: 5, batteryKwh: 0, restKwh: 0))
    }

    func testBatteryLossSubtractsStoredEnergy() {
        let f = HistoryFigures(values: ["batteryChargeKwh": 20, "batteryDischargeKwh": 12, "batteryStoredDeltaKwh": 6, "pvKwh": 30, "importKwh": 5, "loadKwh": 20, "exportKwh": 6])
        XCTAssertEqual(f.batteryLossKwh, 2)
        XCTAssertEqual(f.batteryEfficiencyPct, 85.71)
        XCTAssertEqual(f.totalLossKwh, 3)
        XCTAssertEqual(HistoryFigures(values: ["batteryChargeKwh": 20, "batteryDischargeKwh": 12]).batteryLossKwh, 8, "ohne Ladestand am Rand unkorrigiert, wie im Web")
    }

    func testSecondBatteryCountsAsBattery() {
        let f = HistoryFigures(values: ["loadKwh": 10, "pvShareKwh": 4, "batteryShareKwh": 2, "secondBatteryShareKwh": 1, "gridShareKwh": 3])
        XCTAssertEqual(f.loadFromBatteryKwh, 3)
        XCTAssertEqual(f.autarkyPct ?? 0, 70, accuracy: 1e-9)
    }

    /// Die Einnahmen enthalten den zweiten Akku: Die Zeile „Akku“ auch, sonst ergibt Solar + Akku sie nicht.
    func testSecondBatteryCountsInTheBatteryRevenue() throws {
        let f = HistoryFigures(values: ["exportRevenueEur": 3, "exportPvRevenueEur": 1, "exportBatteryRevenueEur": 1, "exportSecondBatteryRevenueEur": 1])
        XCTAssertEqual(f.exportBatteryRevenueEur, 2)
        XCTAssertEqual(try XCTUnwrap(f.exportPvRevenueEur) + XCTUnwrap(f.exportBatteryRevenueEur), try XCTUnwrap(f.revenueEur))
        XCTAssertEqual(HistoryFigures(values: ["exportBatteryRevenueEur": 1]).exportBatteryRevenueEur, 1, "ohne zweiten Akku")
        XCTAssertNil(HistoryFigures(values: ["exportSecondBatteryRevenueEur": 1]).exportBatteryRevenueEur)
    }

    func testCurtailmentAndMarketing() {
        let f = HistoryFigures(values: ["curtailedPvKwh": 4, "negPriceQuarterHourCount": 8, "avgSpotPriceCtKwh": 5, "dvRevenueEur": 3])
        XCTAssertTrue(f.hasCurtailment)
        XCTAssertEqual(f.curtailedPerHourKwh, 2)
        XCTAssertEqual(f.curtailedValueEur ?? 0, 0.2, accuracy: 1e-9)
        XCTAssertFalse(f.hasDirectMarketing, "dvRevenueEur allein ist nur der Börsenerlös")
        XCTAssertTrue(HistoryFigures(values: ["dvRevenueEur": 3, "marketPremiumEur": 1]).hasDirectMarketing)
        XCTAssertFalse(HistoryFigures(values: ["curtailedPvKwh": 0, "negPriceQuarterHourCount": 0]).hasCurtailment)
    }

    /// Rein fest vergütet: Die Box schickt keine Werte der Direktvermarktung, nur den Durchschnittssatz.
    func testFixedFeedInIsNotDirectMarketing() {
        let f = HistoryFigures(values: ["exportRevenueEur": 28.74, "fixedFeedInCtKwh": 28.74])
        XCTAssertFalse(f.hasDirectMarketing)
        XCTAssertEqual(f.fixedFeedInCt, 28.74)
        XCTAssertNil(HistoryFigures(values: ["dvRevenueEur": 3, "marketPremiumEur": 1]).fixedFeedInCt)
    }

    // MARK: Vergleich

    private func slots(_ day: Date, count: Int, revenue: Double, skip: Set<Int> = []) -> [HistoryRow] {
        (0..<count).filter { !skip.contains($0) }.map { i in
            let d = day.addingTimeInterval(Double(i) * 900)
            return HistoryRow(key: "\(i)", label: "", date: d, values: ["exportRevenueEur": revenue, "gridCostEur": 0.01, "pvKwh": 0.5])
        }
    }
    private func daySummary(_ date: String, _ rows: [HistoryRow]) -> HistorySummary {
        HistorySummary(view: .day, date: date, kpis: ["exportRevenueEur": 999, "gridCostEur": 1, "autarky": 1], rows: rows, dayPrices: [])
    }

    func testRunningDayComparesOnlyUpToTheSameTime() throws {
        let cur = daySummary("2026-12-22", slots(at(2026, 12, 22), count: 43, revenue: 0.2))
        let prev = daySummary("2026-12-21", slots(at(2026, 12, 21), count: 96, revenue: 0.1))
        // 10:37: die Viertelstunde ab 10:30 läuft noch.
        let c = try XCTUnwrap(HistoryComparison.make(current: cur, previous: prev, now: at(2026, 12, 22, 10, 37), calendar: cal))
        XCTAssertEqual(c.scope, .untilMinute(10 * 60 + 30))
        XCTAssertEqual(c.delta(\.revenueEur) ?? 0, 4.2, accuracy: 1e-9, "42 Viertelstunden, nicht der ganze Vortag")
        XCTAssertNil(c.delta(\.autarkyPct), "Anteile kennt die Box je Viertelstunde nicht")
        XCTAssertNil(c.delta(\.batteryLossKwh))
    }

    func testNothingToCompareRightAfterMidnightOrWithGaps() {
        let prev = daySummary("2026-12-21", slots(at(2026, 12, 21), count: 96, revenue: 0.1))
        XCTAssertNil(HistoryComparison.make(current: daySummary("2026-12-22", slots(at(2026, 12, 22), count: 1, revenue: 1)), previous: prev, now: at(2026, 12, 22, 0, 9), calendar: cal))
        let gaps = daySummary("2026-12-22", slots(at(2026, 12, 22), count: 40, revenue: 1, skip: Set(4...19)))
        XCTAssertNil(HistoryComparison.make(current: gaps, previous: prev, now: at(2026, 12, 22, 10, 0), calendar: cal), "vier Stunden fehlen")
        let empty = daySummary("2026-12-21", [])
        XCTAssertNil(HistoryComparison.make(current: daySummary("2026-12-22", slots(at(2026, 12, 22), count: 40, revenue: 1)), previous: empty, now: at(2026, 12, 22, 10, 0), calendar: cal))
    }

    private func month(_ y: Int, _ m: Int, days: Int, revenue: Double, skip: Set<Int> = [], slotCount: Int? = nil) -> HistorySummary {
        let rows = (1...days).filter { !skip.contains($0) }.map { d -> HistoryRow in
            let key = String(format: "%04d-%02d-%02d", y, m, d)
            return HistoryRow(key: key, label: key, date: nil, values: ["exportRevenueEur": revenue, "gridCostEur": 1, "loadKwh": 10, "gridShareKwh": 4, "cycles": 0.5])
        }
        return HistorySummary(view: .month, date: String(format: "%04d-%02d-01", y, m), kpis: ["exportRevenueEur": 500, "gridCostEur": 50], rows: rows, dayPrices: [], slotCount: slotCount)
    }

    func testRunningMonthComparesCompletedDays() throws {
        let c = try XCTUnwrap(HistoryComparison.make(current: month(2026, 12, days: 22, revenue: 3), previous: month(2026, 11, days: 30, revenue: 2),
                                                     now: at(2026, 12, 22, 10, 37), calendar: cal))
        XCTAssertEqual(c.scope, .first(21), "der heutige Tag zählt nicht")
        XCTAssertEqual(c.delta(\.netEur) ?? 0, 21, accuracy: 1e-9)
        XCTAssertEqual(c.delta(\.autarkyPct) ?? -1, 0, accuracy: 1e-9)
        XCTAssertEqual(c.current.cycles ?? 0, 10.5, accuracy: 1e-9)
    }

    /// Die Zahlen sind von gestern 10 Uhr: Der 22. war damals nicht abgeschlossen, auch wenn er es jetzt ist.
    func testComparisonCountsOnlyWhatWasClosedWhenLoaded() throws {
        var cur = month(2026, 12, days: 22, revenue: 3, slotCount: 21 * 96 + 40)
        cur.loadedAt = at(2026, 12, 22, 10, 0)
        let c = try XCTUnwrap(HistoryComparison.make(current: cur, previous: month(2026, 11, days: 30, revenue: 2),
                                                     now: at(2026, 12, 23, 10, 0), calendar: cal))
        XCTAssertEqual(c.scope, .first(21))
    }

    /// Fertig ist ein Stand erst, wenn er nach dem Ende seines Zeitraums geholt wurde.
    func testASummaryIsFinalOnlyIfLoadedAfterItsPeriod() {
        var s = month(2026, 11, days: 30, revenue: 1)
        XCTAssertTrue(s.isFinal(calendar: cal), "ohne Zeitpunkt wie bisher")
        s.loadedAt = at(2026, 11, 30, 23, 59)
        XCTAssertFalse(s.isFinal(calendar: cal))
        s.loadedAt = at(2026, 12, 1)
        XCTAssertTrue(s.isFinal(calendar: cal))
    }

    func testMissingDayPreventsComparison() {
        let now = at(2026, 12, 22, 10, 0)
        XCTAssertNil(HistoryComparison.make(current: month(2026, 12, days: 22, revenue: 3), previous: month(2026, 11, days: 30, revenue: 2, skip: [7]), now: now, calendar: cal))
        XCTAssertNil(HistoryComparison.make(current: month(2026, 12, days: 22, revenue: 3, skip: [3]), previous: month(2026, 11, days: 30, revenue: 2), now: now, calendar: cal))
    }

    func testFieldMissingInOneRowHasNoDelta() throws {
        var cur = month(2026, 12, days: 22, revenue: 3)
        var v = cur.rows[4].values
        v["exportRevenueEur"] = nil
        var rows = cur.rows
        rows[4] = HistoryRow(key: rows[4].key, label: "", date: nil, values: v)
        cur = HistorySummary(view: .month, date: cur.date, kpis: cur.kpis, rows: rows, dayPrices: [])
        let c = try XCTUnwrap(HistoryComparison.make(current: cur, previous: month(2026, 11, days: 30, revenue: 2), now: at(2026, 12, 22, 10, 0), calendar: cal))
        XCTAssertNil(c.delta(\.revenueEur))
        XCTAssertNil(c.delta(\.netEur))
        XCTAssertNotNil(c.delta(\.importCostEur))
    }

    func testLongerRunningMonthStopsAtLengthOfPrevious() throws {
        // 31. März gegen Februar: verglichen werden 28 Tage.
        let c = try XCTUnwrap(HistoryComparison.make(current: month(2027, 3, days: 31, revenue: 3), previous: month(2027, 2, days: 28, revenue: 2),
                                                     now: at(2027, 3, 31, 12, 0), calendar: cal))
        XCTAssertEqual(c.scope, .first(28))
    }

    func testFinishedPeriodsUseTheBoxFigures() throws {
        let c = try XCTUnwrap(HistoryComparison.make(current: month(2026, 11, days: 30, revenue: 3, slotCount: 2880), previous: month(2026, 10, days: 31, revenue: 2, slotCount: 2980),
                                                     now: at(2026, 12, 22), calendar: cal))
        XCTAssertEqual(c.scope, .whole)
        XCTAssertEqual(c.current.revenueEur, 500)
        XCTAssertNil(HistoryComparison.make(current: month(2026, 11, days: 30, revenue: 3, slotCount: 2880), previous: month(2026, 10, days: 31, revenue: 2, slotCount: 900),
                                            now: at(2026, 12, 22), calendar: cal), "zwei Drittel des Vormonats fehlen")
    }

    func testOtherPeriodIsRefused() {
        let now = at(2026, 12, 22, 10, 0)
        XCTAssertNil(HistoryComparison.make(current: month(2026, 12, days: 22, revenue: 3), previous: month(2026, 10, days: 31, revenue: 2), now: now, calendar: cal), "nicht der direkt vorige Monat")
        XCTAssertNil(HistoryComparison.make(current: month(2026, 12, days: 22, revenue: 3), previous: daySummary("2026-12-21", []), now: now, calendar: cal))
    }

    func testBatteryLossDeltaNeedsStoredEnergyOnBothSides() {
        let a = HistoryFigures(values: ["batteryChargeKwh": 20, "batteryDischargeKwh": 12, "batteryStoredDeltaKwh": 6])
        let b = HistoryFigures(values: ["batteryChargeKwh": 20, "batteryDischargeKwh": 12])
        XCTAssertNil(HistoryComparison(scope: .whole, current: a, previous: b).delta(\.batteryLossKwh))
        XCTAssertEqual(HistoryComparison(scope: .whole, current: a, previous: a).delta(\.batteryLossKwh), 0)
    }

    // MARK: Demo füllt die Karten

    func testDemoFillsEveryCard() throws {
        var p = DemoPlant(state: .init(startedAt: demoDate(2026, 11, 24, 10)), calendar: demoCalendar())
        let now = ISO8601DateFormatter().date(from: "2026-11-24T13:00:00Z")!
        for view in HistoryPeriod.allCases {
            let r = p.respond("GET", "/api/history/summary?view=\(view.rawValue)&date=2026-11-24&lean=1", now: now)
            let s = try XCTUnwrap(HistorySummary.from(r.body, view: view, date: "2026-11-24"))
            let f = HistoryFigures(s)
            for (name, v) in [("netto", f.netEur), ("vermieden", f.avoidedEur), ("gestehung", f.generationCostEur), ("bilanz", f.grossReturnEur),
                              ("autarkie", f.autarkyPct), ("verlust", f.batteryLossKwh), ("zyklen", f.cycles), ("ausPv", f.loadFromPvKwh)] {
                XCTAssertNotNil(v, "\(view) \(name)")
            }
            // Die Box rechnet die Gesamtbilanz selbst; der Rechenweg der Karte muss dasselbe ergeben.
            XCTAssertEqual(f.grossReturnEur ?? 0, (f.netEur ?? 0) + (f.avoidedEur ?? 0) - (f.generationCostEur ?? 0), accuracy: 0.03, "\(view)")
            XCTAssertEqual((f.loadFromPvKwh ?? 0) + (f.loadFromBatteryKwh ?? 0) + (f.loadFromGridKwh ?? 0), f.loadKwh ?? -1, accuracy: 0.05, "\(view)")
            XCTAssertGreaterThanOrEqual(f.batteryLossKwh ?? -1, 0, "\(view)")
            XCTAssertEqual(f.hasDirectMarketing, view == .month || view == .year, "\(view)")
        }
    }
}
