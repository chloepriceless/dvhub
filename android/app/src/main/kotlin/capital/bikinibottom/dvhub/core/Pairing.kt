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
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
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
) {
    private val mutable = MutableStateFlow<PairState>(PairState.Idle)
    val state: StateFlow<PairState> = mutable.asStateFlow()

    private var running = false
    private var weakKeyAnswer: CompletableDeferred<Boolean>? = null

    /** Antwort auf `WeakKey`. */
    fun acceptWeakKey(accept: Boolean) {
        weakKeyAnswer?.complete(accept)
    }

    fun reset() {
        if (!running) mutable.value = PairState.Idle
    }

    /** Läuft schon eine Kopplung, passiert nichts: Doppeltes Tippen verbrauchte sonst den QR-Code. */
    suspend fun start(text: String) {
        if (running) return
        running = true
        try {
            mutable.value = run(text)
        } catch (e: CancellationException) {
            mutable.value = PairState.Idle
            throw e
        } finally {
            running = false
        }
    }

    private suspend fun run(text: String): PairState {
        if (!keys.hasScreenLock) return PairState.NeedsScreenLock
        val payload = try {
            PairPayload.parse(text)
        } catch (e: LinkException) {
            return PairState.Failed(userMessage(e))
        }
        var key: PairingKeys.Key? = null
        var adopted = false
        try {
            if (payload.expires <= now()) {
                return PairState.Failed(tr("Der QR-Code ist abgelaufen. Bitte in DVhub einen neuen erzeugen."))
            }
            if (payload.lan.isEmpty() && payload.relay == null) {
                return PairState.Failed(tr("Der QR-Code enthält keinen Weg zur Anlage."))
            }
            val created = keys.create()
            key = created
            // Vor dem Verbinden fragen: Danach wäre der QR-Code schon verbraucht.
            if (!created.hardwareProtected && !askWeakKey()) return PairState.Idle
            mutable.value = PairState.Connecting
            val credentials = pair(payload, created.signer) { code ->
                mutable.value = PairState.WaitingForApproval(payload.name, code)
            }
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
            payload.destroy()
        }
    }

    private suspend fun askWeakKey(): Boolean {
        val answer = CompletableDeferred<Boolean>()
        weakKeyAnswer = answer
        mutable.value = PairState.WeakKey
        return try {
            answer.await()
        } finally {
            weakKeyAnswer = null
        }
    }
}
