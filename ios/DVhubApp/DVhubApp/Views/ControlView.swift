// ControlView.swift — Not-Halt auslösen/aufheben (nur mit Recht „Steuern“),
// jede Schaltung bestätigt per Touch ID (iPhone Duo), Face ID oder Gerätecode.

import SwiftUI
import LocalAuthentication
import DVhubLink

enum DeviceAuth {
    /// Beschriftung passend zum Gerät.
    static var methodName: String {
        let ctx = LAContext()
        _ = ctx.canEvaluatePolicy(.deviceOwnerAuthenticationWithBiometrics, error: nil)
        switch ctx.biometryType {
        case .touchID: return "Touch ID"
        case .faceID: return "Face ID"
        case .opticID: return "Optic ID"
        default: return String(localized: "Gerätecode")
        }
    }

    /// Biometrie, sonst Gerätecode.
    static func confirm(_ reason: String) async -> Result<Void, Error> {
        let ctx = LAContext()
        ctx.localizedCancelTitle = String(localized: "Abbrechen")
        var err: NSError?
        guard ctx.canEvaluatePolicy(.deviceOwnerAuthentication, error: &err) else {
            return .failure(err ?? LAError(.passcodeNotSet))
        }
        do {
            _ = try await ctx.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: reason)
            return .success(())
        } catch {
            return .failure(error)
        }
    }
}

struct ControlView: View {
    let controller: SystemController
    @Environment(AppModel.self) private var model
    @State private var confirmStop = false
    @State private var confirmResume = false
    @State private var busy = false
    @State private var result: String?
    /// Zählt Erfolge bzw. Fehlschläge hoch — löst die Haptik aus.
    @State private var successes = 0
    @State private var failures = 0

    private var stopped: Bool { controller.displayStatus?.emergencyStop == true }

    var body: some View {
        AuroraPage(inlineTitle: true) { _ in
            GlassCard(tint: stopped ? Brand.red : Brand.green) {
                VStack(alignment: .leading, spacing: 14) {
                    HStack(spacing: 12) {
                        Image(systemName: stopped ? "exclamationmark.octagon.fill" : "checkmark.circle.fill")
                            .foregroundStyle(stopped ? Brand.red : Brand.green)
                            .font(.title2)
                            .accessibilityHidden(true)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(stopped ? "Not-Halt ist aktiv" : "Regelung läuft").font(.headline).foregroundStyle(Brand.text)
                            Text(stopped ? "DVhub schreibt keine Sollwerte an die Anlage." : "DVhub regelt die Anlage normal.")
                                .font(.footnote).foregroundStyle(Brand.text2)
                        }
                    }
                    .accessibilityElement(children: .combine)
                    if stopped {
                        switchButton("Not-Halt aufheben", icon: "play.circle.fill", tint: Color(hex: 0x1a6fd0)) { confirmResume = true }
                    } else {
                        switchButton("Not-Halt auslösen", icon: "stop.circle.fill", tint: Color(hex: 0xc43a3a)) { confirmStop = true }
                    }
                    if busy { ProgressView() }
                    if let result { Text(result).font(.footnote).foregroundStyle(Brand.text) }
                    Group {
                        if controller.isDemo {
                            Text("In der Demo ändert sich nur die Beispielanlage. An einer gekoppelten Anlage bestätigst du jede Schaltung mit \(DeviceAuth.methodName).")
                        } else {
                            Text("Jede Schaltung bestätigst du mit \(DeviceAuth.methodName). Sie steht mit dem Namen dieses Geräts im DVhub-Protokoll.")
                        }
                    }
                    .font(.caption).foregroundStyle(Brand.text2)
                }
            }
            if !controller.isOnline {
                NoticeBanner(text: "Schalten geht nur, wenn die Anlage verbunden ist.", icon: "wifi.slash")
            }
            GlassCard {
                VStack(alignment: .leading, spacing: 10) {
                    Eyebrow(text: "Schneller Zugriff", icon: "bolt", tint: Brand.cyan)
                    Label("Kontrollzentrum: Knopf „Not-Halt“ hinzufügen – er öffnet diese Rückfrage.", systemImage: "switch.2")
                    Label("Kurzbefehle und Siri: „Not-Halt auslösen“ fragt nach und verlangt das entsperrte iPhone.", systemImage: "mic")
                }
                .font(.footnote)
                .foregroundStyle(Brand.text2)
            }
        }
        .navigationTitle("Steuern")
        .confirmationDialog("Not-Halt auslösen?", isPresented: $confirmStop, titleVisibility: .visible) {
            Button("Not-Halt auslösen", role: .destructive) { Task { await send("/api/control/stop", String(localized: "Not-Halt auslösen")) } }
        } message: { Text("DVhub hört auf, Sollwerte an die Anlage zu schreiben.") }
        .confirmationDialog("Not-Halt aufheben?", isPresented: $confirmResume, titleVisibility: .visible) {
            Button("Not-Halt aufheben") { Task { await send("/api/control/resume", String(localized: "Not-Halt aufheben")) } }
        }
        // Haptik des Systems: Warnung beim Öffnen der Rückfrage, Erfolg bzw. Fehler nach dem Schalten.
        .sensoryFeedback(.warning, trigger: confirmStop) { _, shown in shown }
        .sensoryFeedback(.success, trigger: successes)
        .sensoryFeedback(.error, trigger: failures)
        // Rückfrage von außen (Kontrollzentrum): erst zeigen, wenn die Anlage
        // verbunden ist und seit der Anfrage ein Live-Wert kam. Die Richtung bestimmt allein der
        // Live-Zustand — der Knopf im Kontrollzentrum kennt nur den gespeicherten
        // Stand (ohne App-Gruppe gar keinen), und der kann veraltet sein.
        .task(id: externalRequestKey) { applyExternalRequest() }
    }

    /// Weiße Schrift auf festem Grund: in Hell und Dunkel gleich gut lesbar (mindestens 4,5:1).
    private func switchButton(_ title: LocalizedStringKey, icon: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: icon)
                .font(.headline)
                .frame(maxWidth: .infinity, minHeight: 50)
                .foregroundStyle(.white)
                .background(tint.opacity(busy || !controller.isOnline ? 0.45 : 1), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        }
        .buttonStyle(CardButtonStyle())
        .disabled(busy || !controller.isOnline)
    }

    private var externalRequestKey: String {
        "\(model.pendingStopRequest != nil)-\(controller.isOnline)-\(String(describing: controller.liveAt))-\(busy)"
    }

    private func applyExternalRequest() {
        guard model.pendingStopRequest != nil, controller.isOnline, !busy,
              let liveAt = controller.liveAt, liveAt != model.pendingStopBaseline else { return }
        model.pendingStopRequest = nil
        if stopped { confirmResume = true } else { confirmStop = true }
    }

    private func send(_ path: String, _ reason: String) async {
        result = nil
        if case .failure(let e) = await controller.authorize(reason) {
            result = String(localized: "Nicht bestätigt: \(e.localizedDescription)")
            failures += 1
            return
        }
        busy = true
        defer { busy = false }
        do {
            let outcome = ControlOutcome.from(try await controller.request("POST", path, body: [:]))
            result = outcome.message
            if outcome == .done { successes += 1 } else { failures += 1 }
        } catch {
            result = userMessage(for: error)
            failures += 1
        }
    }
}
