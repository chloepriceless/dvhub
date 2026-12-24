// PriceEnergyChart.swift — Preis und Energie eines Tages in EINEM Diagramm
// (Markt). Links ct/kWh, rechts kW, mit gemeinsamer Nulllinie
// und gemeinsamem Raster (`DualAxis` im Paket, dort getestet).
//
// Unterscheidbar auch ohne Farbe: Energie sind Balken, der Börsenpreis ist eine
// durchgezogene, der Bezugspreis eine gestrichelte Linie.
// Beschreibung für beide Apps: ios/docs/ANSICHTEN.md.

import SwiftUI
import Charts
import UIKit
import DVhubLink

/// Farben nur für „Preis und Energie“ samt Legende, in beiden Apps gleich.
/// Geprüft auf den Kartenfarben beider Apps, auch an der ungünstigsten Stelle
/// des Verlaufs (ChartColorTests). Balken und Saum sind immer deckend: Eine
/// Linie hat auf manchen Balken sonst keinen Kontrast.
enum PriceEnergyColors {
    static let solar = Brand.adaptive(0xb99b10, 0x967800)
    static let battery = Brand.adaptive(0x0e957a, 0x017a5d)
    /// Ins Netz (blau) und aus dem Netz (rot) sind zwei Reihen. Das Warnrot der App selbst liegt bei
    /// Farbfehlsichtigkeit zu nah an Solar und Akku, deshalb ein eigener Ton derselben Familie (ChartColorTests).
    static let gridExport = Brand.adaptive(0x4d8deb, 0x3675ec)
    static let gridImport = Brand.adaptive(0xff8b8b, 0xc31d41)
    static let home = Brand.adaptive(0xda5e1c, 0x784100)
    static let exchange = Brand.adaptive(0x34dbff, 0x2a5089)
    static let imported = Brand.adaptive(0xff7ac6, 0xce4791)
    /// Kartenfarbe hinter dem Diagramm, aus Bildern gemessen. Sie trennt Linien und Balken.
    static let surface = Brand.adaptive(0x27303f, 0xdee2e9)
    /// Rand der Farbfelder in der Legende. Hinter der Legende wird die Karte heller als hinter dem Diagramm
    /// (dunkel bis #303C4E); dort erreichen Akku und Haus allein nur 2,97:1. Der Rand in Textfarbe hebt jedes
    /// Feld sicher ab, die Farben selbst bleiben (Entscheidung 06.12.).
    static let legendEdge = Brand.text

    static func color(_ s: EnergySeries) -> Color {
        switch s {
        case .solar: return solar
        case .home: return home
        case .battery: return battery
        case .gridImport: return gridImport
        case .gridExport: return gridExport
        }
    }
}

/// Die fünf Energiereihen in der Reihenfolge der Ablesung. Das Netz zählt doppelt: Bezug und Einspeisung.
enum EnergySeries: CaseIterable {
    case solar, home, battery, gridImport, gridExport

    /// Das Netz als Quelle (über null) ist Bezug, als Ziel (darunter) Einspeisung.
    init(_ party: EnergyParty, isSource: Bool) {
        switch party {
        case .solar: self = .solar
        case .home: self = .home
        case .battery: self = .battery
        case .grid: self = isSource ? .gridImport : .gridExport
        }
    }
}

struct PriceEnergyChart: View {
    let points: [TariffPoint]
    let energy: [EnergySlot]
    let domain: ClosedRange<Date>
    @Binding var selection: Date?
    /// Kleine Fassung (Leitstand): weniger Uhrzeiten.
    var compact = false
    @Environment(\.dynamicTypeSize) private var typeSize

    private var axis: DualAxis? {
        let ct = points.flatMap { [$0.exportCt, $0.importCt].compactMap { $0 } }
        let hasEnergy = EnergyDay.hasFlows(energy)
        let extent = EnergyDay.extentKw(energy)
        return DualAxis.fit(ct: ct.isEmpty ? nil : min(0, ct.min() ?? 0)...max(0, ct.max() ?? 0),
                            kw: hasEnergy ? -extent.down...extent.up : nil, maxSteps: compact ? 5 : 7)
    }

