// Components.swift — Verbindungsanzeige.

import SwiftUI
import DVhubLink

struct ConnectionBadge: View {
    let controller: SystemController
    /// Als schlichte Zeile mit Uhrzeit der Werte statt als Kapsel (Überblick).
    var plain = false

    var body: some View {
        if plain {
            HStack(spacing: 6) {
                Circle().fill(color).frame(width: 7, height: 7)
                Text(line).font(.caption).monospacedDigit().foregroundStyle(Brand.text2)
            }
            .accessibilityElement(children: .combine)
            .accessibilityLabel(line)
            .accessibilityIdentifier("connectionState")
        } else {
            capsule
        }
    }

    private var line: String {
        guard let at = controller.displayAt else { return text }
        return "\(text) · \(Calendar.current.isDateInToday(at) ? Format.time(at) : Format.dateTime(at))"
    }

    private var capsule: some View {
        HStack(spacing: 7) {
            Circle().fill(color).frame(width: 8, height: 8)
                .shadow(color: color.opacity(0.8), radius: 4)
            Text(text).font(.caption.weight(.semibold)).foregroundStyle(Brand.text).lineLimit(1).minimumScaleFactor(0.75)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 7)
        .background(Capsule().fill(color.opacity(0.12)))
        .overlay(Capsule().strokeBorder(color.opacity(0.35), lineWidth: 1))
        .accessibilityElement(children: .combine)
        .accessibilityLabel(text)
        .accessibilityIdentifier("connectionState")
    }

    private var color: Color {
        switch controller.state {
        case .online(.demo): return Brand.violet
        case .online: return Brand.green
        case .connecting, .idle: return Brand.yellow
        case .boxOffline: return Brand.orange
        case .offline: return Brand.red
        }
    }

    private var text: String {
        switch controller.state {
        case .idle: return String(localized: "Getrennt")
        case .connecting: return String(localized: "Verbinde …")
        case .online(.demo): return String(localized: "Demo läuft – im Gerät, ohne Netz")
        case .online(let k): return k == .lan ? String(localized: "Verbunden im Heimnetz") : String(localized: "Verbunden über Relay")
        case .boxOffline(let k): return k == .lan ? String(localized: "Anlage antwortet nicht (Heimnetz)") : String(localized: "Anlage nicht mit dem Relay verbunden")
        case .offline(let e): return String(localized: "Keine Verbindung – \(e)")
        }
    }
}
