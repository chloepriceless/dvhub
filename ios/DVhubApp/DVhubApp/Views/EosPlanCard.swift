// EosPlanCard.swift — „EOS-Plan · Leistung“ für Leitstand und Fahrplan.
// Daten und Zustände: EosPlan im Paket; Beschreibung: ios/docs/ANSICHTEN.md.

import SwiftUI
import Charts
import DVhubLink

struct EosPlanCard: View {
    let controller: SystemController
    /// Im Leitstand führt die Kopfzeile zum Fahrplan.
    var openPlan: (() -> Void)? = nil
    @Binding var selection: Date?

    /// Reihen des Diagramms — je eigener Strich, nicht nur eigene Farbe (wie im Web).
    private struct Series: Identifiable {
        let name: String
        let value: KeyPath<EosPlan.Row, Double?>
        let color: Color
        let dash: [CGFloat]
        var id: String { name }
    }

    private static var series: [Series] {
        [
            Series(name: "PV", value: \.pvKw, color: Brand.pv, dash: []),
            Series(name: String(localized: "Haus"), value: \.loadKw, color: Brand.home, dash: [4, 3]),
            Series(name: String(localized: "Einspeisung"), value: \.feedInKw, color: Brand.cyan, dash: [1.5, 3]),
            Series(name: String(localized: "Bezug"), value: \.importKw, color: Brand.red, dash: [8, 3]),
        ]
    }

    var body: some View {
        GlassCard(tint: Brand.violet) {
            VStack(alignment: .leading, spacing: 10) {
                header
                switch controller.eosPlan {
                case .plan(let plan): content(plan)
                case let answer?: note(Self.text(answer))
                case nil:
                    if let error = controller.eosPlanError { note(error) }
                    else if controller.isOnline { ProgressView().frame(maxWidth: .infinity, minHeight: 60) }
                    else { note(String(localized: "Der EOS-Plan kommt von der Anlage – sie ist gerade nicht verbunden.")) }
                }
            }
        }
        // Behälter: Sonst überschreibt die Kennung der Karte die ihrer Inhalte.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("eosPlanCard")
    }