    var body: some View {
        if let axis {
            chart(axis)
        } else {
            Text("Noch keine Werte für diesen Tag.").font(.footnote).foregroundStyle(Brand.text2)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }

    private func chart(_ axis: DualAxis) -> some View {
        let now = Date()
        let hasEnergy = EnergyDay.hasFlows(energy)
        return Chart {
            ForEach(energy) { s in
                let gap = s.end.timeIntervalSince(s.start) * 0.08
                ForEach(s.bars) { b in
                    RectangleMark(xStart: .value("Beginn", b.start.addingTimeInterval(gap)), xEnd: .value("Ende", b.end.addingTimeInterval(-gap)),
                                  yStart: .value("von", axis.plot(kw: b.fromKw)), yEnd: .value("bis", axis.plot(kw: b.toKw)))
                        .foregroundStyle(PriceEnergyColors.color(EnergySeries(b.party, isSource: b.isSource)))
                }
                // Schmaler Abstand zwischen den Teilen eines Stapels.
                ForEach(Self.seams(s.bars.map(\.fromKw)), id: \.self) { kw in
                    RuleMark(xStart: .value("Beginn", s.start), xEnd: .value("Ende", s.end), y: .value("Grenze", axis.plot(kw: kw)))
                        .foregroundStyle(PriceEnergyColors.surface).lineStyle(StrokeStyle(lineWidth: 1))
                }
            }
            if hasEnergy {
                RuleMark(y: .value("Null", 0.0)).foregroundStyle(PriceEnergyColors.surface).lineStyle(StrokeStyle(lineWidth: 2))
            }
            RuleMark(y: .value("Null", 0.0)).foregroundStyle(Brand.text2.opacity(0.8)).lineStyle(StrokeStyle(lineWidth: 1))
            if domain.contains(now), hasEnergy {
                // „Jetzt“ ist so gelb wie Solar: Der Saum trennt die Linie vom Balken. Er liegt unter
                // den Preislinien, sonst sähe er dort wie eine Datenlücke aus.
                RuleMark(x: .value("Jetzt", now)).foregroundStyle(PriceEnergyColors.surface).lineStyle(StrokeStyle(lineWidth: 4))
            }
            line("Börse", \.exportCt, PriceEnergyColors.exchange, dash: [])
            line("Bezug", \.importCt, PriceEnergyColors.imported, dash: [5, 3])
            if domain.contains(now) {
                RuleMark(x: .value("Jetzt", now)).foregroundStyle(Brand.now).lineStyle(StrokeStyle(lineWidth: 1.5))
                    .annotation(position: .top, spacing: 1, overflowResolution: .init(x: .fit(to: .chart), y: .disabled)) {
                        Text("jetzt").font(.caption2.weight(.bold)).foregroundStyle(Brand.now)
                    }
            }
            if let selection {
                RuleMark(x: .value("Auswahl", selection)).foregroundStyle(Brand.text).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3]))
            }
        }
        .chartLegend(.hidden)
        .chartXScale(domain: domain)
        .chartYScale(domain: axis.ctDomain)
        .chartXAxis { MarketHourAxis(everyHours: typeSize.isAccessibilitySize ? 12 : (compact ? 6 : 3)) }
        .chartYAxis {
            AxisMarks(position: .leading, values: axis.ctTicks) { value in
                AxisGridLine().foregroundStyle(Brand.hairline)
                AxisValueLabel { if let v = value.as(Double.self) { tick(v, step: axis.ctStep) } }
            }
            if hasEnergy {
                // Dieselben Linien, rechts als kW. Unter null liegt eine Menge, kein Minus.
                AxisMarks(position: .trailing, values: axis.ctTicks) { value in
                    AxisValueLabel { if let v = value.as(Double.self) { tick(abs(v / axis.ctStep * axis.kwStep), step: axis.kwStep) } }
                }
            }
        }
        .chartTouchSelection($selection, slots: slots)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(hasEnergy ? Text("Preise und Energie im Tagesverlauf") : Text("Preise im Tagesverlauf"))
        .accessibilityValue(PriceEnergyReadout.spoken(points: points, energy: energy, at: selection ?? now))
        .accessibilityHint("Nach oben oder unten streichen wechselt den Zeitabschnitt")
        .accessibilityAdjustableAction { direction in step(direction == .increment ? 1 : -1) }
        .accessibilityChartDescriptor(TimeSeriesDescriptor(
            title: String(localized: "Preise im Tagesverlauf"),
            summary: ChartSummary.lowHigh(points.map { ($0.start, $0.exportCt) }, format: Format.ct),
            yTitle: String(localized: "Cent je Kilowattstunde"),
            series: [.init(name: String(localized: "Börse"), points: points.map { ($0.start, $0.exportCt) }),
                     .init(name: String(localized: "Bezug"), points: points.compactMap { p in p.importCt.map { (p.start, $0) } })]
                .filter { !$0.points.isEmpty },
            format: Format.ct))
    }

    private func tick(_ v: Double, step: Double) -> some View {
        Text(v.formatted(.number.precision(.fractionLength(step == step.rounded() ? 0 : 1)).locale(Format.locale)))
            .font(.caption2.monospacedDigit()).foregroundStyle(Brand.text2)
    }

    /// Stufenlinie; eine Lücke trennt sie. Ein Saum hebt sie von den Balken ab.
    private func line(_ name: String, _ value: @escaping (TariffPoint) -> Double?, _ color: Color, dash: [CGFloat]) -> some ChartContent {
        let runs = Self.runs(points, value)
        return ForEach([true, false], id: \.self) { halo in
            ForEach(Array(runs.enumerated()), id: \.offset) { i, run in
                ForEach(Array(run.enumerated()), id: \.offset) { _, p in
                    LineMark(x: .value("Zeit", p.0), y: .value("ct/kWh", p.1), series: .value("Reihe", "\(name)-\(i)-\(halo)"))
                        .interpolationMethod(.stepEnd)
                        .foregroundStyle(halo ? PriceEnergyColors.surface : color)
                        .lineStyle(StrokeStyle(lineWidth: halo ? 5 : 2.2, lineCap: .butt, lineJoin: .round, dash: halo ? [] : dash))
                }
            }
        }
    }

    /// Grenzen zwischen zwei Teilen desselben Stapels. Die Nulllinie und das Ende des Stapels gehören nicht dazu.
    static func seams(_ fromKw: [Double]) -> [Double] { fromKw.filter { $0 != 0 } }

    static func runs(_ points: [TariffPoint], _ value: (TariffPoint) -> Double?) -> [[(Date, Double)]] {
        var out: [[(Date, Double)]] = []
        var end: Date?
        for p in points {
            guard let v = value(p) else { continue }
            if let e = end, abs(p.start.timeIntervalSince(e)) < 1, !out.isEmpty {
                // Der Punkt am Ende des vorigen Abschnitts weicht dem Beginn des nächsten.
                out[out.count - 1].removeLast()
                out[out.count - 1] += [(p.start, v), (p.end, v)]
            } else {
                out.append([(p.start, v), (p.end, v)])
            }
            end = p.end
        }
        return out
    }

    // MARK: Auswahl

    private var slots: [Date] { Array(Set(points.map(\.start) + energy.map(\.start))).sorted() }

    private func step(_ by: Int) {
        let all = slots
        guard !all.isEmpty else { return }
        let i = all.lastIndex { $0 <= (selection ?? Date()) } ?? 0
        selection = all[min(max(i + by, 0), all.count - 1)]
    }
}

