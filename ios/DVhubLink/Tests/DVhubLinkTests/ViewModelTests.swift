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

    func testNoChargingBeforeArrival() throws {
        let c = try cases("eauto-ladeplan.json")[0]
        var o = try XCTUnwrap(c["input"]?.object)
        // Das Auto ist unterwegs und kommt um 20:15 UTC; zwei Ladefenster sind geplant, eines davor.
        o["vehicle"] = ["connected": false, "plugged": false, "registered": true, "registrationMode": "always"]
        o["departure"] = ["enabled": true, "resolved": ["enabled": true, "arrivalAt": "2026-11-29T20:15:00.000Z", "departureAt": "2026-11-30T06:00:00.000Z", "targetSocPct": 60]]
        let ev = try XCTUnwrap(EVState.from(.object(o)))
        guard case .plan(let p) = ev.chargePlanState(at: date("2026-11-29T19:01:00Z")) else { return XCTFail("kein Plan") }
        XCTAssertEqual(p.windows.map(\.start), [date("2026-11-29T20:45:00Z")])
        XCTAssertTrue(p.steps.allSatisfy { $0.start >= date("2026-11-29T20:15:00Z") })
        XCTAssertTrue(p.droppedBeforeArrival)
        XCTAssertNil(p.energyKwh, "die Summe des Servers enthält Ladung, die nicht stattfinden kann")
        XCTAssertNil(p.socAtDeparture)
        XCTAssertNil(p.targetReachedAt)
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
