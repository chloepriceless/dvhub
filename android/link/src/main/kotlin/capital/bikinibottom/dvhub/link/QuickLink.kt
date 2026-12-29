// QuickLink.kt: ein einzelner Abruf ohne Dauerverbindung (Hintergrund, Widgets, Kurzbefehle).
//
// Verbinden (Heimnetz zuerst, dann Relay), einen Stand holen oder eine Anfrage stellen, wieder
// trennen. Quittiert wird hier nichts: Ereignisse im Briefkasten bleiben für die App.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.flow.firstOrNull
import kotlinx.coroutines.flow.mapNotNull
import kotlinx.coroutines.flow.takeWhile
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.serialization.json.JsonElement
import java.time.Instant

data class QuickSnapshot(
    val status: LiveStatus,
    val at: Instant,
    /** true: frisch von der Box; false: letzter Stand aus dem Briefkasten am Relay. */
    val live: Boolean,
    val route: LinkRoute.Kind,
    /** Rechte laut Begrüßung der Box (null, wenn die Box nicht verbunden war). */
    val perms: List<String>?,
    val boxName: String?,
)

class QuickLink(
    private val credentials: LinkCredentials,
    private val signer: LinkSigner,
    private val lanTimeoutMs: Long = 2_500,
    private val relayTimeoutMs: Long = 8_000,
    private val socketFactory: SocketFactory = OkHttpLinkSocket.Factory,
    /**
     * Erneuerte Zugangsdaten aus der Begrüßung (neues Ticket, Relay-Adresse, Rechte): speichern.
     * Sonst verliert, wer nur Widgets nutzt, nach Ablauf des Tickets den Zugang. Kommt erst nach
     * der verschlüsselten Anmeldung und nur bei einer Änderung.
     */
    private val onCredentials: (LinkCredentials) -> Unit = {},
) {
    private suspend fun <T> connected(block: suspend (DeviceConnection) -> T): T {
        val conn = connect()
        try {
            conn.renewedCredentials()?.takeIf { it != credentials }?.let(onCredentials)
            return block(conn)
        } finally {
            conn.close()
        }
    }

    /** Über den ersten Weg verbinden, der antwortet. */
    internal suspend fun connect(): DeviceConnection {
        var last: Exception = LinkException.BoxOffline()
        for (route in credentials.routes) {
            try {
                val timeout = if (route.kind == LinkRoute.Kind.LAN) lanTimeoutMs else relayTimeoutMs
                return DeviceConnection.connect(credentials, signer, route, timeout, socketFactory = socketFactory)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                last = e
                // Entkoppelt oder Ticket ungültig: gilt auf jedem Weg.
                if ((e as? LinkException)?.isFinalForDevice == true) break
            }
        }
        throw last
    }

    /** Aktueller Stand: live von der Box, sonst der letzte aus dem Briefkasten. */
    suspend fun snapshot(liveTimeoutMs: Long = 6_000): QuickSnapshot =
        connected { snapshot(it, liveTimeoutMs) }

    class Answer(val response: LinkResponse, val after: QuickSnapshot?)

    /**
     * Genau eine Anfrage an die Box, nie wiederholt. Danach der frische Stand über dieselbe
     * Verbindung (null, wenn er nicht mehr kam).
     */
    suspend fun request(
        method: String,
        path: String,
        body: JsonElement? = null,
        timeoutMs: Long = 15_000,
    ): Answer = connected { conn ->
        if (!conn.isSessionReady()) throw LinkException.BoxOffline()
        val response = conn.request(method, path, body, timeoutMs)
        val after = try {
            snapshot(conn, 4_000)
        } catch (_: LinkException) {
            null
        }
        Answer(response, after)
    }

    private suspend fun snapshot(conn: DeviceConnection, liveTimeoutMs: Long): QuickSnapshot {
        if (conn.isSessionReady()) {
            val perms = conn.welcomePerms()
            val name = conn.welcomeBoxName()
            conn.subscribe(true, 5000)
            firstLive(conn, liveTimeoutMs)?.let { (status, at) ->
                return QuickSnapshot(status, at, true, conn.route.kind, perms, name)
            }
        }
        // Box nicht verbunden oder kein Live-Wert in der Zeit: letzter Stand aus dem Briefkasten.
        val state = MailboxState().merge(conn.fetchMailbox(6_000)).state
        val status = LiveStatus.from(state.latest)
        val at = state.latestAt
        if (status == null || at == null) throw LinkException.BoxOffline()
        return QuickSnapshot(status, at, false, conn.route.kind, null, null)
    }

    private suspend fun firstLive(conn: DeviceConnection, timeoutMs: Long): Pair<LiveStatus, Instant>? =
        withTimeoutOrNull(timeoutMs) {
            conn.events
                .takeWhile { it !is LinkEvent.Closed && it !is LinkEvent.BoxOffline }
                .mapNotNull { ev ->
                    (ev as? LinkEvent.Live)?.let { live ->
                        LiveStatus.from(live.status)?.let { it to (parseIsoInstant(live.ts) ?: Instant.now()) }
                    }
                }
                .firstOrNull()
        }
}