extension View {
    /// Zeitabschnitt wählen: antippen (noch einmal hebt die Auswahl auf) oder halten und ziehen.
    func chartTouchSelection(_ selection: Binding<Date?>, slots: [Date]) -> some View {
        modifier(ChartTouchSelection(selection: selection, slots: slots))
    }
}

private struct ChartTouchSelection: ViewModifier {
    @Binding var selection: Date?
    let slots: [Date]

    private func slotStart(_ d: Date?) -> Date? { d.flatMap { x in slots.last { $0 <= x } } }

    func body(content: Content) -> some View {
        content
            .chartOverlay { proxy in
                GeometryReader { geo in
                    Color.clear.contentShape(Rectangle())
                        .gesture(ChartTouch(hold: false) { pick($0, proxy, geo, toggle: true) })
                        .gesture(ChartTouch(hold: true) { pick($0, proxy, geo, toggle: false) })
                }
            }
            .sensoryFeedback(.selection, trigger: slotStart(selection))
    }

    private func pick(_ location: CGPoint, _ proxy: ChartProxy, _ geo: GeometryProxy, toggle: Bool) {
        guard let frame = proxy.plotFrame else { return }
        let x = min(max(location.x - geo[frame].minX, 0), geo[frame].width - 0.5)
        guard let date: Date = proxy.value(atX: x) else { return }
        selection = toggle && selection != nil && slotStart(date) == slotStart(selection) ? nil : date
    }
}

