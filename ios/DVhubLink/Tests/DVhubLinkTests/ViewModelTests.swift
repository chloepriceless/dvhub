// ViewModelTests.swift — Datenmodelle der Ansichten (ios/docs/ANSICHTEN.md)
// gegen die gemeinsamen Testdaten; erwartete Werte aus Server und Web.

import XCTest
@testable import DVhubLink

final class ViewModelTests: XCTestCase {
    private func cases(_ file: String) throws -> [JSONValue] { try XCTUnwrap(SharedFixture.load(file)["cases"]?.array) }
    private func date(_ s: String) -> Date { parseISODate(s)! }

    // MARK: Netzbezug heute

    func testGridTodayIsNotZeroWithoutMeter() throws {
        // So antwortet ein echter DVhub ohne Zählerwerte: day null, Mengen 0.
        let none = try XCTUnwrap(StatusDetail.from(status: ["costs": ["day": .null, "importKwh": 0, "exportKwh": 0, "costEur": 0]]))
        XCTAssertNil(none.importKwh)
        XCTAssertNil(none.exportKwh)
        XCTAssertNil(none.costEur)
        let now = date("2026-11-29T13:00:00Z")
        XCTAssertNil(none.gridToday(at: now))
    }

    func testGridTodayIsNeverNettedAndEndsWithTheDay() throws {
        let d = try XCTUnwrap(StatusDetail.from(status: ["costs": ["day": "2026-11-29", "importKwh": 12.5, "exportKwh": 0]]))
        let today = try XCTUnwrap(d.gridToday(at: date("2026-11-29T22:59:00Z")))
        XCTAssertEqual(today.importKwh, 12.5)
        XCTAssertEqual(today.exportKwh, 0, "gemessene 0 bleibt 0")
        XCTAssertNil(d.gridToday(at: date("2026-11-29T23:01:00Z")), "in Deutschland ist schon der 30.11.")
    }

    func testCourseIsHiddenWhenItContradictsTheMeter() {
        let start = date("2026-11-29T08:00:00Z")
        let points = (0..<12).map { (date: start.addingTimeInterval(Double($0) * 300), watts: 2000.0) }
        XCTAssertNotNil(GridToday.course(points, matching: 2.1))
        XCTAssertNil(GridToday.course(points, matching: 9), "Verlauf 2 kWh, Zähler 9 kWh: nur der Wert")
        XCTAssertNil(GridToday.course(points, matching: nil))
    }

    // MARK: Unbekannt ist nie 0

    func testZeroMoneyCountsOnlyWithAMeterDay() throws {
        func status(_ net: Double?, _ revenue: Double?, _ cost: Double?) throws -> LiveStatus {
            func v(_ d: Double?) -> JSONValue { d.map { .double($0) } ?? .null }
            return try XCTUnwrap(LiveStatus.from(["soc": 50, "todayNetEur": v(net), "todayRevenueEur": v(revenue), "todayCostEur": v(cost)]))
        }
        // Ohne Zählerwerte meldet die Box dreimal 0.
        XCTAssertEqual(TodayMoney(status: try status(0, 0, 0), meterCounted: false), TodayMoney.unknown)
        XCTAssertTrue(TodayMoney.isAmbiguous(try status(0, 0, 0)))
        // Mit Zählertag ist 0 ein Messwert.
        XCTAssertEqual(TodayMoney(status: try status(0, 0, 0), meterCounted: true).net, 0)
        // Erlös und Kosten heben sich auf: Das ist gemessen.
        let even = TodayMoney(status: try status(0, 1.5, 1.5), meterCounted: false)
        XCTAssertEqual(even.net, 0)
        XCTAssertEqual(even.revenue, 1.5)
        XCTAssertFalse(TodayMoney.isAmbiguous(try status(0, 1.5, 1.5)))
        // Nur ein Teil der Werte: Der Rest bleibt unbekannt und wird nicht ergänzt.
        let partial = TodayMoney(status: try status(nil, 2, nil), meterCounted: false)
        XCTAssertNil(partial.net)
        XCTAssertEqual(partial.revenue, 2)
        XCTAssertNil(partial.cost)
        XCTAssertFalse(TodayMoney.isAmbiguous(try status(nil, nil, nil)), "nichts da, nichts zu klären")
        XCTAssertEqual(TodayMoney.meterCounted(["day": "2026-11-29"]), true)
        XCTAssertEqual(TodayMoney.meterCounted(["day": .null]), false)
        XCTAssertNil(TodayMoney.meterCounted(["netEur": 0]), "ohne Angabe bleibt es offen")
    }