// ── Antwort auf einen Schaltbefehl ──────────────────────────────────────────

/**
 * Was eine Antwort auf „Not-Halt auslösen/aufheben“ bedeutet. Dieselbe Auswertung für App,
 * Kurzbefehle und Widgets. Fehlermeldungen der Anlage erscheinen wie auf dem iPhone.
 */
sealed interface ControlOutcome {
    data object Done : ControlOutcome

    /** Not-Halt greift, aber der Wechselrichter ließ sich nicht auf 0 W setzen. */
    data class StoppedButNotNeutralized(val reason: String?) : ControlOutcome

    /** Not-Halt greift, DVhub setzt die Geräte noch zurück (ab 1.1). Was offen bleibt, meldet der Kurzstatus. */
    data object StoppedStillReleasing : ControlOutcome
    data class BoxError(val error: String?) : ControlOutcome
    data object NotAllowed : ControlOutcome

    /** 403 ohne eindeutigen Grund. */
    data object Refused : ControlOutcome
    data object Busy : ControlOutcome
    data class Rejected(val status: Int) : ControlOutcome

    /** Die Schaltung hat gegriffen (auch wenn eine Warnung dabei ist). */
    val applied: Boolean get() = this is Done || this is StoppedButNotNeutralized || this is StoppedStillReleasing

    val message: String
        get() = when (this) {
            Done -> tr("Erledigt.")
            StoppedStillReleasing -> tr("Not-Halt ist aktiv. DVhub setzt die Geräte gerade zurück.")
            is StoppedButNotNeutralized -> tr(
                "Not-Halt ist aktiv, aber der Wechselrichter konnte nicht auf 0 W gesetzt werden%@. " +
                    "Der letzte Sollwert kann noch wirken — bitte an der Anlage prüfen.",
                reason?.let { " ($it)" }.orEmpty(),
            )
            is BoxError -> tr("Die Anlage meldet einen Fehler: %@.", error ?: tr("unbekannt"))
            NotAllowed -> tr("Dieses Gerät darf nicht steuern. In DVhub unter Einstellungen → Freigaben → „Handy-App“ freigeben.")
            Refused -> REFUSED_TEXT
            Busy -> tr("Gerade zu viele Anfragen. Bitte gleich noch einmal.")
            is Rejected -> tr("Die Anlage hat abgelehnt (HTTP %@).", status)
        }

    companion object {
        /** Nennt beide möglichen Gründe, weil der Code allein keinen davon belegt. */
        val REFUSED_TEXT: String
            get() = tr(
                "Die Anlage hat den Befehl abgewiesen. Entweder fehlt die Freigabe „Steuern“ (in DVhub unter " +
                    "Einstellungen → Freigaben → „Handy-App“), oder diese DVhub-Version kennt den Befehl noch nicht.",
            )

        fun from(r: LinkResponse): ControlOutcome {
            val n = r.body["neutralize"]
            return when (r.status) {
                200 -> when {
                    r.body["ok"].bool == false -> BoxError(r.body["error"].string)
                    r.body["releasePending"].bool == true -> StoppedStillReleasing
                    n.present && n["ok"].bool != true && n["skipped"].bool != true ->
                        StoppedButNotNeutralized(n["error"].string)
                    else -> Done
                }
                403 -> if (r.body["error"].string == "control_not_allowed") NotAllowed else Refused
                429 -> Busy
                else -> Rejected(r.status)
            }
        }
    }
}
