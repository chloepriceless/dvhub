// ChartColorTests.swift — Farben von „Preis und Energie“: Kontrast zur Karte,
// deckend, und gleiche Farben nur für gleiche Reihen. Abstände für normales
// Sehen und Farbfehlsichtigkeit prüft der Palettenprüfer außerhalb der App.

import XCTest
import SwiftUI
import DVhubLink
@testable import DVhub

@MainActor
final class ChartColorTests: XCTestCase {
    private let series: [(String, Color)] = [
        ("Solar", PriceEnergyColors.solar), ("Akku", PriceEnergyColors.battery), ("Netzbezug", PriceEnergyColors.gridImport),
        ("Einspeisung", PriceEnergyColors.gridExport),
        ("Haus", PriceEnergyColors.home), ("Börse", PriceEnergyColors.exchange), ("Bezug", PriceEnergyColors.imported),
    ]
    /// Karten beider Apps hinter dem Diagramm, dazu die ungünstigsten gemessenen Stellen der iOS-Karten
    /// (Leitstand; dunkel auch der Markt hinter der Legende, #2F3B4D).
    private let cards: [(UIUserInterfaceStyle, [UInt32])] = [
        (.light, [0xffffff, 0xdee2e9, 0xd5dbe6]), (.dark, [0x0e1830, 0x27303f, 0x27394b, 0x2f3b4d]),
    ]
    /// Hinter der Legende wird die Karte heller: #303C4E im Leitstand, wenn die Karte oben steht
    /// (gemessen 06.12., kleines und großes iPhone, 99. Perzentil L = 0,0445). Dort zählt der Rand der Farbfelder.
    private var legendCards: [(UIUserInterfaceStyle, [UInt32])] {
        cards.map { ($0.0, $0.0 == .dark ? $0.1 + [0x303c4e] : $0.1) }
    }

    /// Die entschiedenen Werte (ANSICHTEN.md „Farben“): hell Solar #967800, Haus #784100; dunkel Solar #B99B10,
    /// Akku #0E957A, Haus #DA5E1C; Netzbezug hell
    /// #C31D41, dunkel #FF8B8B; alles Übrige Fassung 2. Android nutzt dieselben.
    private let decided: [(String, UInt32, UInt32)] = [
        ("Solar", 0x967800, 0xb99b10), ("Akku", 0x017a5d, 0x0e957a), ("Netzbezug", 0xc31d41, 0xff8b8b),
        ("Einspeisung", 0x3675ec, 0x4d8deb),
        ("Haus", 0x784100, 0xda5e1c), ("Börse", 0x2a5089, 0x34dbff), ("Bezug", 0xce4791, 0xff7ac6),
    ]

    private func rgba(_ color: UIColor) -> [CGFloat] {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        XCTAssertTrue(color.getRed(&r, green: &g, blue: &b, alpha: &a))
        return [r, g, b, a]
    }

    private func resolved(_ color: Color, _ style: UIUserInterfaceStyle) -> [CGFloat] {
        rgba(UIColor(color).resolvedColor(with: UITraitCollection(userInterfaceStyle: style)))
    }

