// Overview.swift — der Überblick in Worten: was die Anlage gerade tut, warum,
// und was als Nächstes kommt. Dazu das nächste günstige Fenster und die Zeile
// zum E-Auto.
//
// Grundsatz: Der Satz sagt nur, was gemessen ist oder was die Box ausdrücklich
// meldet. Fehlt der Grund oder der nächste Schritt, fehlt er auch im Satz.

import Foundation

// MARK: - Woher eine Vorgabe kommt

/// Quelle eines Sollwerts aus `/api/status` → `schedule.active.<Ziel>.source`
/// (vergeben in schedule-eval.js; `rule:<id>` verweist auf eine Regel des Zeitplans).
public enum SetpointOrigin: Equatable, Sendable {
    case eos, optimizer, marketAutomation, schedule, manual, standard

    /// nil: Die Box nennt keine Quelle oder eine, die diese App nicht kennt.
    public static func from(_ source: String?, rules: [JSONValue] = []) -> SetpointOrigin? {
        guard let source, !source.isEmpty else { return nil }
        if source.hasPrefix("rule:") {
            let id = String(source.dropFirst(5))
            if let rule = rules.first(where: { $0["id"]?.string == id }) { return from(rule: rule) }
            if id.hasPrefix("opt-") { return .optimizer }
            return id.hasPrefix("sma-") ? .marketAutomation : .schedule
        }
        switch source {
        case "eos", "eos_plan", "eos_optimization", "eos_grid_hold": return .eos
        case "forecast_optimizer", "optimizer":
            // Der Name allein sagt nicht, wer geplant hat; die Regeln schon.
            return rules.contains { $0["source"]?.string == "forecast_optimizer" && $0["optimizer"]?.string == "eos" } ? .eos : .optimizer
        case "small_market_automation", "sma": return .marketAutomation
        case "schedule", "rule": return .schedule
        case "manual", "manual_write", "manual_override", "manual_override_persistent", "api_manual_write": return .manual
        case "default", "default_setpoint": return .standard
        default: return nil
        }
    }

    static func from(rule r: JSONValue) -> SetpointOrigin {
        let id = r["id"]?.string ?? ""
        if r["source"]?.string == "forecast_optimizer" || id.hasPrefix("opt-") { return r["optimizer"]?.string == "eos" ? .eos : .optimizer }
        if r["source"]?.string == "small_market_automation" || id.hasPrefix("sma-") { return .marketAutomation }
        return .schedule
    }

    /// Kurz, für den Statussatz.
    public var title: String {
        switch self {
        case .eos: return L("EOS-Plan")
        case .optimizer: return L("Optimierer")
        case .marketAutomation: return L("Börsenautomatik")
        case .schedule: return L("Zeitplan")
        case .manual: return L("von Hand gesetzt")
        case .standard: return L("Grundeinstellung")
        }
    }
}

// MARK: - Statussatz

public struct PlantSentence: Equatable, Sendable {
    /// Rang der Meldung; er bestimmt Farbe und Symbol.
    public enum Level: Equatable, Sendable {
        case emergencyStop, noConnection, frozen, alarm, limited, normal
    }

    public let level: Level
    /// Was gerade geschieht.
    public let headline: String
    /// Warum; nil, wenn die Box keinen (bekannten) Grund nennt.
    public let reason: String?
    /// Was als Nächstes kommt, mit Uhrzeit.
    public let next: String?

    /// Für VoiceOver: alles in einem Satz.
    public var spoken: String { [headline, reason, next].compactMap { $0 }.joined(separator: ", ") }

    /// Alles, was der Satz braucht. Was unbekannt ist, bleibt nil.
    public struct Input: Sendable {
        public var status: LiveStatus?
        /// Zeitpunkt der Werte.
        public var statusAt: Date?
        public var online: Bool
        /// Verbindung wird gerade aufgebaut (noch kein Fehler).
        public var connecting = false
        /// Voller Status, sofern frisch genug: Alarmtexte und Quelle der Vorgabe.
        public var detail: StatusDetail?
        /// `/api/status` → `schedule`.
        public var schedule: JSONValue?
        public var plan: EosPlan?