    func testARealZeroDayStaysVisible() throws {
        func status(revenue: JSONValue, cost: JSONValue, net: JSONValue = .null) throws -> LiveStatus {
            try XCTUnwrap(LiveStatus.from(["soc": 50, "todayNetEur": net, "todayRevenueEur": revenue, "todayCostEur": cost]))
        }
        // Ein echter 0-€-Tag: Der Zähler hat gezählt.
        let zero = TodayMoney(status: try status(revenue: 0, cost: 0, net: 0), meterCounted: true)
        XCTAssertEqual([zero.net, zero.revenue, zero.cost], [0, 0, 0])
        // Nur Erlös bzw. nur Kosten: Die gemessene 0 bleibt, der fehlende Wert bleibt leer.
        let revenueOnly = TodayMoney(status: try status(revenue: 0, cost: .null), meterCounted: true)
        XCTAssertEqual(revenueOnly.revenue, 0)
        XCTAssertNil(revenueOnly.cost)
        let costOnly = TodayMoney(status: try status(revenue: .null, cost: 0), meterCounted: true)
        XCTAssertEqual(costOnly.cost, 0)
        XCTAssertNil(costOnly.revenue)
        // Ohne Zählertag sagt auch eine einzelne 0 nichts.
        XCTAssertEqual(TodayMoney(status: try status(revenue: 0, cost: .null), meterCounted: false), .unknown)
    }

    func testCostsAreAskedOnlyWhenUnclearAndNotOnEveryFetch() async throws {
        let zero = try XCTUnwrap(LiveStatus.from(["soc": 50, "todayNetEur": 0, "todayRevenueEur": 0, "todayCostEur": 0]))
        let earned = try XCTUnwrap(LiveStatus.from(["soc": 50, "todayNetEur": 2, "todayRevenueEur": 2, "todayCostEur": 0]))
        let now = date("2026-11-29T10:00:00Z")
        var asked = 0
        func resolve(_ s: LiveStatus, _ box: String, _ cached: MeterCheck?, _ at: Date, _ answer: JSONValue?) async -> (TodayMoney, MeterCheck?) {
            await MeterCheck.resolve(status: s, boxId: box, cached: cached, now: at) { asked += 1; return answer }
        }
        // Eindeutig: keine Nachfrage.
        _ = await resolve(earned, "a", nil, now, nil)
        XCTAssertEqual(asked, 0)
        // Gezählt: gilt für den Rest des Tages.
        let (money, counted) = await resolve(zero, "a", nil, now, ["day": "2026-11-29"])
        XCTAssertEqual(money.net, 0)
        XCTAssertEqual(asked, 1)
        let later = await resolve(zero, "a", counted, date("2026-11-29T22:30:00Z"), nil)
        XCTAssertEqual(later.0.net, 0, "gemerkt: der echte 0-€-Tag bleibt sichtbar")
        XCTAssertEqual(asked, 1)
        // Neuer Tag oder andere Anlage: neu fragen.
        _ = await resolve(zero, "a", counted, date("2026-11-29T23:30:00Z"), nil)
        _ = await resolve(zero, "b", counted, now, nil)
        XCTAssertEqual(asked, 3)
        // Nicht gezählt: frühestens nach einer Stunde wieder fragen.
        let (none, missing) = await resolve(zero, "a", nil, now, ["day": .null])
        XCTAssertEqual(none, .unknown)
        XCTAssertEqual(asked, 4)
        _ = await resolve(zero, "a", missing, now.addingTimeInterval(1800), ["day": "2026-11-29"])
        XCTAssertEqual(asked, 4)
        let again = await resolve(zero, "a", missing, now.addingTimeInterval(3700), ["day": "2026-11-29"])
        XCTAssertEqual(asked, 5)
        XCTAssertEqual(again.0.net, 0)
        // Auch eine gescheiterte Nachfrage wird gemerkt, sonst fragte jeder Abruf erneut.
        let (unknown, failed) = await resolve(zero, "a", nil, now, nil)
        XCTAssertEqual(unknown, .unknown)
        XCTAssertEqual(asked, 6)
        _ = await resolve(zero, "a", failed, now.addingTimeInterval(900), nil)
        XCTAssertEqual(asked, 6)
    }

