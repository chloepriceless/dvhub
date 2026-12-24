import XCTest
@testable import DVhubLink

/// Vergleich mit Pfeil und Wertung, Anteile zu 100 %.
final class FigureChangeTests: XCTestCase {
    override func setUpWithError() throws { catalogBundle = Bundle(for: FigureChangeTests.self) }
    override func tearDown() { catalogBundle = .module }

    private func euro(_ v: Double) -> String { String(format: "%.2f €", v) }
    private func change(_ k: KeyPath<HistoryFigures, Double?>, _ d: Double) -> FigureChange { .make(k, delta: d, format: euro) }

    func testDirectionOfJudgementPerFigure() {
        let good: [KeyPath<HistoryFigures, Double?>] = [\.netEur, \.grossReturnEur, \.revenueEur, \.avoidedEur, \.autarkyPct, \.pvKwh, \.fullLoadHours, \.dvRevenueEur]
        let bad: [KeyPath<HistoryFigures, Double?>] = [\.importCostEur, \.importKwh, \.batteryLossKwh, \.curtailedKwh]
        let neutral: [KeyPath<HistoryFigures, Double?>] = [\.loadKwh, \.exportKwh, \.cycles, \.generationCostEur]
        for k in good { XCTAssertEqual(change(k, 1).verdict, .better, "\(k)"); XCTAssertEqual(change(k, -1).verdict, .worse, "\(k)") }
        for k in bad { XCTAssertEqual(change(k, 1).verdict, .worse, "\(k)"); XCTAssertEqual(change(k, -1).verdict, .better, "\(k)") }
        for k in neutral { XCTAssertEqual(change(k, 1).verdict, .none, "\(k)"); XCTAssertEqual(change(k, 1).direction, .up) }
    }

    /// „Netzbezug −46,84 €“ und darunter „0,31 € mehr“: höhere Kosten, schlechter.
    func testCostsReadAsMoreOrLessNotAsSign() {
        let c = change(\.importCostEur, 0.31)
        XCTAssertEqual(c.direction, .up)
        XCTAssertEqual(c.text, "0.31 € mehr")
        XCTAssertEqual(c.spoken, "0.31 € mehr als im vorigen Zeitraum, schlechter")
        XCTAssertEqual(change(\.netEur, -2).spoken, "2.00 € weniger als im vorigen Zeitraum, schlechter")
        XCTAssertEqual(change(\.loadKwh, 2).spoken, "2.00 € mehr als im vorigen Zeitraum")
    }

    func testBelowTheShownDigitNothingChanged() {
        let c = change(\.netEur, 0.004)
        XCTAssertEqual(c.direction, .same)
        XCTAssertEqual(c.verdict, .none)
        XCTAssertEqual(c.text, "unverändert")
    }

    func testMissingFigureHasNoChange() {
        let c = HistoryComparison(scope: .whole, current: HistoryFigures(values: ["importKwh": 5]), previous: HistoryFigures(values: [:]))
        XCTAssertNil(c.change(\.importKwh, format: euro))
    }

    func testSharesAddUpToHundred() {
        XCTAssertEqual(Shares.percent([1, 1, 1]), [34, 33, 33])
        XCTAssertEqual(Shares.percent([42.5, 28.5, 29]), [43, 28, 29], "einzeln gerundet wären es 101 %")
        XCTAssertEqual(Shares.percent([0, 5, 0]), [0, 100, 0])
        for _ in 0..<500 {
            let parts = (0..<3).map { _ in Double.random(in: 0...50) }
            XCTAssertEqual(Shares.percent(parts)?.reduce(0, +), 100, "\(parts)")
        }
        XCTAssertNil(Shares.percent([0, 0, 0]))
        XCTAssertNil(Shares.percent([5, -1]))
    }

    /// Die Abschnitte des Balkens sind genau so breit wie die Prozente daneben.
    func testBarWidthsMatchTheShownPercents() {
        let w = Shares.widths([30, 44, 26], total: 104, gap: 2)
        XCTAssertEqual(w, [30, 44, 26])
        XCTAssertEqual(Shares.widths([70, 30, 0], total: 102, gap: 2), [70, 30, 0], "0 % ist kein Abschnitt")
        XCTAssertEqual(Shares.widths([99, 1, 0], total: 302, gap: 2), [297, 3, 0])
        XCTAssertEqual(Shares.widths([100, 0, 0], total: 50, gap: 2), [50, 0, 0])
    }
}
