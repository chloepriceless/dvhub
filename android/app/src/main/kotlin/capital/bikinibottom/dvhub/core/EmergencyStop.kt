// EmergencyStop.kt: Not-Halt auslösen und aufheben.
//
// Genau ein Befehl je Bestätigung. Ob der Not-Halt aktiv ist, sagt allein die Anlage: Nach dem
// Befehl (auch ohne Antwort) wird ihr Zustand gelesen. Ohne Bestätigung bleibt es „offen“.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import capital.bikinibottom.dvhub.plant.StatusDetail
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.withTimeoutOrNull

data class StopResult(
    val message: String,
    val ok: Boolean,
    /** Von der Anlage gelesener Zustand nach dem Befehl, null: nicht bestätigt. */
    val confirmed: Boolean?,
)

class EmergencyStop(private val controller: SystemController) {
    /** Erst aufrufen, nachdem die Rückfrage und die Bestätigung am Gerät durch sind. */
    suspend fun switch(active: Boolean): StopResult {
        val path = if (active) "/api/control/stop" else "/api/control/resume"
        val outcome = try {
            ControlOutcome.from(controller.send("POST", path, jsonOf()))
        } catch (e: OutcomeUnknownException) {
            return afterSilence(active, e.message)
        } catch (e: LinkException) {
            // Sicher nicht gesendet.
            return StopResult(userMessage(e), ok = false, confirmed = null)
        }
        if (!outcome.applied) return StopResult(outcome.message, ok = false, confirmed = null)
        val confirmed = readState()
        return when {
            outcome != ControlOutcome.Done -> StopResult(outcome.message, ok = false, confirmed)
            confirmed == active -> StopResult(describe(active), ok = true, confirmed)
            else -> StopResult(
                tr("Die Anlage hat den Befehl angenommen, den neuen Zustand aber noch nicht bestätigt. Bitte prüfen."),
                ok = false, confirmed,
            )
        }
    }

    private suspend fun afterSilence(wanted: Boolean, unknown: String): StopResult {
        val confirmed = readState()
        return when (confirmed) {
            null -> StopResult(unknown, ok = false, confirmed = null)
            wanted -> StopResult(describe(wanted), ok = true, confirmed)
            else -> StopResult(
                describe(confirmed) + " " + tr("Der Befehl kann noch verspätet ankommen. Bitte prüfe den Zustand noch einmal."),
                ok = false, confirmed,
            )
        }
    }

    private fun describe(active: Boolean) =
        if (active) tr("Die Anlage bestätigt: Not-Halt ist aktiv.")
        else tr("Die Anlage bestätigt: Not-Halt ist nicht aktiv.")

    /** Lesen darf sich wiederholen, der Befehl nie. Wartet kurz, falls gerade neu verbunden wird. */
    private suspend fun readState(): Boolean? = withTimeoutOrNull(CONFIRM_TIMEOUT_MS) {
        controller.state.first { it.isOnline }
        try {
            val answer = controller.get("/api/status")
            if (answer.status == 200) StatusDetail.from(answer.body)?.emergencyStop else null
        } catch (_: LinkException) {
            null
        }
    }

    private companion object {
        const val CONFIRM_TIMEOUT_MS = 15_000L
    }
}
