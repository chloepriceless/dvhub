// ImportOutlookTests.swift — Bezugspreis-Prognose (GET /api/price/outlook)
// gegen die gemeinsamen Testdaten. Die erwarteten Werte rechnet der echte
// Server- und Web-Code (ios/tools/ansichten-testdaten.mjs).

import XCTest
@testable import DVhubLink

/// Testdaten, die sich beide Apps teilen: ios/docs/testdaten/.
enum SharedFixture {
    static func load(_ name: String, file: StaticString = #filePath) throws -> JSONValue {
        let ios = URL(fileURLWithPath: "\(file)").deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent()
        return try JSONValue.decode(Data(contentsOf: ios.appendingPathComponent("docs/testdaten/\(name)")))
    }
}

final class ImportOutlookTests: XCTestCase {
    func testMatchesServerAndWeb() throws {
        let cases = try XCTUnwrap(SharedFixture.load("bezugspreis-prognose.json")["cases"]?.array)
        XCTAssertEqual(cases.count, 5)
        for c in cases {
            let name = c["name"]?.string ?? "?"
            let parsed = ImportOutlook.from(status: Int(try XCTUnwrap(c["http"]?.int)), body: c["input"] ?? .null)
            guard let expected = c["expected"], !expected.isNull else {
                XCTAssertNil(parsed, name)
                continue
            }
            let o = try XCTUnwrap(parsed, name)
            XCTAssertEqual(o.status.rawValue, expected["status"]?.string, name)
            XCTAssertEqual(o.issuedAt, parseISODate(expected["issuedAt"]?.string), name)
            XCTAssertEqual(o.realUntil, parseISODate(expected["realUntil"]?.string), name)
            let slots = try XCTUnwrap(expected["slots"]?.array, name)
            XCTAssertEqual(o.slots.count, slots.count, name)
            for (got, want) in zip(o.slots, slots) {
                XCTAssertEqual(got.start.timeIntervalSince1970 * 1000, want["ts"]?.number, name)
                XCTAssertEqual(got.ct, want["p50"]?.number, name)
                XCTAssertEqual(got.band?.low, want["bandLow"]?.number, name)
                XCTAssertEqual(got.band?.high, want["bandHigh"]?.number, name)
            }
        }
    }

    func testWithoutPriceThereIsNothingToShow() throws {
        let cases = try XCTUnwrap(SharedFixture.load("bezugspreis-prognose.json")["cases"]?.array)
        let shown = cases.map { ImportOutlook.from(status: Int($0["http"]?.int ?? 0), body: $0["input"] ?? .null)?.hasPrices }
        XCTAssertEqual(shown, [true, true, false, false, nil])
    }

    func testFixedPricesWinAndMissingPricesStayGaps() throws {
        let t0 = 1_796_000_400_000.0   // volle Viertelstunde
        func slot(_ i: Double, _ p50: JSONValue) -> JSONValue { ["ts": .double(t0 + i * 900_000), "p50": p50, "p10": .null, "p90": .null] }
        let body: JSONValue = ["ok": true, "status": "cached", "hours": [], "importSlots": [slot(0, 30), slot(1, 31), slot(2, .null), slot(3, 33)]]
        let o = try XCTUnwrap(ImportOutlook.from(status: 200, body: body))
        XCTAssertEqual(o.status, .cached)
        // Für die erste Viertelstunde gibt es schon einen festen Preis.
        let start = Date(timeIntervalSince1970: t0 / 1000)
        let fixed = PricePoint(start: start, end: start.addingTimeInterval(900), ctKwh: 8, importCtKwh: 29)
        let runs = o.runs(excluding: [fixed])
        XCTAssertEqual(runs.map { $0.map(\.ct) }, [[31], [33]], "fester Preis gewinnt, die Lücke wird nicht überbrückt")
    }

    func testOtherAnswersAreNoForecast() {
        XCTAssertNil(ImportOutlook.from(status: 403, body: ["error": "forbidden"]), "ältere DVhub-Version")
        XCTAssertNil(ImportOutlook.from(status: 500, body: [:]))
        XCTAssertNil(ImportOutlook.from(status: 200, body: ["ok": false]))
        XCTAssertEqual(ImportOutlook.from(status: 200, body: ["ok": true, "status": "off"])?.status, .off)
        XCTAssertEqual(ImportOutlook.from(status: 200, body: ["ok": true, "status": "neu"])?.status, .unavailable, "unbekannter Status gilt nicht als verfügbar")
    }
}
