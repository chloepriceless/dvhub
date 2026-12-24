// HaltRelease.swift — Not-Halt: Welche Geräte DVhub noch nicht zurückgesetzt hat.
// Quelle: Kurzstatus `emergencyStopRelease` (ab DVhub 1.1, crates/dvhub-kern/src/halt_retry.rs).
// Er kommt nur, solange etwas offen ist oder der erste Durchgang läuft. Wortlaut nach ui-1.1/nothalt.js.

import Foundation

public struct HaltRelease: Equatable, Sendable {
    public struct Device: Equatable, Sendable, Identifiable {
        public enum State: Equatable, Sendable {
            case running, released
            /// Nicht zurückgesetzt; DVhub versucht es weiter.
            case retrying(attempt: Int?, of: Int?)
            /// Nicht zurückgesetzt; DVhub versucht es nicht weiter. So zählt auch ein Zustand, den diese App nicht kennt.
            case failed
        }
        public enum Outcome: String, Sendable { case accepted, unknown, notDelivered }

        public let id: Int
        /// Name aus der Box: „Akku (Netz-Sollwert am Wechselrichter)“.
        public let name: String
        /// Kurz: „Akku“.
        public let kind: String
        public let state: State
        public let outcome: Outcome?

        public var isOpen: Bool { state != .running && state != .released }
        /// Der Befehl wurde angenommen oder die Wirkung ist nicht feststellbar: etwas anderes als „nicht zurückgesetzt“.
        public var isUnproven: Bool { isOpen && (outcome == .accepted || outcome == .unknown) }

        public var text: String {
            var parts: [String]
            switch (state, outcome) {
            case (.running, _): return L("wird zurückgesetzt")
            case (.released, _): return L("zurückgesetzt")
            case (_, .accepted): parts = [L("Abschaltbefehl angenommen, vom Gerät nicht bestätigt")]
            case (_, .unknown): parts = [L("nicht feststellbar, ob zurückgesetzt")]
            case (_, .notDelivered): parts = [L("nicht zurückgesetzt, Befehl kam nicht an")]
            default: parts = [L("nicht zurückgesetzt")]
            }
            if case .retrying(let n, let max) = state {
                if let n, let max { parts.append(L("Versuch \(String(n)) von \(String(max))")) } else { parts.append(L("DVhub versucht es weiter")) }
            } else if !isUnproven {
                parts.append(L("aufgegeben"))
            }
            return parts.joined(separator: " · ")
        }
    }

    public let devices: [Device]
    /// Der erste Durchgang läuft noch.
    public let pending: Bool

    public var open: [Device] { devices.filter(\.isOpen) }

    /// nil, wenn die Box nichts Offenes meldet.
    public static func from(_ v: JSONValue?) -> HaltRelease? {
        guard let v, v.object != nil else { return nil }
        let devices: [Device] = (v["devices"]?.array ?? []).enumerated().compactMap { i, d in
            guard d.object != nil else { return nil }
            let kind = text(d["kind"]) ?? L("Gerät")
            let state: Device.State
            switch d["state"]?.string {
            case "running": state = .running
            case "released": state = .released
            case "retrying": state = .retrying(attempt: LiveStatus.int(d["attempts"]).map { max(1, $0) }, of: LiveStatus.int(d["maxAttempts"]))
            default: state = .failed
            }
            return Device(id: i, name: text(d["label"]) ?? text(d["device"]) ?? kind, kind: kind, state: state,
                          outcome: d["outcome"]?.string.flatMap(Device.Outcome.init(rawValue:)))
        }
        let r = HaltRelease(devices: devices, pending: LiveStatus.bool(v["pending"]) == true)
        // „open“ ohne lesbares Gerät: Trotzdem nie so tun, als wäre alles zurückgesetzt.
        if r.open.isEmpty, LiveStatus.bool(v["open"]) == true {
            return HaltRelease(devices: devices + [Device(id: devices.count, name: L("Gerät"), kind: L("Gerät"), state: .failed, outcome: nil)], pending: r.pending)
        }
        return r.open.isEmpty && !r.pending ? nil : r
    }

    private static func text(_ v: JSONValue?) -> String? { v?.string.flatMap { $0.isEmpty ? nil : $0 } }

    /// Für den Statussatz: „Akku und Wallbox nicht zurückgesetzt“.
    public var headline: String {
        let failed = open.filter { !$0.isUnproven }
        if !failed.isEmpty { return L("\(Self.kinds(failed)) nicht zurückgesetzt, bitte am Gerät abschalten") }
        if !open.isEmpty { return L("\(Self.kinds(open)): nicht feststellbar, ob zurückgesetzt, bitte am Gerät prüfen") }
        return L("DVhub setzt die Geräte gerade zurück")
    }

    /// Was zu tun ist und was DVhub noch tut.
    public var advice: String {
        guard !open.isEmpty else { return L("Neue Vorgaben sendet DVhub nicht mehr.") }
        var parts: [String] = []
        if open.contains(where: { !$0.isUnproven }) { parts.append(L("Die letzte Vorgabe von DVhub kann dort noch wirken. Bitte am Gerät selbst abschalten.")) }
        if open.contains(where: \.isUnproven) { parts.append(L("Bitte am Gerät prüfen, ob es wieder selbst regelt.")) }
        parts.append(isRetrying ? L("DVhub versucht es weiter, nur mit dem Abschaltbefehl.") : L("DVhub versucht es nicht weiter. Neu versuchen: Not-Halt noch einmal auslösen."))
        return parts.joined(separator: " ")
    }

    public var isRetrying: Bool { open.contains { if case .retrying = $0.state { true } else { false } } }

    private static func kinds(_ d: [Device]) -> String {
        var names: [String] = []
        for k in d.map(\.kind) where !names.contains(k) { names.append(k) }
        guard names.count > 1, let last = names.last else { return names.first ?? L("Gerät") }
        return L("\(names.dropLast().joined(separator: ", ")) und \(last)")
    }
}
