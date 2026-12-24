// PlanSteps.swift — was die Anlage als Nächstes tut, als Liste von Schritten.
// Der Statussatz nennt daraus den nächsten, die Seite „Plan“ zeigt alle.

import Foundation

public struct PlanStep: Equatable, Sendable, Identifiable {
    public let start: Date
    public let end: Date
    /// Was geschieht: „Akku aus dem Netz laden“.
    public internal(set) var text: String
    /// Wer es vorgibt; nil: Die Box nennt gerade eine Quelle, die diese App nicht kennt.
    public internal(set) var origin: SetpointOrigin?
    /// Mittlerer Preis im Plan über den Schritt; nil, wenn er für einen Teil fehlt.
    public var averageCt: Double?
    /// true: Mindestens ein Preis davon ist geschätzt.
    public var priceEstimated = false
    /// Geplanter Ladestand am Ende des Schritts.
    public var socPct: Double?

    /// Dafür schreibt DVhub keine Vorgabe: Die Anlage regelt selbst.
    var needsNoSetpoint = false

    public var id: Date { start }
    public func isNow(_ now: Date) -> Bool { start <= now && now < end }

    /// Tag unter der Uhrzeit: „jetzt“, „heute“, „morgen“, „heute bis morgen“, sonst Wochentage.
    public func dayText(now: Date, calendar: Calendar = .current) -> String {
        let last = lastMoment
        let from = isNow(now) ? L("jetzt") : Self.day(start, now, calendar, short: true)
        let sameDay = calendar.isDate(isNow(now) ? now : start, inSameDayAs: last)
        return sameDay ? from : L("\(from) bis \(Self.day(last, now, calendar, short: true))")
    }

    /// Für VoiceOver: „heute 19:00 bis morgen 11:30“, laufend „jetzt, bis morgen 11:30“.
    public func spokenTime(now: Date, calendar: Calendar = .current, time: (Date) -> String = PlantSentence.clock) -> String {
        let last = lastMoment
        if isNow(now) {
            return calendar.isDate(now, inSameDayAs: last) ? L("jetzt, bis \(time(end))") : L("jetzt, bis \(Self.day(last, now, calendar)) \(time(end))")
        }
        let from = Self.day(start, now, calendar)
        return calendar.isDate(start, inSameDayAs: last) ? L("\(from) \(time(start)) bis \(time(end))")
            : L("\(from) \(time(start)) bis \(Self.day(last, now, calendar)) \(time(end))")
    }

    /// Endet ein Schritt um Mitternacht, gehört das Ende noch zum alten Tag.
    private var lastMoment: Date { max(start, end.addingTimeInterval(-1)) }

    static func day(_ d: Date, _ now: Date, _ calendar: Calendar, short: Bool = false) -> String {
        let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: now), to: calendar.startOfDay(for: d)).day
        switch days {
        case 0: return L("heute")
        case 1: return L("morgen")
        default:
            var style = Date.FormatStyle.dateTime.weekday(short ? .abbreviated : .wide)
            style.timeZone = calendar.timeZone
            return d.formatted(style)
        }
    }
}

public enum PlanSteps {
    /// Regeln wiederholen sich täglich: Weiter als einen Tag im Voraus stünde alles doppelt da.
    static let horizon: TimeInterval = 24 * 3600

    /// Laufende und kommende Schritte. Der EOS-Plan zählt nur, wenn er wirklich im Zeitplan steht, sonst ist er bloß
    /// eine Vorschau. Gibt er nichts mehr vor, gelten die Regeln der Automatik. Regeln von Hand gehen immer vor.
    public static func list(schedule: JSONValue?, plan: EosPlan?, now: Date, calendar: Calendar = .current) -> [PlanStep] {
        reconcile(planned(schedule: schedule, plan: plan, now: now, calendar: calendar), with: schedule, now: now)
    }

