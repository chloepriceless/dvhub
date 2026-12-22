// UnknownValuesTests.swift — „unbekannt ist nie 0“ in Widgets, Live-Aktivität und
// Kurzbefehlen. Mit DVHUB_SHOTS entstehen dieselben Ansichten als Bilder.

import XCTest
import SwiftUI
import WidgetKit
import DVhubLink
@testable import DVhub

@MainActor
final class UnknownValuesTests: XCTestCase {
    private let now = Date(timeIntervalSince1970: 1_796_000_000)

    private func snapshot(_ change: (inout WidgetSnapshot) -> Void) -> WidgetSnapshot {
        var s = WidgetSnapshot(boxName: "Test", boxId: "test", at: now, soc: 64, pvW: 2400, loadW: 700, gridImportW: 0, gridExportW: 1700,
                               batteryW: 0, todayNetEur: 1.2, todayRevenueEur: 1.5, todayCostEur: 0.3, emergencyStop: false, alarmsActive: 0)
        change(&s)
        return s
    }

    private var unknown: WidgetSnapshot {
        snapshot {
            $0.soc = nil; $0.pvW = nil; $0.loadW = nil; $0.gridImportW = nil; $0.gridExportW = nil; $0.batteryW = nil
            $0.todayNetEur = nil; $0.todayRevenueEur = nil; $0.todayCostEur = nil
        }
    }

    private func zeroStatus() throws -> LiveStatus {
        try XCTUnwrap(LiveStatus.from(["soc": 64, "todayNetEur": 0, "todayRevenueEur": 0, "todayCostEur": 0]))
    }

    func testWidgetMoney() throws {
        let status = try zeroStatus()
        let missing = WidgetSnapshot(status, money: TodayMoney(status: status, meterCounted: false), at: now, boxName: "Test", boxId: "test")
        XCTAssertNil(missing.todayNetEur)
        XCTAssertNil(missing.todayRevenueEur)
        XCTAssertFalse(missing.netTitle(now).contains("verdient"), "ohne Betrag nichts verdient: \(missing.netTitle(now))")
        // Ein echter 0-€-Tag bleibt sichtbar.
        let zero = WidgetSnapshot(status, money: TodayMoney(status: status, meterCounted: true), at: now, boxName: "Test", boxId: "test")
        XCTAssertEqual(zero.todayNetEur, 0)
    }

    func testGridInWidgetsActivityAndShortcut() {
        let partial = snapshot { $0.gridImportW = 0; $0.gridExportW = nil }
        for s in [unknown, partial] {
            XCTAssertNil(s.gridW)
            XCTAssertEqual(PlantOverviewIntent.gridText(s), String(localized: "Netz unbekannt"))
            let activity = EmergencyStopAttributes.ContentState(s, since: now)
            XCTAssertNil(activity.gridW)
            XCTAssertEqual(activity.gridTitle, String(localized: "Netz"))
        }
        let balanced = snapshot { $0.gridImportW = 0; $0.gridExportW = 0 }
        XCTAssertEqual(balanced.gridW, 0)
        XCTAssertEqual(PlantOverviewIntent.gridText(balanced), String(localized: "Netz ausgeglichen"))
        XCTAssertEqual(snapshot { _ in }.gridW, 1700)
        XCTAssertTrue(EmergencyStopAttributes.ContentState(snapshot { _ in }, since: now).exporting)
    }

    /// Ohne Akkuleistung ist der Akku nicht „in Ruhe“, sondern unbekannt.
    func testUnknownBatteryPowerIsNotIdle() {
        XCTAssertEqual(unknown.batteryText, Format.none)
        XCTAssertEqual(snapshot { $0.batteryW = 0 }.batteryText, String(localized: "Ruhe"))
    }

