// PlanView.swift — Plan: oben die nächsten Schritte (PlanStepsCard), darunter der
// EOS-Plan aus /api/eos/plan (Pro, nur lesend), das E-Auto und der Zeitplan der
// Steuerung aus /api/schedule — den bedient man hier auch (ScheduleSection:
// Regeln, Grundwerte, Börsenautomatik).

import SwiftUI
import Charts
import DVhubLink

struct PlanView: View {
    let controller: SystemController
    /// Schmal eine Ebene tiefer, breit der Eintrag der Seitenleiste.
    let openEV: () -> Void
    @State var schedule: JSONValue?
    @State var automation: JSONValue?
    @State private var selection: Date?

    var body: some View {
        AuroraPage(inlineTitle: true) { width in
            PlanStepsCard(controller: controller, schedule: schedule ?? controller.statusRaw?["schedule"])
            if rows.isEmpty { powerCard } else {
                if Layout.isWide(width) {
                    HStack(alignment: .top, spacing: 14) { powerCard; socCard }
                } else {
                    powerCard
                    socCard
                }
            }
            evLink
            if let s = schedule {
                ControlHint(controller: controller)
                ScheduleSection(controller: controller, schedule: s, automation: automation, wide: Layout.isWide(width)) { await loadSchedule() }
            }
        }
        .navigationTitle("Plan")
        .screenActions(.plan, [
            ScreenAction(id: "plan.refresh", title: String(localized: "Aktualisieren"), icon: "arrow.clockwise") { Task { await load() } },
        ])
        .refreshable { await load() }
        .task(id: controller.isOnline) {
            await load()
            // Der laufende Schritt nennt, was die Box gerade vorgibt.
            while !Task.isCancelled && controller.isOnline {
                try? await Task.sleep(nanoseconds: 60 * 1_000_000_000)
                await controller.refreshDetail(maxAge: 50)
            }
        }
        .task(id: controller.isOnline) { await controller.refreshEV() }
    }

    /// Führt zum E-Auto. Die Zeile steht immer da: Auch ohne Fahrzeug sagt die Seite, was dafür fehlt.
    private var evLink: some View {
        TimelineView(.everyMinute) { _ in evButton(controller.ev(at: Date())) }
    }

    private func evButton(_ car: EVState?) -> some View {
        Button(action: openEV) {
            GlassCard(tint: Brand.green) {
                HStack(spacing: 10) {
                    Image(systemName: "car.fill").foregroundStyle(Brand.green)
                    VStack(alignment: .leading, spacing: 1) {
                        Text("E-Auto").font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
                        Text(car?.glance ?? String(localized: "Laden planen, Ziele setzen")).font(.caption).foregroundStyle(Brand.text2)
                    }
                    Spacer(minLength: 8)
                    if let soc = car?.vehicle.socPct { Text(Format.percent(soc)).font(.subheadline.weight(.semibold)).monospacedDigit().foregroundStyle(Brand.text) }
                    Chevron()
                }
            }
        }
        .buttonStyle(CardButtonStyle())
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("plan.ev")
    }

    private var rows: [EosPlan.Row] {
        if case .plan(let plan) = controller.eosPlan { return plan.rows }
        return []
    }

    private var powerCard: some View { EosPlanCard(controller: controller, selection: $selection) }

    private var selected: EosPlan.Row? { selection.flatMap { at in rows.first { $0.contains(at) } } }