    @ViewBuilder private var header: some View {
        if let openPlan {
            Button(action: openPlan) {
                HStack {
                    Eyebrow(text: "EOS-Plan · Leistung", icon: "calendar.day.timeline.left", tint: Brand.violet)
                    Spacer()
                    Image(systemName: "chevron.right").font(.caption.weight(.bold)).foregroundStyle(Brand.dim)
                }
                .frame(minHeight: 30)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("Öffnet den Fahrplan")
            .accessibilityIdentifier("eosPlanOpen")
        } else {
            Eyebrow(text: "EOS-Plan · Leistung", icon: "calendar.day.timeline.left", tint: Brand.violet)
        }
    }

    static func text(_ answer: EosPlan.Answer) -> String {
        switch answer {
        case .plan: return ""
        case .proRequired: return String(localized: "Der EOS-Plan braucht eine Pro-Lizenz in DVhub.")
        case .off: return String(localized: "EOS ist ausgeschaltet.")
        case .notAnswering: return String(localized: "EOS antwortet gerade nicht – der Plan erscheint nach dem nächsten Lauf.")
        case .noPlan: return String(localized: "Kein EOS-Plan verfügbar.")
        case .unavailable(let status): return String(localized: "Plan nicht verfügbar (HTTP \(String(status))).")
        }
    }

    private func note(_ text: String) -> some View {
        Text(text).font(.footnote).foregroundStyle(Brand.text2)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityIdentifier("eosPlanState")
    }

    @ViewBuilder
    private func content(_ plan: EosPlan) -> some View {
        let at = selection ?? Date()
        let row = plan.rows.first { $0.contains(at) }
        readout(row)
        HStack { Text(verbatim: "kW").font(.caption2.weight(.semibold)).foregroundStyle(Brand.text2); Spacer() }
            .accessibilityHidden(true)
        chart(plan).frame(height: 190)
        VStack(alignment: .leading, spacing: 3) {
            if let from = plan.estimatedFrom, let last = plan.rows.last, from < last.end {
                Label("Ab \(Format.dateTime(from)) mit geschätzten Preisen geplant (grau)", systemImage: "questionmark.circle")
            }
            if let at = plan.generatedAt {
                Text("Plan gerechnet: \(Format.dateTime(at))")
            } else if let at = plan.fetchedAt {
                Text("Plan abgerufen: \(Format.dateTime(at))")
            }
            if !plan.isCurrent { Label("EOS rechnet neu – dies ist noch der vorige Plan.", systemImage: "arrow.triangle.2.circlepath") }
            if let error = controller.eosPlanError { Label(error, systemImage: "wifi.slash") }
            else if !controller.isOnline { Label("Nicht verbunden – zuletzt geladener Plan.", systemImage: "wifi.slash") }
        }
        .font(.caption2)
        .foregroundStyle(Brand.text2)
        .accessibilityIdentifier("eosPlanInfo")
    }

    private func readout(_ row: EosPlan.Row?) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text(row.map { "\(Format.dateTime($0.start))–\(Format.time($0.end))" } ?? String(localized: "Für diese Zeit gibt es keinen Plan."))
                Spacer(minLength: 8)
                if let soc = row?.socPct { Label(Format.percent(soc), systemImage: "battery.75percent") }
            }
            .font(.caption.monospacedDigit()).foregroundStyle(Brand.text2)
            LazyVGrid(columns: [GridItem(.adaptive(minimum: 138), spacing: 8, alignment: .leading)], alignment: .leading, spacing: 4) {
                ForEach(Self.series) { s in
                    let kw = row?[keyPath: s.value]
                    HStack(spacing: 5) {
                        LineSample(color: s.color, dash: s.dash)
                        VStack(alignment: .leading, spacing: 0) {
                            Text(s.name).foregroundStyle(Brand.text2)
                            Text(Self.values(row, kw))
                                .foregroundStyle(Brand.text).monospacedDigit()
                        }
                    }
                    .font(.caption)
                    .lineLimit(1).minimumScaleFactor(0.7)
                }
            }
        }
        // Ausdrücklich statt zusammengefasst: Inhalte eines LazyVGrid fehlen VoiceOver sonst.
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(Self.spoken(row))
        .accessibilityIdentifier("eosPlanReadout")
    }

    private static func values(_ row: EosPlan.Row?, _ kw: Double?) -> String {
        kw.map { "\(Format.number($0)) kW · \(Format.number(row?.kwh($0), digits: 2)) kWh" } ?? Format.none
    }

    private static func spoken(_ row: EosPlan.Row?) -> String {
        guard let row else { return String(localized: "Für diese Zeit gibt es keinen Plan.") }
        let time = "\(Format.dateTime(row.start))–\(Format.time(row.end))"
        let battery = row.socPct.map { [String(localized: "Akku \(Format.percent($0))")] } ?? []
        return ([time] + battery + series.map { "\($0.name) \(values(row, row[keyPath: $0.value]))" }).joined(separator: ", ")
    }

    private func chart(_ plan: EosPlan) -> some View {
        let start = plan.rows[0].start, end = plan.rows[plan.rows.count - 1].end
        let now = Date()
        return Chart {
            if let from = plan.estimatedFrom, from < end {
                RectangleMark(xStart: .value("ab", max(from, start)), xEnd: .value("bis", end)).foregroundStyle(Brand.text2.opacity(0.12))
            }
            ForEach(Self.series) { s in
                let runs = plan.runs(s.value)
                ForEach(Array(runs.enumerated()), id: \.offset) { i, run in
                    ForEach(run) { r in
                        LineMark(x: .value("Zeit", r.start), y: .value("kW", r[keyPath: s.value] ?? 0), series: .value("Reihe", "\(s.name)-\(i)"))
                            .interpolationMethod(.stepEnd)
                            .foregroundStyle(s.color)
                            .lineStyle(StrokeStyle(lineWidth: 1.8, lineJoin: .round, dash: s.dash))
                    }
                    if let last = run.last {
                        LineMark(x: .value("Zeit", last.end), y: .value("kW", last[keyPath: s.value] ?? 0), series: .value("Reihe", "\(s.name)-\(i)"))
                            .interpolationMethod(.stepEnd)
                            .foregroundStyle(s.color)
                            .lineStyle(StrokeStyle(lineWidth: 1.8, lineJoin: .round, dash: s.dash))
                    }
                }
            }
            if now >= start, now < end { RuleMark(x: .value("Jetzt", now)).foregroundStyle(Brand.now).lineStyle(StrokeStyle(lineWidth: 1.5)) }
            if let selection { RuleMark(x: .value("Auswahl", selection)).foregroundStyle(Brand.text).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3])) }
        }
        .chartLegend(.hidden)
        .chartXScale(domain: start...end)
        .chartXAxis { PlanAxis() }
        .chartYAxis { PlainYAxis() }
        .chartTouchSelection($selection, slots: plan.rows.map(\.start))
        .accessibilityLabel("Geplante Leistung: PV, Haus, Einspeisung, Bezug")
        .accessibilityChartDescriptor(TimeSeriesDescriptor(
            title: String(localized: "Geplante Leistung"), yTitle: "kW",
            series: Self.series.map { s in .init(name: s.name, points: plan.rows.compactMap { r in r[keyPath: s.value].map { (r.start, $0) } }) }
                .filter { !$0.points.isEmpty },
            format: { Format.power($0 * 1000) }))
        .accessibilityIdentifier("eosPlanChart")
    }
}
