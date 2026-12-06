// DemoViewsTests.swift — die Beispielanlage liefert alles, was die Ansichten
// aus ios/docs/ANSICHTEN.md brauchen: gelesen mit denselben Parsern wie eine
// echte Box, und die Werte passen zueinander.

import XCTest
@testable import DVhubLink

final class DemoViewsTests: XCTestCase {
    private let start = demoDate(2026, 11, 24, 10)

    private func plant() -> DemoPlant { DemoPlant(state: .init(startedAt: start), calendar: demoCalendar()) }

    private func get(_ p: inout DemoPlant, _ path: String, _ now: Date) -> LinkResponse { p.respond("GET", path, now: now) }

    func testEosPlanShowsWhenItWasMadeAndWhereEstimatesBegin() throws {
        var p = plant()
        let now = demoDate(2026, 11, 24, 10)
        let r = get(&p, "/api/eos/plan?rows=192", now)
        guard case .plan(let plan) = EosPlan.answer(status: r.status, body: r.body) else { return XCTFail("kein Plan") }
        XCTAssertTrue(plan.isCurrent)
        XCTAssertLessThanOrEqual(try XCTUnwrap(plan.generatedAt), now)
        // Feste Preise gibt es bis zum Ende von morgen, danach sind sie geschätzt.
        XCTAssertEqual(plan.estimatedFrom, demoDate(2026, 11, 26, 0))
        XCTAssertEqual(plan.rows.first { $0.priceEstimated }?.start, demoDate(2026, 11, 26, 0))
        // Der Preis im Plan ist der Bezugspreis, nicht der Börsenpreis.
        XCTAssertEqual(plan.rows[0].priceCt ?? 0, DemoWorld.importCt(spot: p.world.spotCt(at: now)), accuracy: 0.011)
    }

    func testChargePlanReachesTheTargetWithinItsWindows() throws {
        for (hour, minute) in [(0, 30), (9, 0), (14, 0), (22, 0)] {
            for day in 24...29 {
                var p = plant()
                let now = demoDate(2026, 11, day, hour, minute)
                let ev = try XCTUnwrap(EVState.from(get(&p, "/api/ev", now).body))
                let at = "\(day).11. \(hour):\(minute)"
                guard case .plan(let plan) = ev.chargePlanState(at: now) else { XCTFail("kein Ladeplan \(at)"); continue }
                XCTAssertEqual(plan.windows.reduce(0) { $0 + $1.kwh }, plan.energyKwh ?? -1, accuracy: 0.11, at)
                XCTAssertTrue(plan.slots.allSatisfy { (0...100).contains($0.socPct ?? -1) && (0...11_000).contains($0.powerW ?? -1) }, at)
                if let departure = ev.nextDeparture, let target = ev.nextTargetSocPct {
                    XCTAssertTrue(plan.windows.allSatisfy { $0.start < departure }, at)
                    if let soc = plan.socAtDeparture { XCTAssertGreaterThanOrEqual(soc, target - 0.1, at) }
                }
            }
        }
    }

    func testChargePlanFollowsTheControls() throws {
        var p = plant()
        let now = demoDate(2026, 11, 24, 14)
        let before = try XCTUnwrap(EVState.from(get(&p, "/api/ev", now).body)?.chargePlan?.energyKwh)
        _ = p.respond("POST", "/api/ev", body: EVEdit.once(at: demoDate(2026, 11, 24, 20), minSocPct: 100, now: now), now: now)
        let ev = try XCTUnwrap(EVState.from(get(&p, "/api/ev", now).body))
        XCTAssertGreaterThan(try XCTUnwrap(ev.chargePlan?.energyKwh), before + 5, "höheres Ziel, mehr Ladung")
        let steps = try XCTUnwrap(ev.chargePlan).steps
        XCTAssertFalse(steps.isEmpty, "ohne Ladezeiten sagt der Vergleich nichts")
        XCTAssertTrue(steps.allSatisfy { $0.start < demoDate(2026, 11, 24, 20) })
        _ = p.respond("POST", "/api/ev", body: EVEdit.optimize(false), now: now)
        XCTAssertEqual(EVState.from(get(&p, "/api/ev", now).body)?.chargePlanState(at: now), .notPlanned)
    }