    private static func planned(schedule: JSONValue?, plan: EosPlan?, now: Date, calendar: Calendar) -> [PlanStep] {
        let raw = schedule?["rules"]?.array ?? []
        let rules = ScheduleEdit.rules(from: schedule ?? .null).filter { $0.enabled && $0.target == "gridSetpointW" }
        let manual = rules.filter { !$0.isAutomation }.flatMap { claims($0, now: now, calendar: calendar) }
        let automatic = rules.filter { $0.isAutomation }.flatMap { claims($0, now: now, calendar: calendar) }
        let planned = steersByPlan(raw) ? plan?.rows.filter { $0.end > now }.map(Claim.init) ?? [] : []
        // Ändert der Plan nichts mehr, reicht er für „als Nächstes“ nicht: dann die Regeln.
        if merge(planned, now: now).contains(where: { $0.start > now }) || automatic.isEmpty { return merge(manual + planned, now: now) }
        return merge(manual + automatic, now: now)
    }

    /// Wer die Anlage jetzt führt, für den Statussatz. Läuft ein Schritt, ist es genau dessen Grund.
    static func currentOrigin(schedule: JSONValue?, plan: EosPlan?, now: Date, calendar: Calendar) -> SetpointOrigin? {
        // Ohne Meldung der Box bleibt der Grund offen: Der Plan allein beweist nicht, dass er ausgeführt wird.
        guard let source = active(schedule)?.source else { return nil }
        if let step = list(schedule: schedule, plan: plan, now: now, calendar: calendar).first, step.isNow(now) { return step.origin }
        return SetpointOrigin.from(source, rules: schedule?["rules"]?.array ?? [])
    }

    private static func active(_ schedule: JSONValue?) -> (source: String, value: Double?, at: Date?)? {
        let a = schedule?["active"]?["gridSetpointW"]
        guard let source = a?["source"]?.string, !source.isEmpty else { return nil }
        return (source, a?["value"]?.number, PriceSeries.timestampMs(a?["at"]).map { Date(timeIntervalSince1970: Double($0) / 1000) })
    }

    /// Der laufende Schritt nach dem, was die Box wirklich vorgibt (`schedule.active`). Weicht sie ab, etwa durch eine
    /// Vorgabe von Hand oder eine gesperrte Regel, steht das da und nicht der Plan.
    private static func reconcile(_ steps: [PlanStep], with schedule: JSONValue?, now: Date) -> [PlanStep] {
        guard let active = active(schedule), var step = steps.first, step.isNow(now) else { return steps }
        // Noch vom Schritt davor: Die Box hat seit dem Wechsel nichts Neues gemeldet.
        if let at = active.at, at < step.start { return steps }
        let origin = SetpointOrigin.from(active.source, rules: schedule?["rules"]?.array ?? [])
        // „Eigenverbrauch“ aus dem Plan ist keine Regel, die Box meldet dann die Grundeinstellung.
        if origin == step.origin || (origin == .standard && step.needsNoSetpoint) { return steps }
        step.origin = origin
        if let v = active.value, v.isFinite { step.text = PlantSentence.setpointText(v) }
        // Preis und Ladestand gehören zum Plan, der gerade nicht ausgeführt wird.
        step.averageCt = nil; step.priceEstimated = false; step.socPct = nil; step.needsNoSetpoint = false
        return [step] + steps.dropFirst()
    }

    public static func steersByPlan(_ rules: [JSONValue]) -> Bool {
        rules.contains { $0["enabled"]?.bool != false && SetpointOrigin.from(rule: $0) == .eos }
    }

    /// Wer in einer Zeitspanne eine Vorgabe macht.
    private struct Claim {
        let start: Date
        let end: Date
        /// nil: Die Vorgabe ist unbekannt. Sie belegt die Zeit, ist aber kein Schritt.
        let text: String?
        let origin: SetpointOrigin
        var row: EosPlan.Row?

        init(start: Date, end: Date, text: String?, origin: SetpointOrigin) {
            (self.start, self.end, self.text, self.origin) = (start, end, text, origin)
        }
        init(_ r: EosPlan.Row) {
            self.init(start: r.start, end: r.end, text: PlantSentence.planText(r), origin: .eos)
            row = r
        }
    }