        public init(status: LiveStatus?, statusAt: Date? = nil, online: Bool, connecting: Bool = false, detail: StatusDetail? = nil,
                    schedule: JSONValue? = nil, plan: EosPlan? = nil) {
            self.status = status; self.statusAt = statusAt; self.online = online; self.connecting = connecting
            self.detail = detail; self.schedule = schedule; self.plan = plan
        }
    }

    public static func make(_ i: Input, now: Date = Date(), calendar: Calendar = .current, time: (Date) -> String = clock) -> PlantSentence {
        let s = i.status
        let stand = i.statusAt.map { L("Stand \(calendar.isDate($0, inSameDayAs: now) ? time($0) : day($0) + " " + time($0))") }
        // 1. Not-Halt — auch der zuletzt gemeldete, wenn die Verbindung fehlt.
        if s?.emergencyStop == true {
            return PlantSentence(level: .emergencyStop, headline: L("Not-Halt aktiv"),
                                 reason: i.online ? L("DVhub gibt der Anlage nichts vor") : [L("keine Verbindung"), stand].compactMap { $0 }.joined(separator: ", "), next: nil)
        }
        // 2. Keine Verbindung oder eingefrorene Werte: Über „jetzt“ lässt sich nichts sagen.
        guard i.online, let s else {
            if i.connecting || i.online { return PlantSentence(level: .noConnection, headline: L("Verbinde …"), reason: stand, next: nil) }
            return PlantSentence(level: .noConnection, headline: L("Keine Verbindung zur Anlage"), reason: stand, next: nil)
        }
        if s.telemetryFrozen == true {
            return PlantSentence(level: .frozen, headline: L("Messwerte eingefroren"), reason: L("die Werte unten können veraltet sein"), next: nil)
        }
        let now_ = activity(s)
        let next = nextStep(i, now: now, calendar: calendar, time: time)
        // 3. Alarm
        if let n = s.alarmsActive, n > 0 {
            let names = i.detail?.alarms.map(\.label) ?? []
            return PlantSentence(level: .alarm, headline: MailboxEvent.text(alarms: n, emergencyStop: false), reason: names.first ?? now_, next: next)
        }
        // 4.–6. Vorgaben von außen; der Grund steht vorn, was messbar geschieht dahinter.
        if s.controls?.dv?.curtailed == true || (s.controls?.dv?.limitPct).map({ $0 < 100 }) == true {
            let head = s.controls?.dv?.limitPct.map { L("Direktvermarkter begrenzt auf \(percent($0))") } ?? L("Direktvermarkter regelt ab")
            return PlantSentence(level: .limited, headline: head, reason: now_, next: next)
        }
        if s.controls?.p14a?.active == true {
            return PlantSentence(level: .limited, headline: s.controls?.p14a?.limitW.map { L("§14a: höchstens \(kw($0))") } ?? L("§14a-Begrenzung aktiv"), reason: now_, next: next)
        }
        if s.controls?.negativePrice?.active == true {
            return PlantSentence(level: .limited, headline: L("Negativer Preis: Einspeisung aus"), reason: now_, next: next)
        }
        if s.controls?.feedInLimit?.blocked == true {
            return PlantSentence(level: .limited, headline: L("Einspeisung gesperrt"), reason: now_, next: next)
        }
        // 7. Normalbetrieb
        let origin = SetpointOrigin.from(i.detail?.activeSetpointSource, rules: i.schedule?["rules"]?.array ?? [])
        return PlantSentence(level: .normal, headline: now_ ?? L("Keine Leistungswerte"), reason: origin?.title, next: next)
    }

    // MARK: Was messbar geschieht

