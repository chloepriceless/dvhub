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
    /// Geräte, die trotz Not-Halt noch nicht zurückgesetzt sind.
    private var release: HaltRelease? { stopped ? controller.displayStatus?.haltRelease : nil }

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
                    if let release { releaseSection(release) }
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

    @ViewBuilder
    private func releaseSection(_ r: HaltRelease) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            RowStack {
                ForEach(r.devices) { d in
                    HStack(alignment: .firstTextBaseline, spacing: 10) {
                        Image(systemName: d.isOpen ? "exclamationmark.triangle.fill" : (d.state == .running ? "hourglass" : "checkmark.circle.fill"))
                            .foregroundStyle(d.isOpen ? Brand.red : (d.state == .running ? Brand.orange : Brand.green))
                        VStack(alignment: .leading, spacing: 1) {
                            Text(d.name).font(.subheadline.weight(.semibold)).foregroundStyle(Brand.text)
                            Text(d.text).font(.footnote).foregroundStyle(Brand.text2)
                        }
                        .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 0)
                    }
                    .padding(.vertical, 6)
                    .accessibilityElement(children: .combine)
                    .accessibilityIdentifier("haltRelease.device")
                }
            }
            Text(r.advice).font(.footnote).foregroundStyle(Brand.text).fixedSize(horizontal: false, vertical: true)
                .accessibilityIdentifier("haltRelease.advice")
            // Ein erneuter Druck beginnt die Versuche neu, mit derselben Rückfrage und Bestätigung.
            if !r.open.isEmpty, !r.isRetrying {
                Button("Not-Halt noch einmal auslösen") { confirmStop = true }
                    .font(.subheadline.weight(.semibold)).disabled(busy || !controller.isOnline).accessibilityIdentifier("haltRelease.again")
            }
        }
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
            if outcome == .done || outcome == .stoppedStillReleasing { successes += 1 } else { failures += 1 }
        } catch {
            result = userMessage(for: error)
            failures += 1
        }
    }
}