/// Antippen bzw. halten und ziehen. Über UIKit, damit die Seite darunter
/// weiter rollt: Erst das Halten übernimmt den Finger.
private struct ChartTouch: UIGestureRecognizerRepresentable {
    let hold: Bool
    let onTouch: (CGPoint) -> Void

    func makeUIGestureRecognizer(context: Context) -> UIGestureRecognizer {
        guard hold else { return UITapGestureRecognizer() }
        let press = UILongPressGestureRecognizer()
        press.minimumPressDuration = 0.18
        return press
    }

    func handleUIGestureRecognizerAction(_ recognizer: UIGestureRecognizer, context: Context) {
        let active = hold ? (recognizer.state == .began || recognizer.state == .changed) : recognizer.state == .ended
        if active { onTouch(context.converter.localLocation) }
    }
}

// MARK: - Ablesen

/// Werte des gewählten (sonst des laufenden) Abschnitts. Die Höhe ändert sich
/// beim Ablesen nicht — das Diagramm darunter springt nicht.
struct PriceEnergyReadout: View {
    let points: [TariffPoint]
    let energy: [EnergySlot]
    let selection: Date?
    @Environment(\.dynamicTypeSize) private var typeSize
    /// Das Farbfeld wächst mit der Schrift.
    @ScaledMetric(relativeTo: .caption) private var swatch = 9.0

