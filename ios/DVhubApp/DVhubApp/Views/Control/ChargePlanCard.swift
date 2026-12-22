// ChargePlanCard.swift — „Ladeplan von EOS“: wann das Auto lädt, mit welcher
// Leistung und wie voll es zur Abfahrt ist. Daten und Zustände kommen aus
// EVState/ChargePlan im Paket; Beschreibung: ios/docs/ANSICHTEN.md.

import SwiftUI
import Charts
import DVhubLink

struct ChargePlanCard: View {
    let ev: EVState
    @State private var selection: Date?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // Jede Minute neu: Die laufende Stufe und „jetzt“ stimmen auch, wenn niemand aktualisiert.
        TimelineView(.periodic(from: .now, by: 60)) { context in
            card(context.date)
        }
    }

    private func card(_ now: Date) -> some View {
        GlassCard(tint: Brand.violet) {
            VStack(alignment: .leading, spacing: 10) {
                Eyebrow(text: "Ladeplan von EOS", icon: "calendar.badge.clock", tint: Brand.violet)
                switch ev.chargePlanState(at: now) {
                case .plan(let plan): content(plan, now)
                case .unreliable:
                    note(String(localized: "Der Plan passt nicht zur Ankunft des Autos und ist deshalb nicht verlässlich. Ladezeiten erscheinen wieder, sobald EOS einen passenden Plan hat."), "exclamationmark.triangle")
                case .notPlanned: note(String(localized: "EOS plant das Auto nicht mit. Einschalten lässt sich das unten unter „Planung“."), "pause.circle")
                case .blocked(let reason): note(String(localized: "EOS kann noch nicht vorplanen: \(reason)"), "exclamationmark.triangle")
                case .waitingForPlug: note(String(localized: "Wartet aufs Anstecken. Danach plant EOS das Laden neu."), "powerplug")
                case .notRegistered(let reason):
                    note(String(localized: "EOS plant das Auto gerade nicht: \(reason ?? String(localized: "kein Ladestand bekannt"))"), "exclamationmark.triangle")
                case .noPlan(let error):
                    note(error.map { String(localized: "Noch kein Plan: \($0)") } ?? String(localized: "EOS hat noch keinen Plan für das Auto."), "hourglass")
                }
            }
        }
        // Behälter: Sonst überschreibt die Kennung der Karte die ihrer Inhalte.
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("ev.plan")
    }

    private func note(_ text: String, _ icon: String) -> some View {
        Label(text, systemImage: icon)
            .font(.subheadline).foregroundStyle(Brand.text2)
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityIdentifier("ev.planState")
    }

    @ViewBuilder
    private func content(_ plan: ChargePlan, _ now: Date) -> some View {
        let steps = plan.steps.filter { $0.end > now && (ev.nextDeparture == nil || $0.start < ev.nextDeparture!) }
        summary(plan, steps, now)
        if plan.slots.count > 1 {
            readout(plan, now)
            HStack {
                Text(verbatim: "kW")
                Spacer()
                Text("Ladestand")
            }
            .font(.caption2.weight(.semibold)).foregroundStyle(Brand.text2).padding(.bottom, 4)
            .accessibilityHidden(true)
            chart(plan, now).frame(height: 170)
        }
        if steps.isEmpty {
            note(String(localized: "Bis zur Abfahrt plant EOS kein weiteres Laden."), "checkmark.circle")
        } else {
            RowStack {
                ForEach(steps) { s in
                    let running = s.start <= now && now < s.end
                    ValueRow(label: running ? String(localized: "Jetzt bis \(EVView.when(s.end, inSentence: true))") : "\(EVView.when(s.start))–\(Format.time(s.end))",
                             value: Format.power(s.powerW), tint: running ? Brand.green : nil,
                             hint: String(localized: "\(Format.energy(s.powerW / 1000 * s.end.timeIntervalSince(s.start) / 3600)) in dieser Zeit"))
                }
            }
            .accessibilityIdentifier("ev.planSteps")
        }
        if let at = plan.generatedAt {
            Text("Plan gerechnet: \(Format.dateTime(at))").font(.caption2).foregroundStyle(Brand.text2)
        }
    }

    @ViewBuilder
    private func summary(_ plan: ChargePlan, _ steps: [ChargePlan.Step], _ now: Date) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            if let first = steps.first {
                Text("Lädt \(EVView.when(first.start, inSentence: true))").font(.headline).foregroundStyle(Brand.text)
            }
            if let kwh = plan.energyKwh, !steps.isEmpty { Text("\(Format.energy(kwh)) bis zur Abfahrt").foregroundStyle(Brand.text2) }
            if let target = ev.nextTargetSocPct, ev.nextDeparture != nil {
                if let at = plan.targetReachedAt {
                    Label(at <= now ? String(localized: "Ziel \(Format.percent(target)) ist schon erreicht") : String(localized: "\(Format.percent(target)) ab \(EVView.when(at, inSentence: true))"),
                          systemImage: "checkmark.circle.fill").foregroundStyle(Brand.green)
                } else if let soc = plan.socAtDeparture, soc < target {
                    Label("Nur \(Format.percent(soc)) zur Abfahrt statt \(Format.percent(target))", systemImage: "exclamationmark.triangle.fill").foregroundStyle(Brand.orange)
                }
            }
            if let arrival = ev.arrivalAt, ev.vehicle.plugged != true, arrival > now {
                Label("Ankunft \(EVView.when(arrival, inSentence: true))", systemImage: "house").foregroundStyle(Brand.text2)
            }
            if let departure = ev.nextDeparture {
                Label("Abfahrt \(EVView.when(departure, inSentence: true))", systemImage: "car").foregroundStyle(Brand.text2)
            }
        }
        .font(.subheadline)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("ev.planSummary")
    }

    private func readout(_ plan: ChargePlan, _ now: Date) -> some View {
        let at = selection ?? now
        let length = plan.slotMinutes * 60
        let slot = plan.slots.first { at >= $0.start && at < $0.start.addingTimeInterval(length) }
        let kw = slot?.powerW.map { $0 / 1000 }
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout(spacing: 12))
        return layout {
            Text(slot.map { "\(EVView.when($0.start))–\(Format.time($0.start.addingTimeInterval(length)))" } ?? String(localized: "Für diese Zeit gibt es keinen Plan."))
                .foregroundStyle(Brand.text2)
            if slot != nil {
                Text(kw.map { "\(Format.number($0)) kW · \(Format.number($0 * length / 3600, digits: 2)) kWh" } ?? Format.none)
                Text(Format.percent(slot?.socPct))
            }
        }
        .font(.caption.monospacedDigit())
        .foregroundStyle(Brand.text)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("ev.planReadout")
    }

    /// Links kW, rechts der Ladestand. 100 % liegt auf der Höhe der größten Leistung.
    private func chart(_ plan: ChargePlan, _ now: Date) -> some View {
        let length = plan.slotMinutes * 60
        let top = max(1, (max(ev.maxChargeW ?? 0, plan.slots.compactMap(\.powerW).max() ?? 0) / 1000).rounded(.up))
        let start = plan.slots[0].start, end = plan.slots[plan.slots.count - 1].start.addingTimeInterval(length)
        func y(_ pct: Double) -> Double { pct / 100 * top }
        // Ein fehlender Ladestand trennt die Linie.
        var runs: [[ChargePlan.Slot]] = []
        for s in plan.slots where s.socPct != nil {
            if let last = runs.last?.last, abs(s.start.timeIntervalSince(last.start) - length) < 1 { runs[runs.count - 1].append(s) } else { runs.append([s]) }
        }
        return Chart {
            ForEach(plan.slots.filter { ($0.powerW ?? 0) > 0 }) { s in
                RectangleMark(xStart: .value("Beginn", s.start), xEnd: .value("Ende", s.start.addingTimeInterval(length * 0.94)),
                              yStart: .value("Null", 0.0), yEnd: .value("kW", (s.powerW ?? 0) / 1000))
                    .foregroundStyle(Brand.violet.opacity(0.65))
            }
            ForEach(Array(runs.enumerated()), id: \.offset) { i, run in
                ForEach(run) { s in
                    LineMark(x: .value("Zeit", s.start), y: .value("Ladestand", y(s.socPct ?? 0)), series: .value("Reihe", "soc-\(i)"))
                        .foregroundStyle(Brand.green).lineStyle(StrokeStyle(lineWidth: 2.2))
                }
            }
            if let target = ev.nextTargetSocPct {
                RuleMark(y: .value("Ziel", y(target))).foregroundStyle(Brand.green.opacity(0.8)).lineStyle(StrokeStyle(lineWidth: 1, dash: [4, 3]))
                    .annotation(position: .top, alignment: .trailing, spacing: 0) {
                        Text("Ziel").font(.caption2).foregroundStyle(Brand.text2)
                    }
            }
            if let departure = ev.nextDeparture, departure > start, departure < end {
                RuleMark(x: .value("Abfahrt", departure)).foregroundStyle(Brand.orange).lineStyle(StrokeStyle(lineWidth: 1.5, dash: [6, 3]))
                    .annotation(position: .top, spacing: 0, overflowResolution: .init(x: .fit(to: .chart), y: .disabled)) {
                        Image(systemName: "car.fill").font(.caption2).foregroundStyle(Brand.orange)
                    }
            }
            if now >= start, now < end { RuleMark(x: .value("Jetzt", now)).foregroundStyle(Brand.now).lineStyle(StrokeStyle(lineWidth: 1.5)) }
            if let selection { RuleMark(x: .value("Auswahl", selection)).foregroundStyle(Brand.text).lineStyle(StrokeStyle(lineWidth: 1, dash: [3, 3])) }
        }
        .chartLegend(.hidden)
        .chartXScale(domain: start...end)
        .chartYScale(domain: 0...top)
        .chartXAxis { PlanAxis() }
        .chartYAxis {
            AxisMarks(position: .leading, values: [0, top / 2, top]) { value in
                AxisGridLine().foregroundStyle(Brand.hairline)
                AxisValueLabel { if let v = value.as(Double.self) { Text(Format.number(v, digits: v == v.rounded() ? 0 : 1)).font(.caption2).foregroundStyle(Brand.text2) } }
            }
            AxisMarks(position: .trailing, values: [0, top / 2, top]) { value in
                AxisValueLabel { if let v = value.as(Double.self) { Text(Format.percent(v / top * 100)).font(.caption2).foregroundStyle(Brand.text2) } }
            }
        }
        .chartTouchSelection($selection, slots: plan.slots.map(\.start))
        .accessibilityLabel("Geplantes Laden: Leistung und Ladestand")
        .accessibilityChartDescriptor(TimeSeriesDescriptor(
            title: String(localized: "Geplante Ladeleistung"), yTitle: "kW",
            series: [.init(name: String(localized: "Ladeleistung"), points: plan.slots.compactMap { s in s.powerW.map { (s.start, $0 / 1000) } })],
            format: { Format.power($0 * 1000) }))
        .accessibilityIdentifier("ev.planChart")
    }
}