    func testNoChargingWhileTheCarIsAway() throws {
        var p = plant()
        let now = demoDate(2026, 11, 24, 7, 30)
        let ev = try XCTUnwrap(EVState.from(get(&p, "/api/ev", now).body))
        XCTAssertEqual(ev.vehicle.plugged, false)
        guard case .plan(let plan) = ev.chargePlanState(at: now) else { return XCTFail("kein Plan") }
        XCTAssertFalse(plan.steps.isEmpty, "ohne Ladezeiten sagt der Vergleich nichts")
        XCTAssertTrue(plan.steps.allSatisfy { $0.start >= demoDate(2026, 11, 24, 8, 30) })
    }

    func testTariffFitsTheBilledImport() throws {
        var p = plant()
        for (view, date) in [(HistoryPeriod.week, "2026-11-18"), (.month, "2026-11-24"), (.year, "2026-11-24")] {
            let r = get(&p, "/api/history/summary?view=\(view.rawValue)&date=\(date)", start)
            let s = try XCTUnwrap(HistorySummary.from(r.body, view: view, date: date))
            let t = try XCTUnwrap(s.tariff, view.rawValue)
            let kwh = try XCTUnwrap(t.importKwh), average = try XCTUnwrap(t.averageCt)
            XCTAssertEqual(kwh * average / 100, try XCTUnwrap(t.importCostEur), accuracy: 0.02 + kwh * 0.0001, view.rawValue)
            XCTAssertEqual(t.importCostEur ?? -1, s.importCostEur ?? -2, accuracy: 0.011, view.rawValue)
            XCTAssertEqual(t.compareState, .compared, view.rawValue)
            let c = try XCTUnwrap(t.comparison)
            XCTAssertEqual(c.savingsEur, try XCTUnwrap(c.fixedEur) - XCTUnwrap(c.actualEur), accuracy: 0.011)
            XCTAssertNotNil(t.shiftCt)
            XCTAssertNotNil(t.baseFeeEur)
        }
    }

    func testWeekWithoutImportHasNoAverage() throws {
        var p = plant()
        // Sonnige Tage seit Montag: kein Netzbezug, also kein Durchschnitt (nicht 0).
        let r = get(&p, "/api/history/summary?view=week&date=2026-11-24", start)
        let t = try XCTUnwrap(HistorySummary.from(r.body, view: .week, date: "2026-11-24")?.tariff)
        XCTAssertEqual(t.importKwh, 0)
        XCTAssertNil(t.averageCt)
        XCTAssertNil(t.dynamicAverageCt)
        XCTAssertNil(t.shiftCt)
        XCTAssertEqual(t.compareState, .noImport)
    }

    func testImportOutlookStartsAfterTheFixedPrices() throws {
        var p = plant()
        let r = get(&p, "/api/price/outlook", start)
        let o = try XCTUnwrap(ImportOutlook.from(status: r.status, body: r.body))
        XCTAssertEqual(o.status, .live)
        XCTAssertTrue(o.hasPrices)
        XCTAssertEqual(o.realUntil, demoDate(2026, 11, 26, 0))
        XCTAssertEqual(o.slots.first?.start, o.realUntil)
        XCTAssertTrue(o.slots.allSatisfy { s in s.band.map { $0.low <= (s.ct ?? 0) && (s.ct ?? 0) <= $0.high } ?? false })
        XCTAssertEqual(o.runs().count, 1, "ohne Lücken")
        XCTAssertLessThanOrEqual(try XCTUnwrap(o.issuedAt), start)
    }
}
