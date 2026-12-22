// Pairing.kt: Ablauf einer Kopplung, unabhängig von der Oberfläche testbar.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkCredentials
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkSigner
import capital.bikinibottom.dvhub.link.PairPayload
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import java.net.URI
import java.net.URISyntaxException
import java.time.Instant

sealed interface PairState {
    data object Idle : PairState

    /** Ohne Bildschirmsperre wird nicht gekoppelt. Ein Knopf führt zur Systemeinstellung. */
    data object NeedsScreenLock : PairState

    /** Dieses Gerät schützt den Schlüssel nur per Software. Weiter nur mit „Trotzdem koppeln“. */
    data object WeakKey : PairState
    data object Connecting : PairState
    data class WaitingForApproval(val name: String, val code: String) : PairState
    data class Done(val name: String) : PairState
    data class Failed(val message: String) : PairState
}

/**
 * Was die Oberfläche von einem erkannten Code sieht. Das Kopplungsgeheimnis ist nicht dabei: Es
 * bleibt in `Pairing` und kommt weder in eine Ansicht noch in deren gespeicherten Zustand.
 */
data class PairOffer(
    val name: String,
    val boxId: String,
    val lan: List<String>,
    val relay: String?,
    val expires: Instant,
) {
    internal constructor(p: PairPayload) :
        this(p.name, p.boxId, p.lan.mapNotNull(::hostOf), p.relay?.let(::hostOf), p.expires)
}

internal fun hostOf(url: String): String? = try {
    val uri = URI(url)
    uri.host?.let { if (uri.port >= 0) "$it:${uri.port}" else it }
} catch (_: URISyntaxException) {
    null
}

/** Was die Kopplung vom Gerät braucht (in der App: DeviceKeys). */
interface PairingKeys {
    val hasScreenLock: Boolean

    class Key(val signer: LinkSigner, val ref: String, val hardwareProtected: Boolean)

    fun create(): Key
    fun delete(ref: String)
}

