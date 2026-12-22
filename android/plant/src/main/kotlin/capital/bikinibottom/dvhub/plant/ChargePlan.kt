// ChargePlan.kt: was EOS für das Auto geplant hat (GET /api/ev → plan). Beschreibung:
// ios/docs/ANSICHTEN.md, „E-Auto: Ladeplan von EOS“.
//
// Quellen: ev-departure.js summarizeEvPlan, ev-tile.js evSteps und renderSummary

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.string
import kotlinx.serialization.json.JsonElement
import java.time.Instant

/** Was die Karte „Ladeplan von EOS“ zeigt. Immer über `EVState.chargePlanState(now)`. */
sealed interface ChargePlanState {
    /** EOS plant das Auto nicht mit. */
    data object NotPlanned : ChargePlanState

    /** Vorplanen geht nicht. Der Grund kommt von der Box. */
    data class Blocked(val reason: String) : ChargePlanState
    data object WaitingForPlug : ChargePlanState

    /** Nicht bei EOS angemeldet. */
    data class NotRegistered(val reason: String?) : ChargePlanState
    data class NoPlan(val error: String?) : ChargePlanState

    /**
     * Der Plan passt nicht zur Wirklichkeit (Ladung vor der Ankunft). Dann zeigt die App nichts
     * davon und rechnet nichts um.
     */
    data object Unreliable : ChargePlanState
    data class Plan(val plan: ChargePlan) : ChargePlanState
}

data class ChargePlan(
    val slots: List<Slot>,
    val slotMinutes: Double,
    /** Ladefenster bis zur Abfahrt. */
    val windows: List<Window>,
    /** Energie bis zur Abfahrt. */
    val energyKwh: Double?,
    val socAtDeparture: Double?,
    val targetReachedAt: Instant?,
    val generatedAt: Instant?,
) {
    data class Slot(
        val start: Instant,
        /** null: EOS plant hier kein Auto. Das ist nicht dasselbe wie 0 W. */
        val powerW: Double?,
        /** Ladestand zu Beginn des Abschnitts. */
        val socPct: Double?,
    )

    data class Window(val start: Instant, val end: Instant, val maxW: Double?, val kwh: Double?)

    /** Ladestufe: Zeit mit gleicher Leistung. */
    data class Step(val start: Instant, val end: Instant, val powerW: Double)

    /** Die Ladestufen. Sie reichen wie `slots` auch über die Abfahrt hinaus. */
    val steps: List<Step>
        get() {
            val steps = ArrayList<Step>()
            for (slot in slots) {
                val power = slot.powerW?.takeIf { it > 0 } ?: continue
                val end = slot.start.plusSec(slotMinutes * 60)
                val last = steps.lastOrNull()
                if (last != null && last.powerW == power && last.end == slot.start) {
                    steps[steps.size - 1] = last.copy(end = end)
                } else {
                    steps += Step(slot.start, end, power)
                }
            }
            return steps
        }

    /**
     * Plant EOS Ladung, die vor der Ankunft beginnt? EOS rundet den frühesten Ladestart auf, bei
     * richtiger Vorplanung kommt das also nicht vor.
     */
    internal fun chargesBefore(arrival: Instant): Boolean =
        slots.any { it.start < arrival && (it.powerW ?: 0.0) > 0 } || windows.any { it.start < arrival }

    companion object {
        internal fun from(plan: JsonElement?): ChargePlan? {
            if (plan["hasEv"].bool != true) return null
            return ChargePlan(
                slots = plan["slots"].array.orEmpty().mapNotNull { slot ->
                    parseIsoInstant(slot["ts"].string)?.let { Slot(it, slot["powerW"].number, slot["socPct"].number) }
                }.sortedBy { it.start },
                slotMinutes = slotMinutes(plan),
                windows = plan["windows"].array.orEmpty().mapNotNull(::window).sortedBy { it.start },
                energyKwh = plan["energyKwh"].number,
                socAtDeparture = plan["socAtDeparture"].number,
                targetReachedAt = parseIsoInstant(plan["targetReachedAt"].string),
                generatedAt = parseIsoInstant(plan["generatedAt"].string),
            )
        }

        private fun window(v: JsonElement): Window? {
            val start = parseIsoInstant(v["start"].string) ?: return null
            val end = parseIsoInstant(v["end"].string) ?: return null
            return if (end > start) Window(start, end, v["maxW"].number, v["kwh"].number) else null
        }
    }
}
