// FigureChange.swift — der Unterschied einer Kennzahl zum vorigen Zeitraum:
// wohin er geht (Pfeil) und ob das gut ist. Dazu Anteile, die zusammen 100 %
// ergeben. Regeln für beide Apps: ios/docs/ANSICHTEN.md.

import Foundation

public struct FigureChange: Equatable, Sendable {
    public enum Direction: Equatable, Sendable { case up, down, same }
    public enum Verdict: Equatable, Sendable {
        case better, worse
        /// Keine Wertung: Die Größe ist weder gut noch schlecht, oder sie hat sich nicht geändert.
        case none
    }

    public let direction: Direction
    public let verdict: Verdict
    /// Betrag des Unterschieds, fertig formatiert („0,31 €“).
    public let amount: String

    /// Kurz auf der Karte: „0,31 € mehr“. Die Richtung meint immer die Größe selbst, nie das Vorzeichen auf der
    /// Karte: Kosten stehen dort mit Minus, „mehr“ heißt trotzdem höhere Kosten.
    public var text: String {
        switch direction {
        case .up: return L("\(amount) mehr")
        case .down: return L("\(amount) weniger")
        case .same: return L("unverändert")
        }
    }

    /// Für VoiceOver, samt Wertung: „0,31 € mehr als im vorigen Zeitraum, schlechter“.
    public var spoken: String {
        let what: String
        switch direction {
        case .up: what = L("\(amount) mehr als im vorigen Zeitraum")
        case .down: what = L("\(amount) weniger als im vorigen Zeitraum")
        case .same: what = L("unverändert zum vorigen Zeitraum")
        }
        switch verdict {
        case .better: return what + ", " + L("besser")
        case .worse: return what + ", " + L("schlechter")
        case .none: return what
        }
    }

    /// true: mehr ist gut, false: mehr ist schlecht. Alles andere bleibt ohne Wertung (nil): Verbrauch, Einspeisung und
    /// Zyklen; auch die Gestehungskosten, denn sie steigen mit jeder erzeugten Kilowattstunde.
    static func moreIsGood(_ figure: KeyPath<HistoryFigures, Double?>) -> Bool? {
        switch figure {
        case \.netEur, \.grossReturnEur, \.revenueEur, \.avoidedEur, \.autarkyPct, \.pvKwh, \.fullLoadHours, \.dvRevenueEur: return true
        case \.importCostEur, \.importKwh, \.batteryLossKwh, \.curtailedKwh: return false
        default: return nil
        }
    }

    /// `format`: wie die Zahl auf der Karte steht. Was dort auf 0 gerundet würde, gilt als unverändert.
    public static func make(_ figure: KeyPath<HistoryFigures, Double?>, delta: Double, format: (Double) -> String) -> FigureChange {
        let amount = format(abs(delta))
        guard amount != format(0) else { return FigureChange(direction: .same, verdict: .none, amount: amount) }
        let up = delta > 0
        let verdict: Verdict = moreIsGood(figure).map { $0 == up ? .better : .worse } ?? .none
        return FigureChange(direction: up ? .up : .down, verdict: verdict, amount: amount)
    }
}

extension HistoryComparison {
    /// nil, wenn die Zahl in einem der beiden Abschnitte fehlt.
    public func change(_ figure: KeyPath<HistoryFigures, Double?>, format: (Double) -> String) -> FigureChange? {
        delta(figure).map { FigureChange.make(figure, delta: $0, format: format) }
    }
}

public enum Shares {
    /// Ganze Prozente, die zusammen genau 100 ergeben: Erst wird abgerundet, die fehlenden Punkte gehen an die
    /// größten Reste (bei Gleichstand an den größeren Anteil). nil ohne Summe oder mit einem negativen Teil.
    public static func percent(_ parts: [Double]) -> [Int]? {
        let total = parts.reduce(0, +)
        guard total > 0, total.isFinite, parts.allSatisfy({ $0 >= 0 }) else { return nil }
        let exact = parts.map { $0 / total * 100 }
        var out = exact.map { Int($0.rounded(.down)) }
        let order = exact.indices.sorted { a, b in
            let ra = exact[a] - Double(out[a]), rb = exact[b] - Double(out[b])
            return abs(ra - rb) > 1e-9 ? ra > rb : exact[a] > exact[b]
        }
        for i in order.prefix(max(0, 100 - out.reduce(0, +))) { out[i] += 1 }
        return out
    }

    /// Breiten der Abschnitte eines Balkens: genau die angezeigten Prozente der Breite, die nach den Lücken bleibt.
    /// 0 % ist kein Abschnitt und braucht auch keine Lücke.
    public static func widths(_ percents: [Int], total: Double, gap: Double) -> [Double] {
        let room = max(0, total - gap * Double(max(0, percents.count { $0 > 0 } - 1)))
        return percents.map { room * Double(max(0, $0)) / 100 }
    }
}
