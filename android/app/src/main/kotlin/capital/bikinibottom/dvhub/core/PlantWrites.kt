// PlantWrites.kt: Änderungen an der Anlage außer dem Not-Halt (E-Auto, Zeitplan).
//
// Je Bestätigung geht höchstens ein Befehl hinaus. Er wird nie nachgeholt und nie neu gesendet:
// Noch nicht übergeben verfällt er mit der Anlage, der App im Vordergrund oder nach 15 s.
// Regel: ios/docs/ANSICHTEN.md, „Schaltbefehle: Anlage oder App verlassen“.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import capital.bikinibottom.dvhub.plant.WriteOutcome
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement

/** `closesEditor`: gespeichert, oder der Entwurf passt nicht mehr zum Stand der Anlage. */
data class WriteFeedback(val ok: Boolean, val text: String, val closesEditor: Boolean = ok)

data class WriteState(
    val running: Running? = null,
    /** Letztes Ergebnis je Formular (`Running.form`). */
    val feedback: Map<String, WriteFeedback> = emptyMap(),
) {
    /** `wanted`: der gewünschte Wert eines Schalters, nur zur Anzeige während des Speicherns. */
    data class Running(val form: String, val wanted: Boolean? = null)
}

/** Was eine Änderung mit der Anlage tun darf. */
interface PlantAccess {
    val canControl: Boolean
    suspend fun read(path: String): LinkResponse

    /** Genau einmal je Änderung. Ein zweiter Aufruf sendet nichts. */
    suspend fun write(method: String, path: String, body: JsonElement?): LinkResponse
}

/** Gehört zur Anlage, nicht zur Ansicht: Beim Drehen geht kein Ergebnis verloren. */
class PlantWrites(private val controller: SystemController, private val scope: CoroutineScope) {
    private val mutable = MutableStateFlow(WriteState())
    val state: StateFlow<WriteState> = mutable.asStateFlow()

    private class Attempt(val form: String) {
        val gate = SendGate()
        var job: Job? = null
        var expiry: Job? = null
    }

    private var pending: Attempt? = null

    /** Erst nach der Bestätigung am Gerät aufrufen. Läuft schon eine Änderung, passiert nichts. */
    fun start(form: String, wanted: Boolean? = null, work: suspend PlantAccess.() -> WriteFeedback) {
        if (pending != null) return
        val attempt = Attempt(form)
        pending = attempt
        mutable.update { WriteState(WriteState.Running(form, wanted), it.feedback - form) }
        attempt.job = scope.launch { finish(attempt, run(attempt, work)) }
        attempt.expiry = scope.launch {
            delay(HAND_OVER_MS)
            expire(attempt, tr("Die Anlage hat nicht rechtzeitig geantwortet."))
        }
    }

    private suspend fun run(attempt: Attempt, work: suspend PlantAccess.() -> WriteFeedback): WriteFeedback = try {
        // Auf Android 9 trennt die PIN-Abfrage kurz die Verbindung.
        controller.state.first { it.isOnline }
        object : PlantAccess {
            override val canControl get() = controller.state.value.canControl
            override suspend fun read(path: String) = controller.get(path)
            override suspend fun write(method: String, path: String, body: JsonElement?) =
                controller.send(method, path, body, attempt.gate)
        }.work()
    } catch (e: OutcomeUnknownException) {
        WriteFeedback(false, e.message)
    } catch (e: LinkException) {
        WriteFeedback(false, if (attempt.gate.passed) userMessage(e) else notSent(userMessage(e)))
    }

    private fun notSent(why: String) = "$why ${tr("Es wurde nichts gesendet.")}"

    /** Nur der laufende Versuch ändert den Zustand, nie ein schon verworfener. */
    private fun finish(attempt: Attempt, result: WriteFeedback) {
        if (pending !== attempt) return
        pending = null
        attempt.expiry?.cancel()
        mutable.update { WriteState(feedback = it.feedback + (attempt.form to result)) }
    }

    private fun expire(attempt: Attempt, why: String) {
        if (pending !== attempt || !attempt.gate.close()) return
        finish(attempt, WriteFeedback(false, notSent(why)))
        attempt.job?.cancel()
    }

    /** Anlage gewechselt oder entfernt, App im Hintergrund: Was noch nicht übergeben ist, verfällt. */
    fun drop() {
        pending?.let { expire(it, tr("Vorher abgebrochen.")) }
    }

    fun notConfirmed(form: String) {
        if (pending != null) return
        mutable.update { it.copy(feedback = it.feedback + (form to WriteFeedback(false, tr("Nicht bestätigt. Es wurde nichts gesendet.")))) }
    }

    /** Ein Formular wird neu geöffnet: Das alte Ergebnis gehört nicht dazu. */
    fun clear(form: String) = mutable.update { it.copy(feedback = it.feedback - form) }

    private companion object {
        const val HAND_OVER_MS = 15_000L
    }
}

/** Einfache Änderung: ein Befehl, die Antwort in Worten. */
suspend fun PlantAccess.save(path: String, body: JsonElement): WriteFeedback =
    WriteOutcome.from(write("POST", path, body), canControl).let { WriteFeedback(it.ok, it.message) }