    /// nil, wenn die Messwerte dafür nicht reichen. Vorzeichen wie in DVhub: Akku + = Laden.
    static func activity(_ s: LiveStatus) -> String? {
        let idle = FlowEdge.idleW
        let net = GridNet.watts(importW: s.gridImportW, exportW: s.gridExportW)
        /// Was die Sonne über den Verbrauch hinaus liefert.
        let surplus = s.pvTotalW.flatMap { pv in s.loadW.map { max(0, pv) - $0 } }
        guard let battery = s.batteryPowerW else {
            guard let net else { return nil }
            return abs(net) < idle ? L("Netz ausgeglichen") : (net > 0 ? L("Strom kommt aus dem Netz") : L("Überschuss geht ins Netz"))
        }
        if battery >= idle {
            // Woraus er lädt, nur sagen, wenn eine Quelle klar überwiegt.
            if let surplus, surplus >= battery * 0.8 { return L("Akku lädt mit Solarstrom") }
            if let surplus, let net, surplus <= battery * 0.2, net >= battery * 0.8 { return L("Akku lädt aus dem Netz") }
            return L("Akku lädt")
        }
        if battery <= -idle {
            if let net, let surplus {
                if net <= -idle, surplus < -net * 0.5 { return L("Akku speist ins Netz ein") }
                if net > -idle { return L("Akku versorgt das Haus") }
            }
            return L("Akku entlädt")
        }
        guard let net else { return L("Akku hält") }
        if net >= idle { return L("Akku hält, Haus am Netz") }
        if net <= -idle { return L("Akku hält, Überschuss ins Netz") }
        return L("Akku hält")
    }

    // MARK: Was als Nächstes kommt

    /// Weiter als einen Tag im Voraus sagt der Satz nichts an.
    static let horizon: TimeInterval = 24 * 3600

    static func nextStep(_ i: Input, now: Date, calendar: Calendar, time: (Date) -> String) -> String? {
        let rules = i.schedule?["rules"]?.array ?? []
        func from(_ d: Date, _ what: String) -> String { L("ab \(time(d)) \(what)") }
        // Der EOS-Plan zählt nur, wenn er wirklich im Zeitplan steht — sonst ist er bloß eine Vorschau.
        let steersByPlan = rules.contains { $0["enabled"]?.bool != false && SetpointOrigin.from(rule: $0) == .eos }
        if steersByPlan, let plan = i.plan, let step = planStep(plan, now: now) { return from(step.start, step.text) }
        let steps = ScheduleEdit.rules(from: i.schedule ?? .null).filter { $0.enabled && $0.target == "gridSetpointW" }.compactMap { r -> (Date, String)? in
            guard let start = start(of: r, now: now, calendar: calendar), start.timeIntervalSince(now) <= horizon, let text = ruleText(r) else { return nil }
            return (start, text)
        }
        return steps.min { $0.0 < $1.0 }.map { from($0.0, $0.1) }
    }

    /// Der nächste Abschnitt, in dem der Plan etwas anderes vorgibt als jetzt.
    static func planStep(_ plan: EosPlan, now: Date) -> (start: Date, text: String)? {
        let current = plan.rows.first { $0.contains(now) }.flatMap(planText)
        var before = current
        for r in plan.rows where r.start > now && r.start.timeIntervalSince(now) <= horizon {
            let text = planText(r)
            if let text, text != before { return (r.start, text) }
            // Eine Pause dazwischen: Danach ist dieselbe Vorgabe wieder ein neuer Schritt.
            before = text
        }
        return nil
    }

    /// Vorgabe eines Abschnitts in Worten. Bekannte Arten haben einen festen Text, sonst gilt das Etikett der Box.
    public static func planText(_ r: EosPlan.Row) -> String? {
        switch r.action {
        case "grid_charge": return L("Akku aus dem Netz laden")
        case "co_export", "battery_export": return L("Akku ins Netz")
        case "pv_export": return L("Solarüberschuss einspeisen")
        case "pv_charge_export": return L("Akku laden, Rest einspeisen")
        case "charge": return L("Akku mit Solarstrom laden")
        case "grid_draw": return L("Strom aus dem Netz")
        case "battery_hold": return L("Akku halten")
        case "hold": return L("Eigenverbrauch")
        case "unknown": return nil
        default: return r.label.flatMap { $0.isEmpty ? nil : $0 }
        }
    }

    private static func ruleText(_ r: ScheduleRule) -> String? {
        guard let w = r.value, w.isFinite else { return nil }
        if w >= 300 { return L("mit \(kw(w)) aus dem Netz") }
        if w <= -300 { return L("mit \(kw(w)) einspeisen") }
        return L("Eigenverbrauch")
    }