    func testGridNetNeedsBothDirectionsOrAClearOne() {
        XCTAssertEqual(GridNet.watts(importW: 300, exportW: 0), 300)
        XCTAssertEqual(GridNet.watts(importW: 0, exportW: 1200), -1200)
        XCTAssertEqual(GridNet.watts(importW: 0, exportW: 0), 0)
        XCTAssertEqual(GridNet.watts(importW: 300, exportW: nil), 300)
        XCTAssertEqual(GridNet.watts(importW: nil, exportW: 900), -900)
        XCTAssertNil(GridNet.watts(importW: 0, exportW: nil), "kein Bezug heißt nicht ausgeglichen")
        XCTAssertNil(GridNet.watts(importW: nil, exportW: 0))
        XCTAssertNil(GridNet.watts(importW: nil, exportW: nil))
    }

    func testHistoryMoneyWithoutValuesIsUnknown() throws {
        let none = try XCTUnwrap(HistorySummary.from(["kpis": ["pvKwh": 3]], view: .day, date: "2026-11-29"))
        XCTAssertNil(none.importCostEur)
        XCTAssertNil(none.exportRevenueEur)
        XCTAssertNil(none.netEur)
        let partial = try XCTUnwrap(HistorySummary.from(["kpis": ["exportRevenueEur": 2]], view: .day, date: "2026-11-29"))
        XCTAssertEqual(partial.exportRevenueEur, 2)
        XCTAssertNil(partial.netEur, "ohne Kosten kein Netto")
    }

    func testEnergySlotWithoutAnyFlowStaysAGap() throws {
        let body: JSONValue = ["kpis": [:], "charts": ["dayEnergyLines": [
            ["ts": "2026-11-29T10:00:00.000Z", "pvKwh": 1],
            ["ts": "2026-11-29T10:15:00.000Z", "solarDirectUseKwh": 0, "gridDirectUseKwh": 0],
        ]]]
        let s = try XCTUnwrap(HistorySummary.from(body, view: .day, date: "2026-11-29"))
        let slots = EnergyDay.slots(s, from: date("2026-11-28T23:00:00Z"), to: date("2026-11-29T23:00:00Z"), now: date("2026-11-29T12:00:00Z"))
        XCTAssertEqual(slots.map(\.start), [date("2026-11-29T10:15:00Z")], "ohne Flüsse eine Lücke, gemessene 0 bleibt")
    }

    // MARK: EOS-Plan

    func testEosPlanMatchesWeb() throws {
        for c in try cases("eos-plan.json") {
            let name = c["name"]?.string ?? "?"
            guard case .plan(let plan) = EosPlan.answer(status: 200, body: c["input"] ?? .null) else { XCTFail(name); continue }
            let e = try XCTUnwrap(c["expected"])
            func check(_ key: String, _ value: (EosPlan.Row) -> Double?) throws {
                let want = try XCTUnwrap(e[key]?.array, "\(name) \(key)")
                XCTAssertEqual(plan.rows.map { $0.start.timeIntervalSince1970 * 1000 }, want.compactMap { $0["x"]?.number }, "\(name) \(key)")
                XCTAssertEqual(plan.rows.map(value), want.map { $0["y"]?.number }, "\(name) \(key)")
            }
            try check("soc") { $0.socPct }
            try check("pv") { $0.pvKw }
            try check("load") { $0.loadKw }
            try check("feed") { $0.feedInKw }
            try check("import") { $0.importKw }
            XCTAssertEqual(plan.estimatedFrom, parseISODate(e["estimatedFrom"]?.string), name)
            XCTAssertEqual(plan.generatedAt, date("2026-11-29T12:58:00Z"), name)
        }
    }

    func testEosPlanGapsSlotsAndRecalculation() throws {
        let all = try cases("eos-plan.json")
        guard case .plan(let quarter) = EosPlan.answer(status: 200, body: all[0]["input"] ?? .null),
              case .plan(let hourly) = EosPlan.answer(status: 200, body: all[1]["input"] ?? .null) else { return XCTFail("kein Plan") }
        XCTAssertEqual(quarter.runs(\.pvKw).map(\.count), [1, 1], "Lücke trennt die Linie")
        XCTAssertEqual(quarter.runs(\.loadKw).map(\.count), [3])
        XCTAssertTrue(quarter.isCurrent)
        XCTAssertEqual(hourly.rows[0].end.timeIntervalSince(hourly.rows[0].start), 3600)
        XCTAssertEqual(hourly.rows.map(\.priceEstimated), [false, true])
        XCTAssertFalse(hourly.isCurrent)
    }