    /// Je Zeitpunkt gilt genau eine Vorgabe, wie in der Box (schedule-eval.js, effectiveTargetValue): die erste passende
    /// der Liste, Regeln von Hand stehen vorn. Gleiche Vorgaben ohne Lücke dazwischen sind ein Schritt.
    private static func merge(_ claims: [Claim], now: Date) -> [PlanStep] {
        let edges = Set(claims.flatMap { [$0.start, $0.end] }).sorted()
        var groups: [[Claim]] = []
        for (a, b) in zip(edges, edges.dropFirst()) {
            guard let c = claims.first(where: { $0.start <= a && b <= $0.end }), let text = c.text else { continue }
            var part = Claim(start: a, end: b, text: text, origin: c.origin)
            part.row = c.row
            if let last = groups.last?.last, last.end == a, last.text == text, last.origin == c.origin {
                groups[groups.count - 1].append(part)
            } else {
                groups.append([part])
            }
        }
        return groups.compactMap { g in
            guard let first = g.first, let last = g.last, last.end > now else { return nil }
            let prices = g.compactMap { p in p.row?.priceCt.map { ($0, p.end.timeIntervalSince(p.start)) } }
            let seconds = prices.reduce(0) { $0 + $1.1 }
            return PlanStep(start: first.start, end: last.end, text: first.text ?? "", origin: first.origin,
                            averageCt: prices.count == g.count && seconds > 0 ? prices.reduce(0) { $0 + $1.0 * $1.1 } / seconds : nil,
                            priceEstimated: g.contains { $0.row?.priceEstimated == true }, socPct: last.row?.socPct,
                            needsNoSetpoint: ["hold", "charge", "pv_export", "pv_charge_export"].contains(first.row?.action ?? ""))
        }
    }

    private static func claims(_ r: ScheduleRule, now: Date, calendar: Calendar) -> [Claim] {
        guard let text = PlantSentence.ruleText(r) else { return [] }
        return spans(of: r, now: now, calendar: calendar)
            .filter { $0.1 > now && $0.0.timeIntervalSince(now) <= horizon }
            .map { Claim(start: $0.0, end: $0.1, text: text, origin: SetpointOrigin.from(rule: r.raw)) }
    }

    /// Wann eine Regel gilt: täglich zu ihrer Uhrzeit (gestern über Mitternacht, heute, morgen). Regeln der Automatik mit
    /// festem Zeitpunkt nur in dieser Viertelstunde (schedule-eval.js, ruleSlotOpen).
    private static func spans(of r: ScheduleRule, now: Date, calendar: Calendar) -> [(Date, Date)] {
        // Ohne Ende oder mit Ende = Beginn gilt eine Regel in der Box nie.
        guard let a = minutes(r.start), let b = minutes(r.end), a != b else { return [] }
        let length = Double(b > a ? b - a : b - a + 24 * 60) * 60
        let slot: (Date, Date)? = r.isAutomation ? PriceSeries.timestampMs(r.raw["slotTs"]).map { ms in
            let start = Date(timeIntervalSince1970: Double(ms) / 1000)
            let end = PriceSeries.timestampMs(r.raw["slotEndTs"]).map { Date(timeIntervalSince1970: Double($0) / 1000) }
            return (start, end ?? start.addingTimeInterval(900))
        } : nil
        let today = calendar.startOfDay(for: now)
        return [-1, 0, 1].compactMap { offset in
            guard let day = calendar.date(byAdding: .day, value: offset, to: today),
                  // Uhrzeit, nicht Minuten ab Mitternacht: An Tagen mit Zeitumstellung ist das nicht dasselbe.
                  let start = calendar.date(bySettingHour: a / 60, minute: a % 60, second: 0, of: day) else { return nil }
            let end = start.addingTimeInterval(length)
            guard let slot else { return (start, end) }
            let clipped = (max(start, slot.0), min(end, slot.1))
            return clipped.0 < clipped.1 ? clipped : nil
        }
    }

    private static func minutes(_ t: String) -> Int? {
        guard let p = ScheduleEdit.normalizeTime(t)?.split(separator: ":").compactMap({ Int($0) }), p.count == 2 else { return nil }
        return p[0] * 60 + p[1]
    }
}
