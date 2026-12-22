// LinkException.kt: alle Fehler der Verbindung. Texte wie in der iPhone-App (Encoding.swift).
// Die Meldungen enthalten nie Schlüssel, Tickets oder Nachrichteninhalte.

package capital.bikinibottom.dvhub.link

sealed class LinkException(private val text: () -> String) : Exception() {
    override val message: String get() = text()

    class BadBase64Url : LinkException({ tr("Ungültige Kodierung") })
    class BadLength : LinkException({ tr("Falsche Länge") })
    class BadPublicKey : LinkException({ tr("Ungültiger Schlüssel") })
    class BadEphemeral : LinkException({ tr("Ungültiger Sitzungsschlüssel") })
    class DecryptFailed : LinkException({ tr("Entschlüsselung fehlgeschlagen") })
    class FieldTooLong : LinkException({ tr("Feld zu lang") })
    class Handshake(val step: String) : LinkException({ tr("Handshake: %@", step) })
    class BoxSignatureInvalid : LinkException({ tr("Die Box hat sich nicht korrekt ausgewiesen") })
    class NotAPairingCode : LinkException({ tr("Kein DVhub-Kopplungscode") })
    class VersionUnsupported : LinkException({ tr("Protokollversion wird nicht unterstützt") })
    class Timeout : LinkException({ tr("Zeitüberschreitung") })
    class ProtocolError(val what: String) : LinkException({ tr("Protokollfehler: %@", what) })
    class NoRoute : LinkException({ tr("Kein Weg zur Anlage") })
    class BoxOffline : LinkException({ tr("Anlage nicht verbunden") })
    class PairingDenied : LinkException({ tr("Kopplung abgelehnt") })

    /** Ein Schaltbefehl wurde vor der Übergabe verworfen und geht nie hinaus. */
    class NotSent : LinkException({ tr("Nicht gesendet.") })

    /** Unverschlüsseltes ws:// zu einem Ziel außerhalb des Heimnetzes. */
    class CleartextBlocked : LinkException({ tr("Unverschlüsselte Verbindung außerhalb des Heimnetzes ist gesperrt") })

    /** Geräteschlüssel fehlt oder ist gerade nicht nutzbar (z. B. Gerät gesperrt). */
    class KeyUnavailable(val detail: String) : LinkException({ tr("Geräteschlüssel nicht verfügbar (%@)", detail) })

    /** Kein Netz oder Gegenstelle nicht erreichbar. */
    class NetworkUnavailable : LinkException({ tr("Keine Verbindung.") })

    class Closed(val code: Int, val reason: String) : LinkException({
        if (reason.isEmpty()) tr("Verbindung geschlossen (%@)", code)
        else tr("Verbindung geschlossen: %@ (%@)", reason, code)
    })

    /**
     * Gilt auf jedem Weg: entkoppelt oder Anmeldung ungültig. Dann hilft kein anderer Weg.
     * `box_not_allowed` im Heimnetz heißt dagegen nur „hier antwortet eine andere Box“.
     */
    val isFinalForDevice: Boolean
        get() = this is Closed && (code == 4002 || reason == "device_not_allowed")
}