    private var socCard: some View {
        GlassCard(tint: Brand.battery) {
            VStack(alignment: .leading, spacing: 8) {
                HStack(alignment: .firstTextBaseline) {
                    Eyebrow(text: "Akku und Preis", icon: "battery.75percent", tint: Brand.battery)
                    Spacer()
                    if let r = selected {
                        Text("\(Format.percent(r.socPct))\(r.priceCt.map { " · \(Format.ct($0))" } ?? "")")
                            .font(.caption2.monospacedDigit()).foregroundStyle(Brand.text)
                    }
                }
                Chart {
                    ForEach(rows.filter { $0.socPct != nil }) { r in
                        AreaMark(x: .value("Zeit", r.start), y: .value("%", r.socPct ?? 0))
                            .interpolationMethod(.monotone)
                            .foregroundStyle(LinearGradient(colors: [Brand.battery.opacity(0.3), Brand.battery.opacity(0.02)], startPoint: .top, endPoint: .bottom))
                        LineMark(x: .value("Zeit", r.start), y: .value("%", r.socPct ?? 0))
                            .interpolationMethod(.monotone).foregroundStyle(Brand.battery).lineStyle(StrokeStyle(lineWidth: 2))
                    }
                    if let r = selected {
                        RuleMark(x: .value("Auswahl", r.start)).foregroundStyle(Brand.text.opacity(0.5)).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3]))
                    }
                }
                .chartXSelection(value: $selection)
                .chartYScale(domain: 0...100)
                .chartXAxis { PlanAxis() }
                .chartYAxis { PlainYAxis() }
                .frame(height: 140)
                .accessibilityLabel("Geplanter Ladestand")
                .accessibilityChartDescriptor(TimeSeriesDescriptor(
                    title: String(localized: "Geplanter Ladestand"), yTitle: String(localized: "Prozent"),
                    series: [.init(name: String(localized: "Akku"), points: rows.compactMap { r in r.socPct.map { (r.start, $0) } })],
                    format: Format.percent))
                if rows.contains(where: { $0.priceCt != nil }) {
                    Chart(rows.filter { $0.priceCt != nil }) { r in
                        BarMark(x: .value("Zeit", r.start, unit: .minute, calendar: .current), y: .value("ct", r.priceCt ?? 0), width: .fixed(2))
                            .foregroundStyle((r.priceCt ?? 0) < 0 ? Brand.priceDown : Brand.priceUp.opacity(0.8))
                    }
                    .chartXAxis(.hidden)
                    .chartYAxis { PlainYAxis() }
                    .frame(height: 70)
                    .accessibilityLabel("Preis je Viertelstunde im Plan")
                    .accessibilityChartDescriptor(TimeSeriesDescriptor(
                        title: String(localized: "Preis im Plan"),
                        summary: ChartSummary.lowHigh(rows.compactMap { r in r.priceCt.map { (r.start, $0) } }, format: Format.ct),
                        yTitle: String(localized: "Cent je Kilowattstunde"),
                        series: [.init(name: String(localized: "Preis"), points: rows.compactMap { r in r.priceCt.map { (r.start, $0) } })],
                        format: Format.ct))
                }
            }
        }
    }

    static func targetValue(_ target: String, _ v: Double?) -> String {
        guard let v else { return "–" }
        switch target {
        case "gridSetpointW": return Format.signedPower(v)
        case "maxDischargeW": return v < 0 ? String(localized: "unbegrenzt") : Format.power(v)
        case "minSocPct": return Format.percent(v)
        case "chargeCurrentA": return "\(Format.number(v, digits: 0)) A"
        default: return Format.number(v, digits: 0)
        }
    }

    private func load() async {
        guard controller.isOnline else { return }
        await loadSchedule()
        await controller.refreshEosPlan(maxAge: 0)
        await controller.refreshDetail(maxAge: 0)
    }
}

extension PlanView {
    /// Zeitplan und Börsenautomatik neu lesen (auch nach jeder Änderung).
    func loadSchedule() async {
        guard controller.isOnline else { return }
        if let r = try? await controller.request("GET", "/api/schedule"), r.status == 200 { schedule = r.body }
        // Ältere DVhub-Stände geben die Börsenautomatik der App nicht frei (403) — dann fehlt nur diese Karte.
        if let r = try? await controller.request("GET", "/api/schedule/automation/config") { automation = r.status == 200 ? r.body : nil }
    }
}

/// Stundenachse über mehrere Tage: alle 6 h, um Mitternacht der Wochentag.
func PlanAxis() -> some AxisContent {
    AxisMarks(values: .stride(by: .hour, count: 6)) { value in
        AxisGridLine().foregroundStyle(Brand.hairline)
        if let d = value.as(Date.self) {
            AxisValueLabel {
                Text(Calendar.current.component(.hour, from: d) == 0
                     ? d.formatted(.dateTime.weekday(.abbreviated).locale(Format.locale))
                     : String(format: "%02d", Calendar.current.component(.hour, from: d)))
                    .font(.caption2.monospacedDigit()).foregroundStyle(Brand.text2)
            }
        }
    }
}
