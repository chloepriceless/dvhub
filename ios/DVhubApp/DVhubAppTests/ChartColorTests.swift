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
        ("Solar", PriceEnergyColors.solar), ("Akku", PriceEnergyColors.battery), ("Netz", PriceEnergyColors.grid),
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
    /// Akku #0E957A, Haus #DA5E1C; alles Übrige Fassung 2. Android nutzt dieselben.
    private let decided: [(String, UInt32, UInt32)] = [
        ("Solar", 0x967800, 0xb99b10), ("Akku", 0x017a5d, 0x0e957a), ("Netz", 0x3675ec, 0x4d8deb),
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

    /// Beide Stapel beginnen bei 0: Nur zwischen zwei Teilen liegt eine Grenze, nicht an der Nulllinie.
    func testSeamsLieBetweenTheParts() {
        XCTAssertEqual(PriceEnergyChart.seams([0, 2, 0, -1]), [2, -1])
        XCTAssertEqual(PriceEnergyChart.seams([0, 0]), [])
    }
}
