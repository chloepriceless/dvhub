// EmergencyStop.kt: Not-Halt auslösen und aufheben.
//
// Genau ein Befehl je Bestätigung. Ob der Not-Halt aktiv ist, sagt allein die Anlage: Nach dem
// Befehl (auch ohne Antwort) wird ihr Zustand gelesen. Ohne Bestätigung bleibt es „offen“.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.SendGate
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import capital.bikinibottom.dvhub.plant.StatusDetail
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull

/** Drei verschiedene Dinge, die nie verwechselt werden dürfen. */
enum class Delivery {
    /** Sicher nie gesendet, und es wird auch nichts mehr gesendet. */
    NOT_SENT,

    /** Gesendet und beantwortet (angenommen oder abgelehnt). */
    ANSWERED,

    /** Gesendet, aber ohne Antwort: Ob die Anlage ihn ausgeführt hat, zeigt erst ihr Zustand. */
    NO_ANSWER,
}

data class StopResult(
    val message: String,
    val ok: Boolean,
    /** Von der Anlage gelesener Zustand nach dem Befehl, null: nicht bestätigt. */
    val confirmed: Boolean?,
    val delivery: Delivery,
)

sealed interface StopPhase {
    data object Idle : StopPhase

    /** Bestätigt, aber noch **nicht gesendet**: wartet auf die Verbindung oder die Übergabe. */
    data class Waiting(val active: Boolean) : StopPhase

    /** Ab hier lässt sich der Befehl nicht mehr zurückholen. */
    data class Sending(val active: Boolean) : StopPhase
}

data class StopOperation(val phase: StopPhase = StopPhase.Idle, val result: StopResult? = null) {
    val running: Boolean get() = phase != StopPhase.Idle
}

/**
 * Gehört zur Anlage, nicht zur Ansicht: Ein gesendeter Befehl lässt sich nicht zurückholen. Sein
 * Ergebnis darf deshalb beim Drehen oder Verlassen der Seite nicht verloren gehen.
 *
 * Solange er nur wartet, gilt das Gegenteil: Mit der Anlage, der App im Vordergrund oder der
 * Frist endet auch der Befehl (`drop`). Er wird nirgends gespeichert und nie nachgeholt. Gerade
 * ein verspätetes Aufheben wäre gefährlich.
 *
 * Ist er schon übergeben und unbeantwortet, kommt es beim Verlassen der Anlage oder der App auf
 * die Richtung an: Ein verlorenes Auslösen ist schlimmer als ein spätes, es bekommt ab der
 * Übergabe höchstens 5 s für seine Antwort (`awaitAnswer`). Beim Aufheben ist es umgekehrt.
 */