    private func luminance(_ c: [CGFloat]) -> Double {
        let l = c.prefix(3).map { v -> Double in
            let x = Double(v)
            return x <= 0.03928 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * l[0] + 0.7152 * l[1] + 0.0722 * l[2]
    }

    private func contrast(_ a: [CGFloat], _ b: [CGFloat]) -> Double {
        let (x, y) = (luminance(a), luminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    func testEveryColorIsOpaqueAndStandsOutOnEveryCard() {
        for (style, surfaces) in cards {
            for (name, color) in series {
                let c = resolved(color, style)
                XCTAssertEqual(c[3], 1, name)
                for hex in surfaces {
                    let ratio = contrast(c, rgba(UIColor(hex: hex)))
                    XCTAssertGreaterThanOrEqual(ratio, 3, "\(name) auf \(String(hex, radix: 16)): \(ratio)")
                }
            }
            XCTAssertEqual(resolved(PriceEnergyColors.surface, style)[3], 1, "der Saum ist deckend")
        }
    }

    /// Jedes Farbfeld der Legende hebt sich mit seinem Rand von der Karte ab, auch dort, wo die Karte heller ist.
    /// Die Farbe allein reicht dort nicht (Akku, Haus dunkel 2,97:1).
    func testLegendSwatchesStandOutOnEveryCard() {
        for (style, surfaces) in legendCards {
            let edge = resolved(PriceEnergyColors.legendEdge, style)
            XCTAssertEqual(edge[3], 1, "der Rand ist deckend")
            for hex in surfaces {
                let ratio = contrast(edge, rgba(UIColor(hex: hex)))
                XCTAssertGreaterThanOrEqual(ratio, 3, "Rand auf \(String(hex, radix: 16)): \(ratio)")
            }
        }
    }

    func testColorsAreTheDecidedOnes() {
        func hex(_ c: [CGFloat]) -> UInt32 { c.prefix(3).reduce(0) { ($0 << 8) | UInt32(($1 * 255).rounded()) } }
        for ((name, color), (decidedName, light, dark)) in zip(series, decided) {
            XCTAssertEqual(name, decidedName)
            XCTAssertEqual(String(hex(resolved(color, .light)), radix: 16), String(light, radix: 16), "\(name) hell")
            XCTAssertEqual(String(hex(resolved(color, .dark)), radix: 16), String(dark, radix: 16), "\(name) dunkel")
        }
    }

    func testEverySeriesHasItsOwnColor() {
        for (style, _) in cards {
            let colors = series.map { resolved($0.1, style).map { Int(($0 * 255).rounded()) } }
            XCTAssertEqual(Set(colors).count, series.count, "zwei Reihen mit derselben Farbe")
        }
    }

    /// Abstand zweier Farben (OKLab × 100), auch so, wie sie bei Protan- und Deutanopie erscheinen
    /// (Machado 2009, volle Stärke). Maßstab wie in ANSICHTEN.md „Farben“.
    private func distance(_ a: [CGFloat], _ b: [CGFloat], _ sight: [[Double]]) -> Double {
        func lab(_ c: [CGFloat]) -> [Double] {
            let l = c.prefix(3).map { v -> Double in
                let x = Double(v)
                return x <= 0.04045 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4)
            }
            let s = sight.map { row in min(max(zip(row, l).map { $0 * $1 }.reduce(0, +), 0), 1) }
            let x = cbrt(0.4122214708 * s[0] + 0.5363325363 * s[1] + 0.0514459929 * s[2])
            let y = cbrt(0.2119034982 * s[0] + 0.6806995451 * s[1] + 0.1073969566 * s[2])
            let z = cbrt(0.0883024619 * s[0] + 0.2817188376 * s[1] + 0.6299787005 * s[2])
            return [0.2104542553 * x + 0.793617785 * y - 0.0040720468 * z,
                    1.9779984951 * x - 2.428592205 * y + 0.4505937099 * z,
                    0.0259040371 * x + 0.7827717662 * y - 0.808675766 * z]
        }
        return 100 * sqrt(zip(lab(a), lab(b)).map { ($0 - $1) * ($0 - $1) }.reduce(0, +))
    }

    /// Netzbezug ist von jedem anderen Balken auch bei Farbfehlsichtigkeit zu unterscheiden (mindestens 15, dabei
    /// mindestens 6 mit zweitem Merkmal: Legende und Werte als Text) und von beiden Preislinien (mindestens 8;
    /// Linie gegen Balken unterscheidet schon die Form).
    func testGridImportKeepsItsDistance() {
        let normal: [[Double]] = [[1, 0, 0], [0, 1, 0], [0, 0, 1]]
        let protan: [[Double]] = [[0.152286, 1.052583, -0.204868], [0.114503, 0.786281, 0.099216], [-0.003882, -0.048116, 1.051998]]
        let deutan: [[Double]] = [[0.367322, 0.860646, -0.227968], [0.280085, 0.672501, 0.047413], [-0.011820, 0.042940, 0.968881]]
        for (style, _) in cards {
            let red = resolved(PriceEnergyColors.gridImport, style)
            for (name, color) in series where name != "Netzbezug" {
                let other = resolved(color, style)
                let line = name == "Börse" || name == "Bezug"
                let seen = distance(red, other, normal)
                XCTAssertGreaterThanOrEqual(seen, line ? 8 : 15, "Netzbezug gegen \(name): \(seen)")
                for sight in [protan, deutan] {
                    let weak = distance(red, other, sight)
                    XCTAssertGreaterThanOrEqual(weak, line ? 8 : 6, "Netzbezug gegen \(name), farbfehlsichtig: \(weak)")
                }
            }
        }
    }

    /// Im Diagramm ist das Netz über null Bezug (rot), darunter Einspeisung (blau).
    func testGridBarsTakeTheColorOfTheirDirection() {
        XCTAssertEqual(EnergySeries(.grid, isSource: true), .gridImport)
        XCTAssertEqual(EnergySeries(.grid, isSource: false), .gridExport)
        XCTAssertEqual(EnergySeries(.battery, isSource: true), EnergySeries(.battery, isSource: false))
    }

    /// Beide Stapel beginnen bei 0: Nur zwischen zwei Teilen liegt eine Grenze, nicht an der Nulllinie.
    func testSeamsLieBetweenTheParts() {
        XCTAssertEqual(PriceEnergyChart.seams([0, 2, 0, -1]), [2, -1])
        XCTAssertEqual(PriceEnergyChart.seams([0, 0]), [])
    }
}

/// Die Werte unter „Einspeisung und Bezug“: Netzbezug und Einspeisung sind zwei eigene, immer sichtbare Werte.
@MainActor
final class PriceEnergyReadoutTests: XCTestCase {
    private let start = Date(timeIntervalSince1970: 1_800_000_000)

    private func slot(import imported: Double = 0, export: Double = 0) -> EnergySlot {
        EnergySlot(start: start, end: start.addingTimeInterval(900), solarToGridKwh: export, gridToHomeKwh: imported)
    }

    private func texts(_ s: EnergySlot?) -> [String: String] {
        Dictionary(PriceEnergyReadout.energyValues(s).map { ($0.name, $0.text) }, uniquingKeysWith: { a, _ in a })
    }

    func testFiveValuesInFixedOrder() {
        for s in [slot(import: 0.9), slot(export: 0.3), slot(), nil] {
            XCTAssertEqual(PriceEnergyReadout.energyValues(s).map(\.name), ["Solar", "Haus", "Akku", "Netzbezug", "Einspeisung"])
        }
    }

    /// Bezug und Einspeisung derselben Viertelstunde werden nicht gegeneinander verrechnet.
    func testImportAndExportStaySeparate() {
        let t = texts(slot(import: 0.9, export: 0.3))
        XCTAssertEqual(t["Netzbezug"], "3,6 kW · 0,90 kWh")
        XCTAssertEqual(t["Einspeisung"], "1,2 kW · 0,30 kWh")
    }

    func testTheOtherDirectionShowsZeroAndMissingValuesShowADash() {
        XCTAssertEqual(texts(slot(import: 0.9))["Einspeisung"], "0,0 kW · 0,00 kWh")
        XCTAssertEqual(texts(slot(export: 0.3))["Netzbezug"], "0,0 kW · 0,00 kWh")
        XCTAssertEqual(PriceEnergyReadout.energyValues(nil).map(\.text), Array(repeating: Format.none, count: 5))
    }

    func testVoiceOverNamesImportAndExport() {
        let text = PriceEnergyReadout.spoken(points: [], energy: [slot(import: 0.9)], at: start)
        XCTAssertTrue(text.contains("Netzbezug 3,6 kW · 0,90 kWh, Einspeisung 0,0 kW · 0,00 kWh"), text)
    }
}