class Pairing(
    private val keys: PairingKeys,
    private val pair: suspend (PairPayload, LinkSigner, onWait: (String) -> Unit) -> LinkCredentials,
    /** Speichert die neue Anlage. Bei false bleibt die bisherige Kopplung unverändert. */
    private val adopt: (LinkCredentials) -> Boolean,
    private val now: () -> Instant = Instant::now,
    /** Überwacht den Ablauf eines wartenden Codes. */
    private val scope: CoroutineScope,
    /** Millisekunden, die auch im Ruhezustand weiterlaufen und nicht von der Uhrzeit abhängen. */
    private val elapsed: () -> Long,
) {
    private val mutable = MutableStateFlow<PairState>(PairState.Idle)
    val state: StateFlow<PairState> = mutable.asStateFlow()

    private val offers = MutableStateFlow<PairOffer?>(null)

    /** Erkannter Code, der auf „Koppeln“ wartet. */
    val offer: StateFlow<PairOffer?> = offers.asStateFlow()

    private var payload: PairPayload? = null
    private var running = false
    private var weakKeyAnswer: CompletableDeferred<Boolean>? = null

    /** Antwort auf `WeakKey`. */
    fun acceptWeakKey(accept: Boolean) {
        weakKeyAnswer?.complete(accept)
    }

    /**
     * Übernimmt einen Code, koppelt aber noch nicht. Bei true muss der Aufrufer seinen Text
     * verwerfen: Ab jetzt liegt das Geheimnis nur noch hier.
     */
    fun recognize(text: String): Boolean {
        if (running) return false
        val parsed = try {
            PairPayload.parse(text)
        } catch (_: LinkException) {
            return false
        }
        discard()
        payload = parsed
        offers.value = PairOffer(parsed)
        deadline = elapsed() + HOLD_MS
        left = CompletableDeferred()
        expiry = scope.launch {
            awaitDeadline()
            // Läuft schon eine Kopplung, beendet sie ihre eigene Frist (siehe `run`).
            if (!running) expire()
        }
        return true
    }

    private var deadline = 0L
    private var expiry: Job? = null
    private var left = CompletableDeferred<Unit>()

    /**
     * `delay` ruht im Ruhezustand, `elapsed` nicht. Deshalb in kurzen Schritten nachsehen: Nach
     * dem Aufwachen ist der Code spätestens nach einem Schritt überschrieben. Solange Android den
     * Prozess einfriert, läuft nichts; benutzen lässt er sich danach trotzdem nicht mehr.
     */
    private suspend fun awaitDeadline() {
        while (elapsed() < deadline) {
            if (withTimeoutOrNull(minOf(deadline - elapsed(), CHECK_MS)) { left.await() } != null) return
        }
    }

    private fun expire() {
        forgetCode()
        mutable.value = expired
    }

    private val expired get() =
        PairState.Failed(tr("Der QR-Code ist abgelaufen. Bitte in DVhub einen neuen erzeugen."))

    /** Wie `recognize`, für Links: Ein ungültiger Code wird gemeldet. */
    fun recognizeLink(text: String) {
        if (!running && !recognize(text)) {
            discard()
            mutable.value = PairState.Failed(tr("Kein DVhub-Kopplungscode"))
        }
    }

    /**
     * Seite verlassen: verwirft den Code, auch während der Frage zum Schlüssel und beim Verbinden.
     * Ab dem Vergleichscode läuft die Kopplung weiter, das Geheimnis ist dann schon überschrieben.
     */
    fun leave() {
        if (running) left.complete(Unit) else discard()
    }

    /** Verwirft einen wartenden Code samt Geheimnis (Ansicht verlassen, „Anderen Code verwenden“). */
    fun discard() {
        if (running) return
        forgetCode()
        mutable.value = PairState.Idle
    }

    private fun forgetCode() {
        expiry?.cancel()
        expiry = null
        payload?.destroy()
        payload = null
        offers.value = null
    }

    /** Läuft schon eine Kopplung, passiert nichts: Doppeltes Tippen verbrauchte sonst den QR-Code. */
    suspend fun start() {
        val code = payload
        if (running || code == null) return
        if (elapsed() >= deadline) return expire()
        // Ohne Bildschirmsperre bleibt der Code liegen: Danach geht es mit demselben weiter.
        if (!keys.hasScreenLock) {
            mutable.value = PairState.NeedsScreenLock
            return
        }
        running = true
        try {
            mutable.value = run(code)
        } catch (e: CancellationException) {
            mutable.value = PairState.Idle
            throw e
        } finally {
            running = false
            forgetCode()
        }
    }

    private suspend fun run(payload: PairPayload): PairState {
        var key: PairingKeys.Key? = null
        var adopted = false
        try {
            if (payload.expires <= now()) return expired
            if (payload.lan.isEmpty() && payload.relay == null) {
                return PairState.Failed(tr("Der QR-Code enthält keinen Weg zur Anlage."))
            }
            val created = keys.create()
            key = created
            // Vor dem Verbinden fragen: Danach wäre der QR-Code schon verbraucht.
            if (!created.hardwareProtected && !askWeakKey()) {
                return if (elapsed() >= deadline) expired else PairState.Idle
            }
            mutable.value = PairState.Connecting
            // Ab der Anzeige des Vergleichscodes braucht die Kopplung das Geheimnis nicht mehr.
            val credentials = withDeadline {
                pair(payload, created.signer) { code ->
                    payload.destroy()
                    mutable.value = PairState.WaitingForApproval(payload.name, code)
                }
            } ?: return if (left.isCompleted) PairState.Idle else expired
            adopted = adopt(credentials.copy(keyRef = created.ref))
            return if (adopted) {
                PairState.Done(credentials.boxName)
            } else {
                PairState.Failed(
                    tr(
                        "Die Kopplung konnte nicht sicher gespeichert werden. Bitte das Gerät entsperren, " +
                            "in DVhub einen neuen QR-Code erzeugen und erneut koppeln.",
                    ),
                )
            }
        } catch (_: LinkException.PairingDenied) {
            return PairState.Failed(tr("In DVhub abgelehnt."))
        } catch (_: LinkException.BoxSignatureInvalid) {
            return PairState.Failed(tr("Die Gegenstelle hat sich nicht als diese Anlage ausgewiesen."))
        } catch (e: LinkException) {
            return PairState.Failed(userMessage(e))
        } finally {
            // Gilt auch beim Abbruch: Es bleibt kein ungenutzter Schlüssel zurück.
            if (!adopted) key?.let { keys.delete(it.ref) }
        }
    }

    /** Bricht das Verbinden ab, wenn der Code abläuft oder man die Seite verlässt. Das Warten auf die Freigabe nicht. */
    private suspend fun <T : Any> withDeadline(block: suspend () -> T): T? = try {
        coroutineScope {
            val watchdog = launch {
                awaitDeadline()
                if (mutable.value == PairState.Connecting) throw CodeExpired()
            }
            block().also { watchdog.cancel() }
        }
    } catch (_: CodeExpired) {
        null
    }

    private class CodeExpired : Exception()

    private suspend fun askWeakKey(): Boolean {
        val answer = CompletableDeferred<Boolean>()
        weakKeyAnswer = answer
        mutable.value = PairState.WeakKey
        // Eine offene Frage hält den Code nicht länger am Leben.
        val timeout = scope.launch {
            awaitDeadline()
            answer.complete(false)
        }
        return try {
            answer.await()
        } finally {
            timeout.cancel()
            weakKeyAnswer = null
        }
    }

    private companion object {
        const val HOLD_MS = 5 * 60_000L
        const val CHECK_MS = 10_000L
    }
}
