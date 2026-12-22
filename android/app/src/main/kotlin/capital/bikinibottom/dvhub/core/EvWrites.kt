// EvWrites.kt: Änderungen am E-Auto. Vorlage: EVView.swift und EVEdit.setSwitch; Regeln in
// ios/docs/ANSICHTEN.md, „E-Auto: Schalter der Planung speichern sofort“.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.EditResult
import capital.bikinibottom.dvhub.plant.OverrideOutcome
import capital.bikinibottom.dvhub.plant.WriteOutcome
import kotlinx.serialization.json.JsonObject

const val EV_PATH = "/api/ev"

/** Schalter der Planung, die beim Umlegen sofort gelten (ev-tile.js toggleOptimize, toggleOnlyPlugged). */
enum class EvSwitch {
    OPTIMIZE, ONLY_WHEN_PLUGGED;

    fun value(ev: EVState): Boolean = if (this == OPTIMIZE) ev.optimizeEv else ev.onlyWhenPlugged
    fun body(on: Boolean): JsonObject = if (this == OPTIMIZE) EVEdit.optimize(on) else EVEdit.onlyWhenPlugged(on)

    /** Für die Bestätigung am Gerät. */
    fun reason(on: Boolean): String = when (this) {
        OPTIMIZE -> if (on) tr("Auto bei EOS mitplanen") else tr("Auto nicht mehr bei EOS mitplanen")
        ONLY_WHEN_PLUGGED -> if (on) tr("Nur planen, wenn angesteckt") else tr("Auch ohne Stecker planen")
    }

    fun saved(on: Boolean): String = when (this) {
        OPTIMIZE ->
            if (on) tr("EOS plant das Auto jetzt mit – der neue Plan kommt mit dem nächsten EOS-Lauf.")
            else tr("EOS plant das Auto nicht mehr.")
        ONLY_WHEN_PLUGGED ->
            if (on) tr("EOS plant das Auto nur noch, wenn es angesteckt ist.")
            else tr("EOS plant das Auto immer mit, auch ohne Stecker.")
    }
}

/** Stand des Autos aus einer Antwort, sonst null. */
fun evOf(answer: LinkResponse): EVState? = answer.takeIf { it.status == 200 }?.let { EVState.from(it.body) }

fun evUnavailable(answer: LinkResponse): String = tr("E-Auto nicht verfügbar (HTTP %@).", answer.status)

/**
 * Frisch lesen, nur bei unverändertem Schalter senden, zurücklesen. `seen`: so stand er beim
 * Antippen da. `adopt` bekommt jeden gelesenen Stand: Danach richtet sich die Anzeige, nie nach
 * dem Wunsch.
 */
suspend fun PlantAccess.setEvSwitch(sw: EvSwitch, on: Boolean, seen: Boolean, adopt: (EVState) -> Unit): WriteFeedback {
    val fresh = read(EV_PATH)
    val before = evOf(fresh) ?: return WriteFeedback(false, evUnavailable(fresh))
    adopt(before)
    if (sw.value(before) != seen) {
        return WriteFeedback(
            false,
            tr("Der Schalter steht auf der Anlage inzwischen anders. Es wurde nichts geändert; angezeigt ist jetzt der Stand der Anlage."),
        )
    }
    val outcome = WriteOutcome.from(write("POST", EV_PATH, sw.body(on)), canControl)
    // Auch nach einer Ablehnung lesen, damit die Seite den Stand der Anlage zeigt.
    val after = readEv()?.also(adopt)
    return when {
        !outcome.ok -> WriteFeedback(false, outcome.message)
        after == null ->
            WriteFeedback(false, tr("Gespeichert, aber der Stand der Anlage ließ sich nicht zurücklesen. Bitte aktualisieren."))
        sw.value(after) != on ->
            WriteFeedback(false, tr("Die Anlage hat den Schalter nicht übernommen. Angezeigt ist der Stand der Anlage."))
        else -> WriteFeedback(true, sw.saved(on))
    }
}

/** Planung oder Einmal-Ziel. */
suspend fun PlantAccess.saveEv(body: JsonObject, adopt: (EVState) -> Unit): WriteFeedback =
    save(EV_PATH, body).also { readEv()?.let(adopt) }

/**
 * Der Wochenplan geht als Ganzes zur Anlage. Deshalb frisch lesen und nur eine Zeile ändern.
 * Steht sie inzwischen anders da, geht nichts hinaus, und der Entwurf gilt nicht mehr: Ein
 * zweites „Speichern“ träfe sonst eine andere Zeile.
 */
suspend fun PlantAccess.saveEvWeek(change: (EVState) -> EVEdit.WeekChange?, adopt: (EVState) -> Unit): WriteFeedback {
    val fresh = read(EV_PATH)
    val now = evOf(fresh) ?: return WriteFeedback(false, evUnavailable(fresh))
    fun refused(problem: EVEdit.WeekProblem): WriteFeedback {
        adopt(now)
        return WriteFeedback(false, problem.message, closesEditor = problem == EVEdit.WeekProblem.UNKNOWN_ROW)
    }
    val wanted = change(now) ?: return refused(EVEdit.WeekProblem.UNKNOWN_ROW)
    return when (val result = EVEdit.weekPlan(now, wanted)) {
        is EditResult.Refused -> refused(result.problem)
        is EditResult.Send -> saveEv(result.body, adopt)
    }
}

/** „Sofort laden“, „Laden stoppen“ (`body`) oder „Beenden“ (ohne `body`). */
suspend fun PlantAccess.overrideEv(action: OverrideOutcome.Action, body: JsonObject?, adopt: (EVState) -> Unit): WriteFeedback {
    val method = if (action == OverrideOutcome.Action.END) "DELETE" else "POST"
    val outcome = OverrideOutcome.from(write(method, "$EV_PATH/override", body), action, canControl)
    readEv()?.let(adopt)
    return WriteFeedback(outcome.ok, outcome.message)
}

/** Nach dem Schreiben: Misslingt das Lesen, bleibt das Ergebnis des Befehls davon unberührt. */
private suspend fun PlantAccess.readEv(): EVState? = try {
    evOf(read(EV_PATH))
} catch (_: LinkException) {
    null
}