    /// Ohne Ladestand zeigt das runde Widget keine Skala — ihre Markierung stünde sonst auf 0.
    func testCircularWidgetHasNoScaleWithoutLevel() throws {
        XCTAssertEqual(try brightPixelsAtEdge(unknown), 0)
        // Gegenprobe: Bei gemessenen 0 % ist die Skala da.
        XCTAssertGreaterThan(try brightPixelsAtEdge(snapshot { $0.soc = 0 }), 0)
    }

    /// Helle Bildpunkte am Rand, wo die Skala liegt (außerhalb von 34 % der Kantenlänge um die Mitte).
    private func brightPixelsAtEdge(_ s: WidgetSnapshot) throws -> Int {
        let side = 140
        let renderer = ImageRenderer(content: StatusWidgetContent(snapshot: s, family: .accessoryCircular, now: now)
            .frame(width: 70, height: 70).background(Color.black).environment(\.colorScheme, .dark))
        renderer.scale = 2
        let image = try XCTUnwrap(renderer.cgImage)
        XCTAssertEqual([image.width, image.height], [side, side])
        var pixels = [UInt8](repeating: 0, count: side * side * 4)
        let drawn = pixels.withUnsafeMutableBytes { buffer -> Bool in
            guard let context = CGContext(data: buffer.baseAddress, width: side, height: side, bitsPerComponent: 8, bytesPerRow: side * 4,
                                          space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return false }
            context.draw(image, in: CGRect(x: 0, y: 0, width: side, height: side))
            return true
        }
        XCTAssertTrue(drawn)
        var count = 0
        for y in 0..<side {
            for x in 0..<side {
                let distance = hypot(Double(x) - Double(side) / 2, Double(y) - Double(side) / 2)
                let i = (y * side + x) * 4
                if distance > Double(side) * 0.34, pixels[i] > 150, pixels[i + 1] > 150, pixels[i + 2] > 150 { count += 1 }
            }
        }
        return count
    }

    /// „Lädt morgen 11:30“, aber „Morgen 11:30“ am Anfang.
    func testDayWordsInsideASentence() throws {
        let calendar = Calendar.current
        let noon = try XCTUnwrap(calendar.date(bySettingHour: 12, minute: 0, second: 0, of: Date()))
        let tomorrow = try XCTUnwrap(calendar.date(byAdding: .day, value: 1, to: noon))
        for (date, inside, start) in [(noon, String(localized: "heute"), String(localized: "Heute")),
                                      (tomorrow, String(localized: "morgen"), String(localized: "Morgen"))] {
            XCTAssertNotEqual(inside, start)
            XCTAssertTrue(EVView.when(date, inSentence: true).hasPrefix(inside + " "), EVView.when(date, inSentence: true))
            XCTAssertTrue(EVView.when(date).hasPrefix(start + " "), EVView.when(date))
        }
    }

