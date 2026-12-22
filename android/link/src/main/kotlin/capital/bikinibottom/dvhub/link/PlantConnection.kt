// PlantConnection.kt: was die App von einer Verbindung zur Anlage braucht.
//
// Zwei Umsetzungen:
//   • DeviceConnection: die echte Anlage über Heimnetz oder Relay, Ende zu Ende verschlüsselt
//   • DemoConnection:   die eingebaute Beispielanlage, rechnet im Gerät, öffnet nie eine Verbindung
// Ob dahinter eine Anlage oder die Demo steht, entscheidet sich nur dort, wo die Verbindung entsteht.

package capital.bikinibottom.dvhub.link

import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.json.JsonElement
import java.time.Instant
import java.util.concurrent.atomic.AtomicInteger

data class LinkResponse(val status: Int, val body: JsonElement)

data class MailboxItem(val id: String, val slot: String?, val ts: Instant, val message: JsonElement)

sealed interface LinkEvent {
    /** Sitzung steht (Begrüßung der Box, enthält ein neues Ticket: speichern). */
    data class Connected(val welcome: JsonElement) : LinkEvent
    data class Live(val status: JsonElement, val ts: String?) : LinkEvent
    data object BoxOffline : LinkEvent
    data class Message(val message: JsonElement) : LinkEvent
    data class Closed(val error: LinkException?) : LinkEvent
}

/**
 * Letzte Grenze vor dem Senden eines Schaltbefehls. Entweder verwirft ihn jemand (`close`), oder
 * die Verbindung übergibt ihn an die Netzwerkbibliothek (`pass`), nie beides. Danach lässt er
 * sich nicht mehr zurückholen. Gilt für genau einen Befehl.
 */
class SendGate(private val onPass: () -> Unit = {}) {
    private val state = AtomicInteger(OPEN)

    /** true: verworfen, der Befehl geht sicher nie hinaus. false: Er ist schon übergeben. */
    fun close(): Boolean = state.compareAndSet(OPEN, CLOSED) || state.get() == CLOSED

    val passed: Boolean get() = state.get() == PASSED

    /** Unmittelbar vor der Übergabe aufrufen. Bei false darf nichts gesendet werden. */
    fun pass(): Boolean = state.compareAndSet(OPEN, PASSED).also { if (it) onPass() }

    private companion object {
        const val OPEN = 0
        const val CLOSED = 1
        const val PASSED = 2
    }
}

interface PlantConnection {
    /** Ereignisse der Verbindung, für einen Abnehmer zur selben Zeit. Endet nach `Closed`. */
    val events: Flow<LinkEvent>
    val route: LinkRoute

    /** Die Sitzung steht (die Anlage hat sich gemeldet). */
    suspend fun isSessionReady(): Boolean
    suspend fun subscribe(live: Boolean, intervalMs: Int = 2000)
    suspend fun fetchMailbox(timeoutMs: Long = 10_000): List<MailboxItem>
    suspend fun ackMailbox(ids: List<String>)

    /**
     * Genau eine Anfrage, nie automatisch wiederholt. Nach `Timeout` oder einem Abbruch ist
     * offen, ob die Box einen Schaltbefehl noch ausgeführt hat. Mit `gate` (Schaltbefehle) wird
     * erst an dieser Grenze entschieden, ob gesendet wird; ist sie zu, kommt `NotSent`. Bleibt
     * die Antwort aus, trennt die Verbindung sofort, damit nichts Gepuffertes nachkommt.
     */
    suspend fun request(
        method: String,
        path: String,
        body: JsonElement? = null,
        timeoutMs: Long = 20_000,
        gate: SendGate? = null,
    ): LinkResponse

    /**
     * Ab jetzt geht auf dieser Verbindung nichts mehr hinaus, auch keine Pings des Protokolls. Sie
     * wartet nur noch auf offene Antworten und lässt sich danach nur noch schließen.
     */
    suspend fun onlyAwaitAnswers() = Unit

    suspend fun close()
}
