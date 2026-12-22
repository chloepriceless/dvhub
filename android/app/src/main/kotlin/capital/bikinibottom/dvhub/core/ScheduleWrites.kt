// ScheduleWrites.kt: Zeitplan der Steuerung ändern. Vorlage: ScheduleView.swift.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.EditResult
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.WriteOutcome
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

const val SCHEDULE_PATH = "/api/schedule"
const val AUTOMATION_PATH = "/api/schedule/automation/config"

/** Zeitplan, wie ihn die Anlage hält. */
data class ScheduleBoard(
    val schedule: JsonObject,
    /** Börsenautomatik; null, wenn diese Anlage sie der App nicht freigibt (ältere Stände, 403). */
    val automation: JsonObject? = null,
)

fun scheduleUnreadable(answer: LinkResponse): String = tr("Zeitplan nicht lesbar (HTTP %@).", answer.status)

/**
 * Der Endpunkt ersetzt alle Regeln von Hand. Deshalb frisch lesen und genau eine Regel ändern.
 * Steht sie inzwischen anders da, geht nichts hinaus, und der Entwurf gilt nicht mehr.
 */
suspend fun PlantAccess.saveRule(change: ScheduleEdit.Change): WriteFeedback {
    val fresh = read(SCHEDULE_PATH)
    if (fresh.status != 200) return WriteFeedback(false, scheduleUnreadable(fresh))
    return when (val result = ScheduleEdit.payload(fresh.body, change)) {
        is EditResult.Refused ->
            WriteFeedback(false, result.problem.message, closesEditor = result.problem == ScheduleEdit.Problem.ChangedMeanwhile)
        is EditResult.Send -> save("/api/schedule/rules", result.body)
    }
}

suspend fun PlantAccess.toggleRule(id: String, on: Boolean): WriteFeedback =
    save("/api/schedule/rules/toggle", jsonOf("ids" to listOf(id), "enabled" to on))

suspend fun PlantAccess.saveDefaults(body: JsonElement): WriteFeedback = save("/api/schedule/config", body)

suspend fun PlantAccess.saveAutomation(body: JsonElement): WriteFeedback = save(AUTOMATION_PATH, body)

suspend fun PlantAccess.replan(): WriteFeedback {
    val answer = write("POST", "/api/schedule/automation/replan", jsonOf())
    val outcome = WriteOutcome.from(answer, canControl)
    if (!outcome.ok) return WriteFeedback(false, outcome.message)
    return WriteFeedback(
        true,
        when (val n = answer.body["generatedRuleCount"].long) {
            null -> tr("Neu geplant.")
            1L -> tr("Neu geplant: 1 Regel.")
            else -> tr("Neu geplant: %@ Regeln.", n)
        },
        closesEditor = false,
    )
}
