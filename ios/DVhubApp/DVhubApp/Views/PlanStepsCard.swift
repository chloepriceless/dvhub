// PlanStepsCard.swift — „Nächste Schritte“: wann die Anlage was tut und wer es
// vorgibt. Dieselbe Liste wie im Statussatz (PlanSteps im Paket). Steht oben
// auf der Seite „Plan“ und breit auch auf dem Überblick.

import SwiftUI
import DVhubLink

struct PlanStepsCard: View {
    let controller: SystemController
    /// `/api/schedule` bzw. `/api/status` → `schedule`; nil: noch nicht geladen.
    let rules: JSONValue?
    var limit = 5
    /// Überblick: Die Karte führt zum Plan, statt sich selbst aufzuklappen.
    var openPlan: (() -> Void)? = nil
    @State private var showAll = false
    @Environment(\.dynamicTypeSize) private var typeSize

    init(controller: SystemController, schedule: JSONValue?, limit: Int = 5, openPlan: (() -> Void)? = nil) {
        self.controller = controller; self.rules = schedule; self.limit = limit; self.openPlan = openPlan
    }

    private var plan: EosPlan? {
        if case .plan(let p) = controller.eosPlan { return p }
        return nil
    }

    var body: some View {
        // Die Liste beginnt mit dem laufenden Schritt und rückt mit der Uhr vor.
        TimelineView(.everyMinute) { _ in
            let now = Date()
            let schedule = controller.schedule(rules: rules, now: now)
            let steps = PlanSteps.list(schedule: schedule, plan: plan, now: now)
            GlassCard(tint: Brand.violet) {
                VStack(alignment: .leading, spacing: 6) {
                    if let openPlan {
                        Button(action: openPlan) { HStack { header; Spacer(); Chevron() }.contentShape(Rectangle()) }
                            .buttonStyle(.plain).accessibilityHint("Öffnet den Plan").accessibilityIdentifier("planSteps.open")
                    } else {
                        header
                    }
                    if controller.displayStatus?.emergencyStop == true {
                        Label("Not-Halt aktiv: Davon wird gerade nichts ausgeführt.", systemImage: "exclamationmark.octagon.fill")
                            .font(.footnote).foregroundStyle(Brand.text).accessibilityIdentifier("planSteps.stopped")
                    }
                    if steps.isEmpty { empty(schedule) } else { list(steps, now) }
                }
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("planSteps")
    }

    private var header: some View { Eyebrow(text: "Nächste Schritte", icon: "list.bullet", tint: Brand.violet) }

    @ViewBuilder
    private func list(_ steps: [PlanStep], _ now: Date) -> some View {
        let shown = showAll ? steps : Array(steps.prefix(limit))
        RowStack { ForEach(shown) { row($0, now) } }
        if !controller.isOnline {
            Text("Nicht verbunden – zuletzt geladener Stand.").font(.caption).foregroundStyle(Brand.text2)
        }
        if steps.count > limit {
            if let openPlan {
                Button("Alle \(steps.count) Schritte im Plan", action: openPlan).font(.subheadline.weight(.semibold))
            } else {
                Button(showAll ? String(localized: "Weniger zeigen") : String(localized: "Alle \(steps.count) Schritte zeigen")) { withAnimation(.snappy) { showAll.toggle() } }
                    .font(.subheadline.weight(.semibold)).accessibilityIdentifier("planSteps.all")
            }
        }
    }

    private func row(_ s: PlanStep, _ now: Date) -> some View {
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(alignment: .firstTextBaseline, spacing: 12))
        return layout {
            VStack(alignment: .leading, spacing: 1) {
                Group {
                    if s.isNow(now) {
                        Text("bis \(Format.time(s.end))")
                    } else {
                        // „7:00 PM–11:30 AM“ passt nicht in die Spalte: dann zweizeilig statt abgeschnitten.
                        ViewThatFits(in: .horizontal) {
                            Text(verbatim: "\(Format.time(s.start))–\(Format.time(s.end))")
                            VStack(alignment: .leading, spacing: 0) {
                                Text(verbatim: "\(Format.time(s.start))–")
                                Text(verbatim: Format.time(s.end))
                            }
                        }
                    }
                }
                    .font(.subheadline.weight(.semibold)).monospacedDigit().foregroundStyle(Brand.text)
                Text(s.dayText(now: now)).font(.caption).foregroundStyle(s.isNow(now) ? Brand.green : Brand.text2).minimumScaleFactor(0.85)
            }
            .lineLimit(1)
            .frame(width: typeSize.isAccessibilitySize ? nil : (typeSize > .xLarge ? 132 : 96), alignment: .leading)
            VStack(alignment: .leading, spacing: 1) {
                Text(s.text).font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
                Text(Self.reason(s)).font(.caption).monospacedDigit().foregroundStyle(Brand.text2)
            }
            .fixedSize(horizontal: false, vertical: true)
            if !typeSize.isAccessibilitySize { Spacer(minLength: 0) }
        }
        .padding(.vertical, 6)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(s.spokenTime(now: now, time: Format.time)), \(s.text), \(Self.reason(s))")
        .accessibilityIdentifier("planStep")
    }

    /// Wer es vorgibt, dazu der mittlere Preis und der Ladestand am Ende, wenn der Plan sie nennt.
    private static func reason(_ s: PlanStep) -> String {
        var parts = [s.origin?.title].compactMap { $0 }
        if let ct = s.averageCt {
            parts.append(s.priceEstimated ? String(localized: "\(Format.ct(ct)) geschätzt") : Format.ct(ct))
        }
        if let soc = s.socPct { parts.append(String(localized: "Akku bis \(Format.percent(soc))")) }
        // Umbruch nur zwischen den Angaben, nie in einer.
        return parts.map { $0.replacingOccurrences(of: " ", with: "\u{00A0}") }.joined(separator: "\u{00A0}· ")
    }

    @ViewBuilder
    private func empty(_ schedule: JSONValue?) -> some View {
        Group {
            if schedule == nil {
                if controller.isOnline { ProgressView().frame(maxWidth: .infinity, minHeight: 44) }
                else { Text("Die nächsten Schritte kommen von der Anlage – sie ist gerade nicht verbunden.") }
            } else if plan != nil, !PlanSteps.steersByPlan(schedule?["rules"]?.array ?? []) {
                Text("Kein Schritt geplant: Der EOS-Plan ist nur eine Vorschau, er steuert die Anlage gerade nicht. Es gilt die Grundeinstellung.")
            } else {
                Text("Kein Plan und keine Regel für die nächsten 24 Stunden. Es gilt die Grundeinstellung.")
            }
        }
        .font(.footnote).foregroundStyle(Brand.text2)
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityIdentifier("planSteps.empty")
    }
}

extension SystemController {
    /// Der volle Status ist jung genug, um über „jetzt“ etwas zu sagen.
    func detailIsFresh(_ now: Date) -> Bool { detailAt.map { now.timeIntervalSince($0) < 180 } ?? false }

    /// Regeln mit der geltenden Vorgabe aus dem letzten Status. Statussatz und Liste nennen so denselben Grund; aus einem
    /// alten Status stammt keine Vorgabe.
    func schedule(rules: JSONValue?, now: Date) -> JSONValue? {
        guard var o = rules?.object else { return rules }
        o["active"] = detailIsFresh(now) ? statusRaw?["schedule"]?["active"] : nil
        return .object(o)
    }
}
