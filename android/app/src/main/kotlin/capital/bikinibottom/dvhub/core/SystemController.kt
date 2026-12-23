// SystemController.kt: hält die Verbindung zu einer Anlage (wie SystemController.swift).
//
// Er lebt außerhalb der Ansichten: Drehen, Auf- und Zuklappen bauen nur die Oberfläche neu.
// Neu verbunden wird von selbst, Anfragen dagegen gehen genau einmal hinaus. Alles läuft im
// übergebenen `scope` mit einem einzigen Thread (in der App der Hauptthread).

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.HistoryFetch
import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkEvent
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxState
import capital.bikinibottom.dvhub.link.PlantConnection
import capital.bikinibottom.dvhub.link.ReconnectBackoff
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.StatusDetail
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Duration
import java.time.Instant
import java.time.ZoneId

sealed interface Connection {
    data object Idle : Connection
    data object Connecting : Connection
    data class Online(val route: LinkRoute.Kind) : Connection

    /** Das Relay ist erreichbar, die Anlage nicht. */
    data class BoxOffline(val route: LinkRoute.Kind) : Connection

    /** `repair`: Hier hilft nur neu koppeln (entkoppelt oder Geräteschlüssel verloren). */
    data class Offline(val message: String, val repair: Boolean = false) : Connection
}

data class PlantUiState(
    val credentials: LinkCredentials,
    val connection: Connection = Connection.Idle,
    val live: LiveStatus? = null,
    val liveAt: Instant? = null,
    val mailbox: MailboxState = MailboxState(),
    val boxVersion: String? = null,
    /** Rechte laut letzter Begrüßung. Sie gelten sofort, auch wenn das Speichern noch aussteht. */
    val sessionPerms: List<String>? = null,
    /**
     * Voller Status (/api/status). Beträge und Mengen von heute kommen nur von hier: Im
     * Kompakt-Status fehlt der Tag, und ohne Zähler meldet die Box dort 0.
     */
    val detail: StatusDetail? = null,
    val detailAt: Instant? = null,
    /** `/api/status`, wie die Anlage ihn schickt. Ansichten lesen daraus nur benannte Felder. */
    val rawStatus: JsonElement? = null,
    val extras: PlantExtras = PlantExtras(),
    /** Zeitplan zum Bedienen (`/api/schedule`); null, solange er nie zu lesen war. */
    val board: ScheduleBoard? = null,
) {
    /** Der volle Status ist jung genug, um über „jetzt“ etwas zu sagen. */
    fun detailIsFresh(now: Instant): Boolean = detailAt != null && Duration.between(detailAt, now).seconds < 180

    /** Regeln des Zeitplans. Aus einem alten Status stammt keine geltende Vorgabe (`active`). */
    fun schedule(now: Instant): JsonElement? {
        val rules = rawStatus["schedule"] as? JsonObject ?: return null
        return if (detailIsFresh(now)) rules else JsonObject(rules - "active")
    }

    val isOnline get() = connection is Connection.Online
    val canControl get() = "control" in (sessionPerms ?: credentials.perms)

    /** Live-Wert oder Briefkasten, je nachdem, was jünger ist. */
    private val preferLive: Boolean
        get() {
            if (live == null) return false
            val stored = mailbox.latestAt?.takeIf { mailbox.latest != null } ?: return true
            return liveAt != null && liveAt >= stored
        }

    val displayStatus: LiveStatus?
        get() = if (preferLive) live else LiveStatus.from(mailbox.latest) ?: live
    val displayAt: Instant? get() = if (preferLive) liveAt else mailbox.latestAt ?: liveAt
}

/** Was der Controller dauerhaft ablegt (in der App: DisplayStore). */
interface MailboxStorage {
    fun load(boxId: String): MailboxState
    fun save(boxId: String, state: MailboxState): Boolean
}

/**
 * Der Befehl ging hinaus, aber es kam keine Antwort: Offen ist, ob die Anlage ihn ausgeführt
 * hat. Nie von selbst wiederholen.
 */
class OutcomeUnknownException(cause: Throwable) : Exception(cause) {
    override val message: String
        get() = tr(
            "Die Anlage hat nicht geantwortet. Es ist offen, ob sie den Befehl ausgeführt hat. " +
                "Prüfe erst den angezeigten Zustand, bevor du es noch einmal versuchst.",
        )
}