    func testMeterCheckIsSharedAndHoldsNoCredentials() throws {
        let before = SharedStore.meterCheck
        defer { SharedStore.meterCheck = before }
        let check = MeterCheck(boxId: "test", counted: true, at: now)
        SharedStore.meterCheck = check
        XCTAssertEqual(SharedStore.meterCheck, check)
        let keys = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(check)) as? [String: Any]).keys
        XCTAssertEqual(Set(keys), ["boxId", "counted", "at"])
        SharedStore.meterCheck = nil
        XCTAssertNil(SharedStore.meterCheck)
    }

    /// Widgets und Live-Aktivität ohne Werte, mit einem Teil der Werte und an einem echten 0-€-Tag.
    func testRendersWithoutWidgetsShowingZero() throws {
        let cases: [(String, WidgetSnapshot)] = [
            ("ohne-werte", unknown),
            ("teilwerte", snapshot { $0.gridImportW = 0; $0.gridExportW = nil; $0.todayNetEur = nil; $0.todayCostEur = nil }),
            ("null-euro", snapshot { $0.todayNetEur = 0; $0.todayRevenueEur = 0; $0.todayCostEur = 0 }),
        ]
        for (name, s) in cases {
            let attributes = EmergencyStopAttributes(boxName: "Test", boxId: "test")
            let view = VStack(spacing: 12) {
                tile(StatusWidgetContent(snapshot: s, family: .systemMedium, now: now), 338, 158)
                HStack(spacing: 12) {
                    tile(StatusWidgetContent(snapshot: s, family: .systemSmall, now: now), 158, 158)
                    tile(MoneyWidgetContent(snapshot: s, family: .systemSmall, now: now), 158, 158)
                }
                HStack(spacing: 12) {
                    tile(StatusWidgetContent(snapshot: s, family: .accessoryRectangular, now: now), 170, 70)
                    tile(MoneyWidgetContent(snapshot: s, family: .accessoryRectangular, now: now), 170, 70)
                    tile(StatusWidgetContent(snapshot: s, family: .accessoryCircular, now: now), 70, 70)
                }
                EmergencyStopLockScreenView(attributes: attributes, state: .init(s, since: now), isStale: false)
                    .frame(width: 350).background(Color(hex: 0x1a0d12))
            }
            .padding()
            .background(Color.black)
            .environment(\.colorScheme, .dark)
            let renderer = ImageRenderer(content: view)
            renderer.scale = 2
            let image = try XCTUnwrap(renderer.uiImage, name)
            XCTAssertGreaterThan(image.size.width, 300)
            if let dir = ProcessInfo.processInfo.environment["DVHUB_SHOTS"] {
                try image.pngData()?.write(to: URL(fileURLWithPath: dir).appendingPathComponent("widgets-\(name).png"))
            }
        }
    }

    /// Ladeplan mit Ladung vor der Ankunft: nur der Hinweis. Zeiten relativ zu jetzt.
    func testUnreliableChargePlanRenders() throws {
        let iso = ISO8601DateFormatter()
        let start = Date(timeIntervalSince1970: (Date().timeIntervalSince1970 / 900).rounded(.up) * 900 + 3600)
        func at(_ minutes: Double) -> JSONValue { .string(iso.string(from: start.addingTimeInterval(minutes * 60))) }
        let body: JSONValue = [
            "ok": true, "optimizeEv": true, "maxChargeW": 11000,
            "vehicle": ["registered": true, "connected": false, "plugged": false, "registrationMode": "always"],
            "departure": ["enabled": true, "resolved": ["enabled": true, "arrivalAt": at(15), "departureAt": at(600), "targetSocPct": 60]],
            "plan": ["hasEv": true, "slotMinutes": 15, "energyKwh": 8.3,
                     "windows": [["start": at(0), "end": at(45), "avgW": 11000, "maxW": 11000, "kwh": 8.3]],
                     "slots": [["start": at(0), "powerW": 11000, "socPct": 50], ["start": at(15), "powerW": 11000, "socPct": 53]]],
        ]
        let ev = try XCTUnwrap(EVState.from(body))
        XCTAssertEqual(ev.chargePlanState(at: Date()), .unreliable)
        for scheme in [ColorScheme.light, .dark] {
            let renderer = ImageRenderer(content: ChargePlanCard(ev: ev).frame(width: 360).padding()
                .background(scheme == .dark ? Color.black : Color.white).environment(\.colorScheme, scheme))
            renderer.scale = 2
            let image = try XCTUnwrap(renderer.uiImage)
            // Nur Überschrift und Hinweis — mit Diagramm wäre die Karte viel höher.
            XCTAssertLessThan(image.size.height, 260)
            if let dir = ProcessInfo.processInfo.environment["DVHUB_SHOTS"] {
                try image.pngData()?.write(to: URL(fileURLWithPath: dir).appendingPathComponent("ladeplan-nicht-verlaesslich-\(scheme == .dark ? "dunkel" : "hell").png"))
            }
        }
    }

    private func tile<V: View>(_ view: V, _ width: CGFloat, _ height: CGFloat) -> some View {
        view.padding(12).frame(width: width, height: height).background(WidgetBackground())
            .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
    }
}