    func testEosPlanStates() {
        XCTAssertEqual(EosPlan.answer(status: 403, body: ["error": "pro_required"]), .proRequired)
        XCTAssertEqual(EosPlan.answer(status: 403, body: ["error": "forbidden"]), .unavailable(status: 403), "nicht jedes 403 heißt Pro")
        XCTAssertEqual(EosPlan.answer(status: 200, body: ["available": false, "reason": "eos_off", "output": .null]), .off)
        XCTAssertEqual(EosPlan.answer(status: 200, body: ["available": false, "reason": "eos_not_answering"]), .notAnswering)
        XCTAssertEqual(EosPlan.answer(status: 200, body: ["available": true, "output": ["rows": []]]), .noPlan)
    }

    // MARK: Ladeplan

    func testChargePlanMatchesServerAndWeb() throws {
        for c in try cases("eauto-ladeplan.json") {
            let name = c["name"]?.string ?? "?"
            let ev = try XCTUnwrap(EVState.from(c["input"] ?? .null), name)
            let e = try XCTUnwrap(c["expected"])
            let now = try XCTUnwrap(parseISODate(c["now"]?.string))
            guard e["hasEv"]?.bool == true else {
                XCTAssertNil(ev.chargePlan, name)
                XCTAssertEqual(ev.chargePlanState(at: now), .noPlan(nil), name)
                continue
            }
            guard case .plan(let p) = ev.chargePlanState(at: now) else { XCTFail(name); continue }
            XCTAssertEqual(p.energyKwh, e["energyKwh"]?.number, name)
            XCTAssertEqual(p.socAtDeparture, e["socAtDeparture"]?.number, name)
            XCTAssertEqual(p.targetReachedAt, parseISODate(e["targetReachedAt"]?.string), name)
            XCTAssertEqual(p.windows.map(\.kwh), try XCTUnwrap(e["windows"]?.array).compactMap { $0["kwh"]?.number }, name)
            XCTAssertEqual(p.windows.map(\.start), try XCTUnwrap(e["windows"]?.array).compactMap { parseISODate($0["start"]?.string) }, name)
            let steps = try XCTUnwrap(e["steps"]?.array)
            XCTAssertEqual(p.steps.map { $0.start.timeIntervalSince1970 * 1000 }, steps.compactMap { $0["start"]?.number }, name)
            XCTAssertEqual(p.steps.map { $0.end.timeIntervalSince1970 * 1000 }, steps.compactMap { $0["end"]?.number }, name)
            XCTAssertEqual(p.steps.map(\.powerW), steps.compactMap { $0["powerW"]?.number }, name)
        }
    }

    func testPlanThatStartsBeforeArrivalIsUnreliable() throws {
        let all = try cases("eauto-ankunft.json")
        XCTAssertEqual(all.count, 6)
        for c in all {
            let name = c["name"]?.string ?? "?"
            let ev = try XCTUnwrap(EVState.from(c["input"] ?? .null), name)
            switch (ev.chargePlanState(at: try XCTUnwrap(parseISODate(c["now"]?.string))), c["expected"]?.string) {
            case (.unreliable, "unreliable"): break
            case (.plan(let p), "plan"):
                // Nichts umgerechnet: genau das, was der Server geliefert hat.
                XCTAssertEqual(p, ev.chargePlan, name)
                XCTAssertFalse(p.windows.isEmpty, name)
            case (let got, let want): XCTFail("\(name): \(got) statt \(want ?? "?")")
            }
        }
    }

    func testChargePlanStatesFollowTheWeb() throws {
        func state(_ v: JSONValue) throws -> EVState.ChargePlanState { try XCTUnwrap(EVState.from(v)).chargePlanState(at: date("2026-11-29T19:00:00Z")) }
        XCTAssertEqual(try state(["optimizeEv": false]), .notPlanned)
        XCTAssertEqual(try state(["optimizeEv": true, "vehicle": ["registered": false, "preplanBlocked": "Vorplanung braucht EOS mit Ladestart"]]),
                       .blocked("Vorplanung braucht EOS mit Ladestart"))
        XCTAssertEqual(try state(["optimizeEv": true, "onlyWhenPlugged": true, "vehicle": ["registered": false, "plugged": false]]), .waitingForPlug)
        XCTAssertEqual(try state(["optimizeEv": true, "onlyWhenPlugged": true, "vehicle": ["registered": false, "plugged": true, "registrationReason": "kein Ladestand"]]),
                       .notRegistered("kein Ladestand"))
        XCTAssertEqual(try state(["optimizeEv": true, "plan": .null, "planError": "EOS antwortet nicht"]), .noPlan("EOS antwortet nicht"))
    }