class SystemController(
    credentials: LinkCredentials,
    private val dialer: PlantDialer,
    private val storage: MailboxStorage,
    private val scope: CoroutineScope,
    /** Millisekunden, die auch im Ruhezustand weiterlaufen und nicht von der Uhrzeit abhängen. */
    private val elapsed: () -> Long,
    /** `expected` ist der Stand, mit dem verbunden wurde. Liefert den jetzt gespeicherten Stand. */
    private val renew: (expected: LinkCredentials, renewed: LinkCredentials) -> LinkCredentials = { _, new -> new },
    private val onStatus: (LiveStatus, Instant) -> Unit = { _, _ -> },
    /**
     * Eine Verbindung je Anlage: Ein neuer Durchlauf wartet, bis alle früheren ihre geschlossen
     * haben, auch die der vorherigen Kopplung derselben Anlage.
     */
    private val turn: Mutex = Mutex(),
    private val now: () -> Instant = Instant::now,
) {
    private val mutable = MutableStateFlow(
        PlantUiState(credentials, mailbox = storage.load(credentials.id)),
    )
    val state: StateFlow<PlantUiState> = mutable.asStateFlow()

    val confirmsOnDevice get() = dialer.confirmsOnDevice

    val emergencyStop = EmergencyStop(this, scope, elapsed)
    val writes = PlantWrites(this, scope)

    private val current get() = mutable.value
    private var connection: PlantConnection? = null
    private var loop: Job? = null

    /** Fertige Heimnetz-Verbindung, die die Relay-Verbindung ablösen soll. */
    private var upgrade: PlantConnection? = null

    fun start() {
        if (loop?.isActive == true) return
        loop = scope.launch { turn.withLock { run() } }
    }

    /**
     * Trennt die Verbindung (Hintergrund, andere Anlage gewählt). Wartet sie noch auf die Antwort
     * auf einen ausgelösten Not-Halt, kommt ihr Abbau zurück; er endet spätestens mit dessen Frist.
     */
    fun stop(): Job? {
        val closing = loop?.takeIf { emergencyStop.awaitsAnswer }
        loop?.cancel()
        mutable.update { it.copy(connection = Connection.Idle) }
        return closing
    }

    private suspend fun run() {
        val backoff = ReconnectBackoff()
        try {
            while (true) {
                currentCoroutineContext().ensureActive()
                mutable.update { it.copy(connection = Connection.Connecting) }
                val conn = open()
                if (conn == null) {
                    delay(backoff.afterFailure() * 1000)
                    continue
                }
                connection = conn
                val started = now()
                try {
                    serve(conn)
                } finally {
                    detailLoop?.cancel()
                    connection = null
                    withContext(NonCancellable) {
                        if (emergencyStop.awaitsAnswer) {
                            conn.onlyAwaitAnswers()
                            emergencyStop.awaitAnswer()
                        }
                        conn.close()
                    }
                }
                if (upgrade == null) {
                    val lasted = Duration.between(started, now()).toMillis() / 1000.0
                    delay(backoff.afterConnection(lasted) * 1000)
                }
            }
        } finally {
            upgrade?.close()
            upgrade = null
        }
    }

    /** Erster Weg, der antwortet. Sonst null, der Grund steht dann im Zustand. */
    private suspend fun open(): PlantConnection? {
        upgrade?.let {
            upgrade = null
            return it
        }
        var failure: Exception = LinkException.NoRoute()
        try {
            val connect = dialer.prepare(current.credentials)
            for (route in dialer.routes(current.credentials)) {
                try {
                    return connect(route)
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    failure = e
                    // Entkoppelt gilt auf jedem Weg. Antwortet im Heimnetz nur eine andere Box, weiter zum Relay.
                    if ((e as? LinkException)?.isFinalForDevice == true) break
                }
            }
        } catch (e: LinkException) {
            failure = e
        }
        currentCoroutineContext().ensureActive()
        showFailure(failure)
        return null
    }

    private fun showFailure(e: Exception) {
        val repair = (e as? LinkException)?.isFinalForDevice == true || e is LinkException.KeyUnavailable
        mutable.update { it.copy(connection = Connection.Offline(userMessage(e), repair)) }
    }

    private suspend fun serve(conn: PlantConnection) {
        val kind = conn.route.kind
        // Steht die Sitzung schon, liegt `Connected` im Puffer und richtet sie unten ein.
        if (!conn.isSessionReady()) {
            mutable.update { it.copy(connection = Connection.BoxOffline(kind)) }
            loadMailbox(conn)
        }
        val probe = if (kind == LinkRoute.Kind.RELAY) scope.launch { probeLan(conn) } else null
        try {
            conn.events.collect { event -> handle(event, conn, kind) }
        } finally {
            probe?.cancel()
            // Auf das Ende warten, damit keine eben geöffnete Verbindung liegen bleibt.
            withContext(NonCancellable) { probe?.join() }
        }
    }

    private suspend fun handle(event: LinkEvent, conn: PlantConnection, kind: LinkRoute.Kind) {
        when (event) {
            is LinkEvent.Connected -> {
                mutable.update {
                    it.copy(
                        boxVersion = event.welcome["box"]["version"].string,
                        connection = Connection.Online(kind),
                    )
                }
                adopt(event.welcome)
                try {
                    conn.subscribe(true, LIVE_INTERVAL_MS)
                } catch (_: LinkException) {
                    return // `Closed` oder `BoxOffline` folgt als Ereignis.
                }
                loadMailbox(conn)
                // Erst die Live-Werte, dann die größere Abfrage.
                detailLoop?.cancel()
                detailLoop = scope.launch { pollDetail(conn) }
            }
            is LinkEvent.Live -> LiveStatus.from(event.status)?.let { status ->
                val at = parseIsoInstant(event.ts) ?: now()
                val before = current.live
                mutable.update { it.copy(live = status, liveAt = at) }
                onStatus(status, at)
                // Neue Vorgabe oder Not-Halt: den Grund gleich mitlesen, sonst stünde der alte daneben.
                val changed = before != null &&
                    (before.gridSetpointW != status.gridSetpointW || before.emergencyStop != status.emergencyStop)
                if (changed) scope.launch { refreshDetail(maxAgeSeconds = 5) }
            }
            LinkEvent.BoxOffline -> {
                mutable.update { it.copy(connection = Connection.BoxOffline(kind)) }
                loadMailbox(conn)
            }
            // Die Box hat ihre Relay-Adresse geändert: übernehmen, bevor sie die alte trennt.
            is LinkEvent.Message -> if (event.message["t"].string == "relay") {
                adopt(jsonOf("relay" to event.message["relay"]))
            }
            is LinkEvent.Closed -> event.error?.let(::showFailure)
        }
    }

    private fun adopt(welcome: JsonElement) {
        val updated = current.credentials.applying(welcome)
        mutable.update { it.copy(sessionPerms = updated.perms) }
        if (updated == current.credentials) return
        // Nur was gespeichert ist, gilt als neuer Stand: Sonst passte der nächste Vergleich nie mehr.
        replaceCredentials(renew(current.credentials, updated))
    }

    /** Anderswo erneuert (Widget, Hintergrundabruf). */
    fun replaceCredentials(stored: LinkCredentials) = mutable.update { it.copy(credentials = stored) }

    /** Über das Relay verbunden: regelmäßig prüfen, ob das Heimnetz wieder geht. */
    private suspend fun probeLan(relay: PlantConnection) {
        val routes = dialer.routes(current.credentials).filter { it.kind == LinkRoute.Kind.LAN }
        if (routes.isEmpty()) return
        while (true) {
            delay(LAN_PROBE_MS)
            for (route in routes) {
                val conn = try {
                    dialer.prepare(current.credentials)(route)
                } catch (e: CancellationException) {
                    throw e
                } catch (_: Exception) {
                    continue
                }
                var keep = false
                try {
                    // Mitten in einer Anfrage nicht umschalten: Ihr Ergebnis ginge verloren.
                    if (conn.isSessionReady() && openRequests == 0) {
                        upgrade = conn
                        keep = true
                    }
                } finally {
                    if (!keep) conn.close()
                }
                if (keep) {
                    relay.close()
                    return
                }
            }
        }
    }

    private var mailboxUnsaved = false

    private suspend fun loadMailbox(conn: PlantConnection) {
        try {
            val merged = current.mailbox.merge(conn.fetchMailbox())
            val changed = merged.state != current.mailbox
            if (changed) mutable.update { it.copy(mailbox = merged.state) }
            // Erst quittieren, wenn gespeichert ist. Ein misslungenes Speichern wird nachgeholt,
            // auch wenn beim nächsten Abholen nichts Neues dabei ist.
            mailboxUnsaved = mailboxUnsaved || changed
            if (mailboxUnsaved) mailboxUnsaved = !storage.save(current.credentials.id, merged.state)
            val saved = !mailboxUnsaved
            if (changed) {
                val status = current.displayStatus
                val at = current.displayAt
                if (status != null && at != null) onStatus(status, at)
            }
            if (saved && merged.ack.isNotEmpty()) conn.ackMailbox(merged.ack)
        } catch (_: LinkException) {
            // Ohne Briefkasten bleibt der letzte bekannte Stand mit Uhrzeit stehen.
        }
    }

    private var detailLoop: Job? = null

    /** Hält `detail` aktuell, solange diese Verbindung steht. Nur lesend, mit Abstand. */
    private suspend fun pollDetail(conn: PlantConnection) {
        while (true) {
            if (connection === conn && current.isOnline) refreshDetail()
            delay(DETAIL_INTERVAL_MS)
        }
    }

    private val detailTurn = Mutex()

    /** Vollen Status holen, wenn der letzte mindestens so alt ist. */
    suspend fun refreshDetail(maxAgeSeconds: Long = 0) = detailTurn.withLock {
        val last = current.detailAt
        if (last != null && Duration.between(last, now()).seconds < maxAgeSeconds) return@withLock
        try {
            val answer = get("/api/status")
            val detail = StatusDetail.from(answer.body)
            if (answer.status == 200 && detail != null) {
                mutable.update { it.copy(detail = detail, detailAt = now(), rawStatus = answer.body) }
            }
        } catch (_: LinkException) {
            // Der letzte Stand bleibt. Ob er von heute ist, prüft `StatusDetail.today`.
        }
    }

    private val extrasTurn = Mutex()

    /**
     * EOS-Plan, E-Auto, Verlauf und (mit `energy`) Energie von heute, jedes nur, wenn es alt genug ist.
     * Die Energie kommt zuletzt: Rechnet die Anlage lange an der Historie, steht alles andere schon da.
     */
    suspend fun refreshExtras(zone: ZoneId, force: Boolean = false, energy: Boolean = true) {
        extrasTurn.withLock {
            if (!current.isOnline) return@withLock
            val before = evGeneration
            val next = current.extras.refreshed(this, now(), zone, force)
            mutable.update {
                val merged = next.withEnergyOf(it.extras)
                it.copy(extras = if (before == evGeneration) merged else merged.withEvOf(it.extras))
            }
        }
        if (energy) refreshEnergy(force)
    }

    /** Die Historie von heute hat ihre eigene Reihe, damit sie nichts anderes aufhält. */
    private val energyTurn = Mutex()

    suspend fun refreshEnergy(force: Boolean = false) = energyTurn.withLock {
        if (!current.isOnline) return@withLock
        val next = current.extras.withEnergy(this, now(), force)
        mutable.update { it.copy(extras = it.extras.withEnergyOf(next)) }
    }

    /**
     * Zählt jeden übernommenen Stand des Autos. Ein Lesen, das vorher begonnen hat, überschreibt
     * ihn nicht mehr, sonst stünde nach dem Speichern kurz der alte Schalter da.
     */
    private var evGeneration = 0

    fun adoptEv(ev: EVState) {
        evGeneration++
        mutable.update { it.copy(extras = it.extras.copy(ev = ev, evAt = now(), evError = null)) }
    }

    private var scheduleReads = 0
    private var scheduleShown = 0

    /** Ein früher begonnenes Lesen überschreibt kein späteres. */
    suspend fun refreshSchedule() {
        if (!current.isOnline) return
        val ticket = ++scheduleReads
        try {
            val schedule = get(SCHEDULE_PATH).takeIf { it.status == 200 }?.body as? JsonObject ?: return
            // Ältere Stände geben die Börsenautomatik der App nicht frei: Dann fehlt nur ihre Karte.
            val automation = get(AUTOMATION_PATH).takeIf { it.status == 200 }?.body as? JsonObject
            if (ticket < scheduleShown) return
            scheduleShown = ticket
            mutable.update { it.copy(board = ScheduleBoard(schedule, automation)) }
        } catch (_: LinkException) {
            // Der letzte Stand bleibt. Vor jedem Speichern wird ohnehin frisch gelesen.
        }
    }

    /** Nur das Auto, für seine Seite. */
    suspend fun refreshEv() {
        if (!current.isOnline) return
        val before = evGeneration
        val (ev, error) = try {
            val answer = get(EV_PATH)
            evOf(answer).let { it to if (it == null) evUnavailable(answer) else null }
        } catch (e: LinkException) {
            null to userMessage(e)
        }
        if (before != evGeneration) return
        if (ev != null) adoptEv(ev) else mutable.update { it.copy(extras = it.extras.copy(evError = error)) }
    }

    /** Energie je Viertelstunde und Prognose des Bezugspreises für den Markt. */
    suspend fun refreshMarketExtras(force: Boolean = false) {
        extrasTurn.withLock {
            if (!current.isOnline) return@withLock
            val next = current.extras.refreshedForMarket(this, now(), force)
            mutable.update { it.copy(extras = it.extras.withOutlookOf(next)) }
        }
        refreshEnergy(force)
    }

    /**
     * `date`: YYYY-MM-DD, irgendein Tag des Zeitraums. `repeat`: Rechnet die Anlage noch, wird weiter
     * gefragt, bis der Aufrufer abbricht (Historie). Ohne bleibt es bei einer Anfrage (Markt, Details).
     */
    suspend fun history(view: HistoryPeriod, date: String, zone: ZoneId, repeat: Boolean = false): HistoryAnswer = try {
        // Stand der Zahlen: bei Beginn der Abfrage, auch wenn die Anlage lange rechnet.
        val asked = now()
        val outcome = HistoryFetch.load(HistoryAnswer.path(view, date), retry = repeat, now = elapsed) { path, timeoutMs ->
            get(path, timeoutMs)
        }
        when (outcome) {
            is HistoryFetch.Outcome.Response -> when (val answer = HistoryAnswer.from(outcome.response, view, date, zone)) {
                is HistoryAnswer.Ok -> HistoryAnswer.Ok(answer.summary.copy(loadedAt = asked))
                else -> answer
            }
            HistoryFetch.Outcome.StillComputing -> HistoryAnswer.stillComputing()
            // Nur mit `wanted`: Hier beendet der Abbruch der Coroutine die Wiederholung.
            HistoryFetch.Outcome.Abandoned -> throw CancellationException()
        }
    } catch (e: LinkException) {
        HistoryAnswer.Failed(userMessage(e))
    }

    private var openRequests = 0

    /** Lesende Anfrage. */
    suspend fun get(path: String, timeoutMs: Long = REQUEST_TIMEOUT_MS): LinkResponse =
        exchange("GET", path, null, timeoutMs = timeoutMs)

    /**
     * Schaltbefehl, genau einmal gesendet. Wirft `LinkException`, wenn er sicher nie hinausging
     * (auch nicht später), und `OutcomeUnknownException`, wenn er übergeben wurde und keine
     * Antwort kam. Dazwischen liegt allein `gate`.
     */
    suspend fun send(
        method: String,
        path: String,
        body: JsonElement?,
        gate: SendGate = SendGate(),
    ): LinkResponse = try {
        exchange(method, path, body, gate)
    } catch (e: LinkException) {
        throw if (gate.close()) e else OutcomeUnknownException(e)
    }

    private suspend fun exchange(
        method: String,
        path: String,
        body: JsonElement?,
        gate: SendGate? = null,
        timeoutMs: Long = REQUEST_TIMEOUT_MS,
    ): LinkResponse {
        val conn = connection?.takeIf { current.isOnline } ?: throw LinkException.BoxOffline()
        openRequests++
        try {
            return conn.request(method, path, body, timeoutMs, gate)
        } finally {
            openRequests--
        }
    }

    private companion object {
        const val LIVE_INTERVAL_MS = 2000
        const val REQUEST_TIMEOUT_MS = 20_000L
        const val LAN_PROBE_MS = 30_000L
        const val DETAIL_INTERVAL_MS = 60_000L
    }
}