    /// Nächster Beginn einer Regel: der feste Zeitpunkt der Automatik, sonst die Uhrzeit heute oder morgen.
    private static func start(of r: ScheduleRule, now: Date, calendar: Calendar) -> Date? {
        if let ms = PriceSeries.timestampMs(r.raw["slotTs"]) {
            let d = Date(timeIntervalSince1970: Double(ms) / 1000)
            return d > now ? d : nil
        }
        guard let t = ScheduleEdit.normalizeTime(r.start) else { return nil }
        let p = t.split(separator: ":").compactMap { Int($0) }
        return calendar.nextDate(after: now, matching: DateComponents(hour: p[0], minute: p[1]), matchingPolicy: .nextTime)
    }

    // MARK: Zahlen

    public static func clock(_ d: Date) -> String { d.formatted(date: .omitted, time: .shortened) }
    static func day(_ d: Date) -> String { d.formatted(.dateTime.day().month(.twoDigits)) }
    static func kw(_ w: Double) -> String { "\((abs(w) / 1000).formatted(.number.precision(.fractionLength(1)))) kW" }
    static func percent(_ p: Double) -> String { (p / 100).formatted(.percent.precision(.fractionLength(0))) }
}

// MARK: - Preis jetzt und nächstes günstiges Fenster

public struct PriceGlance: Equatable, Sendable {
    public struct Window: Equatable, Sendable {
        public let start: Date
        public let end: Date
        public let averageCt: Double
    }

    /// Preis der laufenden Viertelstunde; nil: unbekannt.
    public let nowCt: Double?
    /// true: eigener Bezugspreis (brutto); false: Börsenpreis.
    public let isImport: Bool
    /// Die günstigsten zwei Stunden bis zum Ende der festen Preise; nil, wenn es keine gibt, die sich lohnen.
    public let cheap: Window?
    public func isCheapNow(_ now: Date) -> Bool { cheap.map { $0.start <= now && now < $0.end } ?? false }

    static let windowHours = 2.0
    /// So viel muss das Fenster unter dem Mittel der kommenden Preise liegen (ct/kWh). Bei einem Festpreis gibt es keins.
    static let minAdvantageCt = 1.0

    /// `box`: Preise der Anlage mit Bezugspreis. `market`: Börsenpreise, wenn die Anlage keinen Tarif kennt.
    public static func make(box: [PricePoint], market: [PricePoint], now: Date) -> PriceGlance? {
        let own = box.compactMap { p in p.importCtKwh.map { PricePoint(start: p.start, end: p.end, ctKwh: $0, importCtKwh: $0) } }
        // Der eigene Tarif gilt nur, wenn er für jetzt bekannt ist — sonst mischten sich zwei Preisarten.
        let isImport = PriceSeries.current(own, at: now) != nil
        let points = (isImport ? own : (market.isEmpty ? box : market)).filter { $0.end > now }.sorted { $0.start < $1.start }
        guard let first = points.first else { return nil }
        let current = first.contains(now) ? first.ctKwh : nil
        let weight = points.reduce(0.0) { $0 + $1.end.timeIntervalSince($1.start) }
        let mean = points.reduce(0.0) { $0 + $1.ctKwh * $1.end.timeIntervalSince($1.start) } / max(weight, 1)
        let best = OnlinePrices.window(points, hours: windowHours, cheapest: true).map { Window(start: $0.start, end: $0.end, averageCt: $0.averageCt) }
        return PriceGlance(nowCt: current, isImport: isImport, cheap: best.flatMap { mean - $0.averageCt >= minAdvantageCt ? $0 : nil })
    }
}

// MARK: - E-Auto in einer Zeile

extension EVState {
    /// Gibt es überhaupt ein Auto oder eine Wallbox? Sonst entfällt die Zeile.
    public var isPresent: Bool {
        chargerConfigured || vehicle.socPct != nil || vehicle.connected != nil || vehicle.plugged != nil
    }

    /// Zustand des Autos: „lädt mit 11,0 kW“, „angesteckt“, „nicht angesteckt“; nil: unbekannt.
    public var glance: String? {
        if vehicle.charging == true {
            guard let w = vehicle.chargePowerW, w > 0 else { return L("lädt") }
            return L("lädt mit \(PlantSentence.kw(w))")
        }
        if vehicle.plugged == true || vehicle.connected == true { return L("angesteckt") }
        if vehicle.plugged == false || vehicle.connected == false { return L("nicht angesteckt") }
        return nil
    }
}