    private var at: Date { selection ?? Date() }
    private var price: TariffPoint? { points.first { $0.contains(at) } }
    private var slot: EnergySlot? { energy.first { $0.contains(at) } }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            let prices = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4)) : AnyLayout(HStackLayout(spacing: 14))
            Text(isRunning ? String(localized: "\(title) · läuft noch") : title).font(.caption.monospacedDigit()).foregroundStyle(Brand.text2)
            prices {
                priceValue(String(localized: "Börse"), price?.exportCt, PriceEnergyColors.exchange, dash: [])
                priceValue(String(localized: "Bezug"), price?.importCt, PriceEnergyColors.imported, dash: [4, 2])
            }
            if !energy.isEmpty {
                LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8, alignment: .leading), count: typeSize.isAccessibilitySize ? 1 : 2),
                          alignment: .leading, spacing: 4) {
                    ForEach(Self.energyValues(slot), id: \.series) { v in energyValue(v) }
                }
            }
        }
        // Ausdrücklich statt zusammengefasst: Inhalte eines LazyVGrid fehlen VoiceOver sonst.
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Self.spoken(points: points, energy: energy, at: at))
        .accessibilityIdentifier("priceEnergyReadout")
    }

    private var isRunning: Bool { slot?.contains(Date()) == true }

    private var title: String {
        guard let first = price.map({ ($0.start, $0.end) }) ?? slot.map({ ($0.start, $0.end) }) else { return String(localized: "Für diese Zeit gibt es keine Werte.") }
        // Die Energie gilt immer je Viertelstunde, auch wenn der Preis eine Stunde lang gilt.
        guard let slot, first.1.timeIntervalSince(first.0) > slot.end.timeIntervalSince(slot.start) else { return MarketStyle.range(first.0, first.1) }
        return String(localized: "Preis \(MarketStyle.range(first.0, first.1)) · Energie \(MarketStyle.range(slot.start, slot.end))")
    }

    private func priceValue(_ name: String, _ ct: Double?, _ color: Color, dash: [CGFloat]) -> some View {
        HStack(spacing: 6) {
            LineSample(color: color, dash: dash)
            Text(name).font(.caption).foregroundStyle(Brand.text2)
            Text(Format.ct(ct)).font(.system(.subheadline, design: .rounded).weight(.bold)).monospacedDigit()
                .foregroundStyle((ct ?? 0) < 0 ? Brand.red : Brand.text)
        }
        .lineLimit(1).minimumScaleFactor(0.7)
    }

    private func energyValue(_ v: EnergyValue) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            LegendSwatch(color: PriceEnergyColors.color(v.series), size: swatch)
            VStack(alignment: .leading, spacing: 0) {
                Text(v.name).foregroundStyle(Brand.text2)
                Text(v.text).foregroundStyle(Brand.text).monospacedDigit()
            }
        }
        .font(.caption)
        .lineLimit(1).minimumScaleFactor(0.8)
    }

    struct EnergyValue {
        let series: EnergySeries
        let name: String
        let kw: Double?
        let kwh: Double?
        /// „1,2 kW · 0,30 kWh“; ohne Messwert „–“, nicht 0.
        var text: String {
            guard let kw, let kwh else { return Format.none }
            return "\(Format.number(abs(kw))) kW · \(Format.number(abs(kwh), digits: 2)) kWh"
        }
    }

    static func energyValues(_ s: EnergySlot?) -> [EnergyValue] {
        let battery = s.map { $0.sinkKwh(.battery) - $0.sourceKwh(.battery) }
        func value(_ series: EnergySeries, _ name: String, _ kwh: Double?) -> EnergyValue {
            EnergyValue(series: series, name: name, kw: kwh.flatMap { k in s?.kw(k) }, kwh: kwh)
        }
        return [
            value(.solar, String(localized: "Solar"), s?.sourceKwh(.solar)),
            value(.home, String(localized: "Haus"), s?.sinkKwh(.home)),
            value(.battery, (battery ?? 0) > 0 ? String(localized: "Akku lädt") : ((battery ?? 0) < 0 ? String(localized: "Akku entlädt") : String(localized: "Akku")), battery),
            // Zählerwerte je Richtung, nie gegeneinander verrechnet.
            value(.gridImport, String(localized: "Netzbezug"), s?.sourceKwh(.grid)),
            value(.gridExport, String(localized: "Einspeisung"), s?.sinkKwh(.grid)),
        ]
    }

    static func spoken(points: [TariffPoint], energy: [EnergySlot], at: Date) -> String {
        let p = points.first { $0.contains(at) }, s = energy.first { $0.contains(at) }
        var parts: [String] = []
        if let p {
            parts.append(MarketStyle.range(p.start, p.end))
            parts.append(String(localized: "Börse \(Format.ct(p.exportCt))"))
            parts.append(String(localized: "Bezug \(Format.ct(p.importCt))"))
        }
        if let s {
            parts += energyValues(s).map { "\($0.name) \($0.text)" }
            if s.contains(Date()) { parts.append(String(localized: "Viertelstunde läuft noch")) }
        }
        return parts.isEmpty ? String(localized: "Für diese Zeit gibt es keine Werte.") : parts.joined(separator: ", ")
    }
}

/// Farbfeld der Legende: Farbe der Reihe mit einem dünnen Rand in Textfarbe (PriceEnergyColors.legendEdge).
struct LegendSwatch: View {
    let color: Color
    let size: CGFloat

    var body: some View {
        RoundedRectangle(cornerRadius: 2)
            .fill(color)
            .overlay(RoundedRectangle(cornerRadius: 2).strokeBorder(PriceEnergyColors.legendEdge, lineWidth: 1))
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}

/// Linienprobe der Legende, mit demselben Strich wie im Diagramm.
struct LineSample: View {
    let color: Color
    var dash: [CGFloat] = []
    /// Wächst mit der Schrift.
    @ScaledMetric(relativeTo: .caption) private var unit = 1.0

    var body: some View {
        Path { p in
            p.move(to: CGPoint(x: 0, y: 4 * unit))
            p.addLine(to: CGPoint(x: 18 * unit, y: 4 * unit))
        }
        .stroke(color, style: StrokeStyle(lineWidth: 2.4 * unit, dash: dash.map { $0 * unit }))
        .frame(width: 18 * unit, height: 8 * unit)
        .accessibilityHidden(true)
    }
}

/// Einheiten über den beiden Achsen.
struct AxisUnits: View {
    let showsEnergy: Bool

    var body: some View {
        HStack {
            Text(verbatim: "ct/kWh")
            Spacer()
            if showsEnergy { Text(verbatim: "kW") }
        }
        .font(.caption2.weight(.semibold))
        .foregroundStyle(Brand.text2)
        .padding(.bottom, 8)
        .accessibilityHidden(true)
    }
}