class EmergencyStop(
    private val controller: SystemController,
    private val scope: CoroutineScope,
    private val elapsed: () -> Long,
) {
    private val mutable = MutableStateFlow(StopOperation())
    val operation: StateFlow<StopOperation> = mutable.asStateFlow()

    /**
     * Erst aufrufen, nachdem die Rückfrage und die Bestätigung am Gerät durch sind. Läuft schon
     * ein Befehl, passiert nichts.
     */
    fun start(active: Boolean) {
        if (mutable.value.running) return
        recheck?.cancel()
        mutable.value = StopOperation(StopPhase.Waiting(active))
        val attempt = Attempt(active)
        pending = attempt
        attempt.job = scope.launch { run(attempt) }
    }

    /** Jeder Versuch ist ein eigenes Objekt: Daran erkennt `finish`, ob die Rückmeldung noch gilt. */
    private inner class Attempt(val active: Boolean) {
        var job: Job? = null

        @Volatile
        var handedOverAt: Long? = null

        /** Beantwortet oder endgültig ohne Antwort. Danach wird nur noch gelesen. */
        val settled = CompletableDeferred<Unit>()

        // Ab `pass` (Übergabe an die Netzwerkbibliothek) lässt sich der Befehl nicht zurückholen.
        // Ein verworfener Versuch kommt nie so weit, sein Riegel ist zu.
        val gate = SendGate {
            handedOverAt = elapsed()
            mutable.value = StopOperation(StopPhase.Sending(active))
        }

        /** Null, wenn die Verbindung nicht auf eine Antwort warten soll. */
        val answerDeadline: Long?
            get() = if (active && gate.passed && !settled.isCompleted) (handedOverAt ?: elapsed()) + ANSWER_MS else null
    }

    private var pending: Attempt? = null

    /** Liest den Zustand nach, sobald man wieder auf dieser Anlage ist. */
    private var recheck: Job? = null

    /** Ein ausgelöster Not-Halt ist übergeben, noch unbeantwortet und in seiner Frist. */
    val awaitsAnswer: Boolean get() = pending?.answerDeadline?.let { it > elapsed() } == true

    /** Hält die Verbindung beim Trennen so lange offen. In kurzen Schritten, weil Timer im Ruhezustand stehen. */
    suspend fun awaitAnswer() {
        val attempt = pending ?: return
        val deadline = attempt.answerDeadline ?: return
        while (true) {
            val left = deadline - elapsed()
            if (left <= 0 || withTimeoutOrNull(minOf(left, STEP_MS)) { attempt.settled.await() } != null) return
        }
    }

    private var retired = false

    /**
     * Die Anlage ist entfernt oder neu gekoppelt. Eine offene Antwort wird noch abgewartet, aber
     * nichts mehr gelesen, und nichts hält die alten Zugangsdaten länger im Speicher.
     */
    fun retire() {
        retired = true
        recheck?.cancel()
        pending?.takeIf { it.settled.isCompleted }?.job?.cancel()
    }

    private suspend fun run(attempt: Attempt) {
        val active = attempt.active
        // Auf Android 9 ist die PIN-Abfrage eine eigene Seite: Die App trennt sich dabei und
        // verbindet sich danach neu. Darauf warten, dann genau einmal senden.
        val online = withTimeoutOrNull(RECONNECT_TIMEOUT_MS) { controller.state.first { it.isOnline } }
        if (online == null) {
            attempt.gate.close()
            return finish(attempt, notSent(active, tr("Keine Verbindung zur Anlage.")))
        }
        val path = if (active) "/api/control/stop" else "/api/control/resume"
        val reply = try {
            Reply.Answer(ControlOutcome.from(controller.send("POST", path, jsonOf(), attempt.gate)))
        } catch (e: OutcomeUnknownException) {
            Reply.Silence(e.message)
        } catch (e: LinkException) {
            return finish(attempt, notSent(active, userMessage(e)))
        } finally {
            attempt.settled.complete(Unit)
        }
        if (reply is Reply.Answer && !reply.outcome.applied) {
            return finish(attempt, StopResult(reply.outcome.message, ok = false, confirmed = null, Delivery.ANSWERED))
        }
        if (retired) return finish(attempt, evaluate(active, reply, confirmed = null))
        val confirmed = withTimeoutOrNull(CONFIRM_TIMEOUT_MS) { readState(RETRY_READ_MS) }
        val result = evaluate(active, reply, confirmed)
        finish(attempt, result)
        if (confirmed == null && mutable.value.result === result) recheck = scope.launch {
            val later = evaluate(active, reply, readState(LATER_READ_MS))
            // Nur solange noch genau dieses Ergebnis gilt.
            if (mutable.value.result === result) mutable.value = StopOperation(result = later)
        }
    }

    private sealed interface Reply {
        class Answer(val outcome: ControlOutcome) : Reply
        class Silence(val message: String) : Reply
    }

    /** Nur der laufende Versuch ändert den Zustand, nie ein schon verworfener. */
    private fun finish(attempt: Attempt, result: StopResult) {
        if (pending !== attempt) return
        pending = null
        mutable.value = StopOperation(result = result)
    }

    /**
     * Verwirft einen Befehl, der noch nicht übergeben ist (Anlage gewechselt, neu gekoppelt oder
     * entfernt, App im Hintergrund, „Abbrechen“). Ein übergebener läuft weiter. `gate` entscheidet
     * das unteilbar, auch wenn gerade in diesem Moment gesendet wird.
     */
    fun drop() {
        val attempt = pending ?: return
        if (!attempt.gate.close()) return
        finish(attempt, notSent(attempt.active, tr("Vorher abgebrochen.")))
        attempt.job?.cancel()
    }

    private fun notSent(active: Boolean, why: String): StopResult {
        val what = if (active) tr("Der Not-Halt wurde nicht gesendet und nicht ausgelöst.")
        else tr("Das Aufheben wurde nicht gesendet, der Not-Halt wurde nicht aufgehoben.")
        return StopResult("$why $what", ok = false, confirmed = null, Delivery.NOT_SENT)
    }

    /** Rückfrage am Gerät abgebrochen. */
    fun notConfirmed() {
        if (mutable.value.running) return
        val message = tr("Nicht bestätigt. Es wurde nichts gesendet.")
        mutable.value = StopOperation(result = StopResult(message, false, null, Delivery.NOT_SENT))
    }

    /** Ohne Antwort bleibt es „ohne Antwort“, auch wenn der neu gelesene Zustand passt. */
    private fun evaluate(active: Boolean, reply: Reply, confirmed: Boolean?): StopResult = when (reply) {
        is Reply.Answer -> when {
            reply.outcome is ControlOutcome.StoppedButNotNeutralized ->
                StopResult(reply.outcome.message, ok = false, confirmed, Delivery.ANSWERED)
            // Die Rücknahme läuft noch: kein Fehlschlag. Was offen bleibt, zeigt der Kurzstatus.
            confirmed == active -> StopResult(
                if (reply.outcome == ControlOutcome.StoppedStillReleasing) "${describe(active)} ${tr("DVhub setzt die Geräte gerade zurück.")}"
                else describe(active),
                ok = true, confirmed, Delivery.ANSWERED,
            )
            else -> StopResult(
                tr("Die Anlage hat den Befehl angenommen, den neuen Zustand aber noch nicht bestätigt. Bitte prüfen."),
                ok = false, confirmed, Delivery.ANSWERED,
            )
        }
        is Reply.Silence -> {
            val silence = tr("Auf den Befehl kam keine Antwort. Der Zustand wurde neu gelesen.")
            when (confirmed) {
                null -> StopResult(reply.message, ok = false, confirmed = null, Delivery.NO_ANSWER)
                active -> StopResult("$silence ${describe(active)}", ok = true, confirmed, Delivery.NO_ANSWER)
                else -> StopResult(
                    "$silence ${describe(confirmed)} " +
                        tr("Der Befehl kann noch verspätet ankommen. Bitte prüfe den Zustand noch einmal."),
                    ok = false, confirmed, Delivery.NO_ANSWER,
                )
            }
        }
    }

    private fun describe(active: Boolean) =
        if (active) tr("Die Anlage bestätigt: Not-Halt ist aktiv.")
        else tr("Die Anlage bestätigt: Not-Halt ist nicht aktiv.")

    /**
     * Lesen darf sich wiederholen, der Befehl nie. Nach einem Befehl ohne Antwort ist die alte
     * Verbindung getrennt: Sie scheitert hier, und gelesen wird auf der neuen. Ist diese Anlage
     * nicht ausgewählt oder die App im Hintergrund, wartet das bis zur nächsten Verbindung.
     */
    private suspend fun readState(retryMs: Long): Boolean {
        while (true) {
            controller.state.first { it.isOnline }
            try {
                val answer = controller.get("/api/status")
                val active = if (answer.status == 200) StatusDetail.from(answer.body)?.emergencyStop else null
                if (active != null) return active
            } catch (_: LinkException) {
                // Noch die alte oder eine gestörte Verbindung.
            }
            delay(retryMs)
        }
    }

    private companion object {
        const val RECONNECT_TIMEOUT_MS = 15_000L
        const val CONFIRM_TIMEOUT_MS = 15_000L
        const val RETRY_READ_MS = 1_000L
        const val LATER_READ_MS = 10_000L

        /** Ab der Übergabe, nur beim Auslösen und nur auf derselben Verbindung. */
        const val ANSWER_MS = 5_000L
        const val STEP_MS = 500L
    }
}
