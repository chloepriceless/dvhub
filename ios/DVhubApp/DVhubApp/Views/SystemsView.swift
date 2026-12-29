// SystemsView.swift — gekoppelte Anlagen verwalten; dazu die Demo als eigener,
// gekennzeichneter Eintrag (starten, wählen, beenden).

import SwiftUI
import DVhubLink

struct SystemsView: View {
    @Environment(AppModel.self) private var model
    @Binding var showPairing: Bool
    @State private var removeId: String?
    @State private var endingDemo = false

    var body: some View {
        AuroraPage(inlineTitle: true) { _ in
            if let err = model.storageError { NoticeBanner(text: err, icon: "exclamationmark.triangle") }
            RowCard(title: "Gekoppelte Anlagen", icon: "bolt.fill") {
                ForEach(model.systems) { sys in
                    HStack(spacing: 8) {
                        Button { model.select(sys.id) } label: {
                            entry(sys.boxName, selected: sys.id == model.selectedId, demo: false,
                                  lines: [sys.canControl ? String(localized: "Anzeigen und steuern") : String(localized: "Nur anzeigen"),
                                          "\(routeText(sys)) · Kennung \(String(sys.boxId.prefix(6)))"], controller: model.controllers[sys.id])
                        }
                        .buttonStyle(.plain)
                        Button { removeId = sys.id } label: {
                            Image(systemName: "trash").foregroundStyle(Brand.red).frame(width: 44, height: 44).contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("\(sys.boxName) entfernen")
                        .accessibilityIdentifier("systems.remove")
                    }
                }
                if model.systems.isEmpty {
                    Text("Noch keine Anlage gekoppelt.").font(.footnote).foregroundStyle(Brand.text2)
                        .frame(maxWidth: .infinity, alignment: .leading).padding(.vertical, 8)
                }
            }
            if model.demoActive {
                RowCard(title: "Demo", icon: "sparkles") {
                    Button { model.select(DemoPlant.boxId) } label: {
                        entry(DemoStore.name, selected: model.selectedIsDemo, demo: true,
                              lines: [String(localized: "Beispielanlage mit Beispielwerten"), String(localized: "Kein Weg nach außen · nichts wird geschaltet")],
                              controller: model.controllers[DemoPlant.boxId])
                    }
                    .buttonStyle(.plain)
                    .accessibilityIdentifier("systems.demo")
                    Button { endingDemo = true } label: { RowLabel(title: String(localized: "Demo beenden"), icon: "xmark.circle.fill", tint: Brand.red) }
                        .buttonStyle(.plain)
                        .accessibilityIdentifier("demoEnd")
                        .demoEndDialog($endingDemo)
                }
            }
            GlassCard {
                VStack(alignment: .leading, spacing: 8) {
                    Button { showPairing = true } label: { RowLabel(title: String(localized: "Anlage koppeln"), icon: "qrcode.viewfinder") { Chevron() } }
                        .buttonStyle(.plain)
                    if !model.demoActive { DemoStartButton(compact: true) }
                }
            }
            if !model.systems.isEmpty {
                Text("Entfernen löscht nur die Zugangsdaten auf diesem Gerät. Die Kopplung selbst löschst du in DVhub unter Einstellungen → Freigaben → „Handy-App“.")
                    .font(.caption).foregroundStyle(Brand.text2)
            }
        }
        .navigationTitle("Anlagen")
        .confirmationDialog("Anlage von diesem Gerät entfernen?", isPresented: Binding(get: { removeId != nil }, set: { if !$0 { removeId = nil } }), titleVisibility: .visible) {
            Button("Entfernen", role: .destructive) { if let id = removeId { model.remove(id) }; removeId = nil }
        }
    }

    private func entry(_ name: String, selected: Bool, demo: Bool, lines: [String], controller: SystemController?) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text(name).font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
                if demo { DemoTag() }
                Spacer()
                if selected { Image(systemName: "checkmark.circle.fill").foregroundStyle(Brand.cyan).accessibilityLabel("gewählt") }
            }
            ForEach(lines, id: \.self) { Text($0).font(.caption).foregroundStyle(Brand.text2) }
            if selected, let controller { ConnectionBadge(controller: controller) }
        }
        .multilineTextAlignment(.leading)
        .padding(.vertical, 8)
        .contentShape(Rectangle())
    }

    private func routeText(_ s: LinkCredentials) -> String {
        var parts: [String] = []
        if !s.lan.isEmpty { parts.append(String(localized: "Heimnetz")) }
        if s.relay != nil { parts.append(String(localized: "Relay")) }
        return parts.isEmpty ? String(localized: "Wege: keine") : String(localized: "Wege: \(parts.formatted(.list(type: .and, width: .narrow).locale(Format.locale)))")
    }
}
