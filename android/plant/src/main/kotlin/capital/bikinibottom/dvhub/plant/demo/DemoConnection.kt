// DemoConnection.kt: die „Verbindung“ zur Demo-Anlage. Wie DemoConnection.swift.
//
// `DemoBox` hält die Beispielanlage samt Zustand und beantwortet Anfragen wie sonst die Box.
// `DemoConnection` erfüllt dieselbe Schnittstelle wie die echte Verbindung, meldet Begrüßung
// und Live-Werte und öffnet nie eine Netzverbindung: Es gibt hier keinen Socket, keine
// Netzadresse und keinen Schlüssel.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.MailboxItem
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import java.time.ZoneId
import kotlin.math.max

/**
 * Die Box der Demo-Anlage. Ein Exemplar je Programm: App, Widgets und Verbindungen sprechen mit
 * demselben Zustand. Gerechnet wird abseits des Hauptthreads.
 *
 * `clock` ist die Uhr der Demo. `onChange` bekommt jeden geänderten Zustand zum Speichern, der
 * Reihe nach. Es darf die Box nicht selbst aufrufen.
 */
class DemoBox(
    state: DemoState,
    zone: ZoneId,
    private val clock: () -> Instant,
    private val onChange: (DemoState) -> Unit = {},
) {
    private val plant = DemoPlant(state, zone)
    private val mutex = Mutex()

    val world: DemoWorld get() = plant.world

    private suspend fun <T> withPlant(work: (DemoPlant, Instant) -> T): T = withContext(Dispatchers.Default) {
        mutex.withLock {
            val before = plant.state
            val result = work(plant, clock())
            if (plant.state != before) onChange(plant.state)
            result
        }
    }

    suspend fun state(): DemoState = withPlant { plant, _ -> plant.state }

    /** Anfrage wie an die Box (`GET /api/status`, `POST /api/ev` …). */
    suspend fun request(method: String, path: String, body: JsonElement? = null): LinkResponse =
        withPlant { plant, now -> plant.respond(method, path, body, now) }

    /**
     * Kompakt-Status jetzt (Live-Wert). Vorher erledigt sich, was die Zeit erledigt
     * (abgelaufenes „Sofort laden“, Regel am Stopp-Stand), auch ohne Anfrage der App.
     */
    suspend fun status(): JsonObject = withPlant { plant, now ->
        plant.settle(now)
        plant.compactStatus(now)
    }

    suspend fun live(): DemoPlant.Live = withPlant { plant, now ->
        plant.settle(now)
        plant.live(now)
    }

    suspend fun mailbox(): List<MailboxItem> = withPlant { plant, _ -> plant.mailbox() }
}

/** `latencyMs`: kurze Bedenkzeit je Anfrage wie bei einer Box im Heimnetz, damit Ladeanzeigen zu sehen sind. */
class DemoConnection(
    private val box: DemoBox,
    name: String,
    private val latencyMs: Long = 90,
) : PlantConnection {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
    private val sink = Channel<LinkEvent>(64, BufferOverflow.DROP_OLDEST)
    private val lock = Any()
    private var ticker: Job? = null
    private var closed = false

    override val events: Flow<LinkEvent> = sink.receiveAsFlow()
    override val route = LinkRoute("demo://anlage", LinkRoute.Kind.DEMO)

    init {
        // Die Begrüßung liegt sofort bereit, wie bei einer Box, die schon verbunden ist.
        sink.trySend(
            LinkEvent.Connected(
                jsonOf(
                    "perms" to listOf("read", "control"),
                    "box" to jsonOf("name" to name, "version" to DemoPlant.VERSION),
                ),
            ),
        )
    }

    private val isClosed: Boolean get() = synchronized(lock) { closed }

    override suspend fun isSessionReady(): Boolean = !isClosed

    /** Live-Werte im Takt `intervalMs` (mindestens eine halbe Sekunde). Der erste kommt sofort. */
    override suspend fun subscribe(live: Boolean, intervalMs: Int) = synchronized(lock) {
        ticker?.cancel()
        ticker = if (!live || closed) null else scope.launch {
            while (isActive) {
                val status = box.status()
                emit(LinkEvent.Live(status, status["ts"].string))
                delay(max(500, intervalMs).toLong())
            }
        }
    }

    /** Nach `Closed` kommt nichts mehr. */
    private fun emit(event: LinkEvent) = synchronized(lock) {
        if (!closed) sink.trySend(event)
    }

    override suspend fun fetchMailbox(timeoutMs: Long): List<MailboxItem> {
        if (isClosed) throw LinkException.Closed(1000, "")
        return box.mailbox()
    }

    /** Die Demo hebt ihre Meldungen selbst auf. Zu quittieren ist nichts. */
    override suspend fun ackMailbox(ids: List<String>) = Unit

    override suspend fun request(
        method: String,
        path: String,
        body: JsonElement?,
        timeoutMs: Long,
        gate: SendGate?,
    ): LinkResponse {
        if (isClosed) throw LinkException.BoxOffline()
        // Wie bei der echten Verbindung: Wer nicht mehr auf die Antwort wartet, hält eine
        // gestellte Anfrage damit nicht auf.
        return withContext(NonCancellable) {
            delay(latencyMs)
            if (isClosed) throw LinkException.BoxOffline()
            if (gate != null && !gate.pass()) throw LinkException.NotSent()
            box.request(method, path, body)
        }
    }

    override suspend fun close() {
        synchronized(lock) {
            if (closed) return
            sink.trySend(LinkEvent.Closed(null))
            closed = true
            sink.close()
        }
        scope.cancel()
    }
}

/**
 * Die Demo-Anlage in der Anlagenliste. Sie trägt keine Wege, kein Ticket und keinen Schlüssel:
 * Über sie lässt sich nichts erreichen außer der Demo.
 */
fun demoCredentials(name: String) = LinkCredentials(
    boxPub = "",
    boxId = DemoPlant.BOX_ID,
    boxName = name,
    devId = "demo",
    name = "",
    perms = listOf("read", "control"),
    ticket = JsonNull,
    mailboxKey = "",
    relay = null,
    lan = emptyList(),
)

val LinkCredentials.isDemo: Boolean get() = boxId == DemoPlant.BOX_ID