    // MARK: Arbeitspreis

    func testTariffReportMatchesWeb() throws {
        func amount(_ s: String?) -> Double? { s.flatMap { Double($0.split(separator: " ").first ?? "") } }
        for c in try cases("arbeitspreis.json") {
            let name = c["name"]?.string ?? "?"
            let e = try XCTUnwrap(c["expected"])
            let t = try XCTUnwrap(HistorySummary.from(c["input"] ?? .null, view: .month, date: "2026-11-29")?.tariff, name)
            XCTAssertEqual(t.averageCt, amount(e["historyTariffAvg"]?.string), name)
            XCTAssertEqual(t.importCostEur, amount(e["historyTariffImportCost"]?.string), name)
            XCTAssertEqual(t.dynamicAverageCt, amount(e["historyTariffDynAvg"]?.string), name)
            XCTAssertEqual(t.slotAverageCt, amount(e["historyTariffDynTimeAvg"]?.string), name)
            let shift = e["historyTariffShift"]?.string ?? ""
            XCTAssertEqual(t.shiftCt, amount(shift).map { shift.hasSuffix("teurer") ? -$0 : $0 }, name)
            let savings = e["historyTariffSavings"]?.string ?? ""
            XCTAssertEqual(t.comparison?.savingsEur, amount(savings).map { savings.hasSuffix("mehr bezahlt") ? -$0 : $0 }, name)
            XCTAssertEqual(t.comparison?.fixedEur, amount(e["historyTariffFixedCost"]?.string), name)
            XCTAssertEqual(t.comparison?.actualEur, amount(e["historyTariffActualCost"]?.string), name)
        }
    }

    func testTariffStatesEstimatesAndPremium() throws {
        let reports = try cases("arbeitspreis.json").map { HistorySummary.from($0["input"] ?? .null, view: .month, date: "2026-11-29")?.tariff }
        XCTAssertEqual(reports.map { $0?.compareState }, [.compared, .compared, .noReference, .fixedOnly, .noImport])
        XCTAssertEqual(reports[0]?.estimatedSharePct, 25)
        XCTAssertEqual(reports[0]?.marketPremiumEur, 12.34, "Marktprämie steht für sich und steckt in keinem anderen Wert")
        let day = HistorySummary.from(try cases("arbeitspreis.json")[0]["input"] ?? .null, view: .day, date: "2026-11-29")
        XCTAssertNil(day?.tariff, "wie im Web nur Woche, Monat und Jahr")
    }

    // MARK: Doppelachse

    func testBothAxesShareZeroAndGridLines() throws {
        let a = try XCTUnwrap(DualAxis.fit(ct: -3...34, kw: -8...11))
        XCTAssertEqual(a.ctStep * Double(a.stepsUp) >= 34, true)
        XCTAssertEqual(a.kwStep * Double(a.stepsUp) >= 11, true)
        XCTAssertEqual(a.kwStep * Double(a.stepsDown) >= 8, true)
        // Eine Leistung liegt in ct-Einheiten auf derselben Höhe wie ihre Rasterlinie; 0 kW liegt auf 0 ct.
        XCTAssertEqual(a.plot(kw: 0), 0)
        XCTAssertEqual(a.plot(kw: a.kwStep * 2), a.ctStep * 2, accuracy: 1e-9)
        XCTAssertEqual(a.ctTicks.count, a.kwTicks.count)
        XCTAssertLessThanOrEqual(a.ctTicks.count, 8)
    }

    func testAxisWithoutEnergyNegativeOrEmptyValues() throws {
        let prices = try XCTUnwrap(DualAxis.fit(ct: 5...28, kw: nil))
        XCTAssertEqual(prices.stepsDown, 0)
        let negative = try XCTUnwrap(DualAxis.fit(ct: -12 ... -2, kw: nil))
        XCTAssertGreaterThanOrEqual(negative.ctStep * Double(negative.stepsDown), 12)
        XCTAssertGreaterThanOrEqual(negative.stepsUp, 1)
        XCTAssertNotNil(DualAxis.fit(ct: 0...0, kw: 0...0))
        XCTAssertNil(DualAxis.fit(ct: nil, kw: nil))
        let energyOnly = try XCTUnwrap(DualAxis.fit(ct: nil, kw: -4...6))
        XCTAssertEqual(energyOnly.plot(kw: energyOnly.kwStep), energyOnly.ctStep, accuracy: 1e-9)
    }
}
