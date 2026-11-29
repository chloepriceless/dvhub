// DemoState.kt: was man in der Demo bedient (Not-Halt, Zeitplan, Börsenautomatik, E-Auto).
// Die App speichert ihn als JSON. Wie DemoPlant.State in DemoPlant.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.present
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.plusSec
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.time.Instant

data class DemoState(
    val startedAt: Instant,
    val emergencyStop: Boolean = false,
    val emergencyStopSince: Instant? = null,
    // Zeitplan
    val manualRules: List<JsonElement> = listOf(NIGHT_RULE),
    val disabledPlanRules: List<String> = emptyList(),
    val defaultGridSetpointW: Double = FACTORY_GRID_SETPOINT_W,
    /** Ab Werk so viel, wie der Akku annimmt (175 A ≈ 9 kW). */
    val defaultChargeCurrentA: Double = 175.0,
    val defaultFeedExcessDcPv: Double = 1.0,
    // Börsenautomatik
    val automationEnabled: Boolean = false,
    val automationWindowStart: String = "14:00",
    val automationWindowEnd: String = "09:00",
    val automationMinSocPct: Double = 20.0,
    val automationMaxDischargeW: Double = -9000.0,
    val automationRules: List<JsonElement> = emptyList(),
    val automationLastRun: Instant? = null,
    // E-Auto
    val evOptimize: Boolean = true,
    val evOnlyWhenPlugged: Boolean = true,
    val evDepartures: Boolean = true,
    val evMinSocPct: Double = 80.0,
    val evMaxSocPct: Double? = 90.0,
    val evOnce: Instant? = null,
    val evOnceMinSocPct: Double? = null,
    val evWeek: List<JsonElement> = (1..7).map { factoryDeparture(it) },
    val evOverride: Override? = null,
    /** Was ein beendetes „Sofort laden“ über den Plan hinaus geladen hat. Gilt bis zur nächsten Fahrt. */
    val evExtraPct: Double = 0.0,
    val evExtraUntil: Instant? = null,
    /** Meldungen (Alarme und Not-Halt), wie die Box sie im Briefkasten hinterlegt. */
    val events: List<Event> = listOf(
        Event(startedAt.plusSec(-26.2 * 3600), emergencyStop = false, alarms = 1, severity = 1),
        Event(startedAt.plusSec(-25.8 * 3600), emergencyStop = false, alarms = 0, severity = 0),
    ),
) {
    data class Event(val at: Instant, val emergencyStop: Boolean, val alarms: Int, val severity: Int)

    /** „Sofort laden“ (`charge`) oder „Laden stoppen“ (`stop`). */
    data class Override(
        val kind: String,
        val powerW: Double,
        val requestedW: Double,
        val startedAt: Instant,
        val until: Instant?,
        /**
         * Was „Sofort laden“ bis `accountedAt` wirklich geladen hat (% des Auto-Akkus). Zeit im
         * Not-Halt und unterwegs zählt nicht.
         */
        val chargedPct: Double = 0.0,
        val accountedAt: Instant = startedAt,
    ) {
        val isCharge: Boolean get() = kind == "charge"
    }

    fun toJson(): JsonObject = jsonOf(
        "startedAt" to startedAt.toString(),
        "emergencyStop" to emergencyStop,
        "emergencyStopSince" to emergencyStopSince?.toString(),
        "manualRules" to manualRules,
        "disabledPlanRules" to disabledPlanRules,
        "defaultGridSetpointW" to defaultGridSetpointW,
        "defaultChargeCurrentA" to defaultChargeCurrentA,
        "defaultFeedExcessDcPv" to defaultFeedExcessDcPv,
        "automationEnabled" to automationEnabled,
        "automationWindowStart" to automationWindowStart,
        "automationWindowEnd" to automationWindowEnd,
        "automationMinSocPct" to automationMinSocPct,
        "automationMaxDischargeW" to automationMaxDischargeW,
        "automationRules" to automationRules,
        "automationLastRun" to automationLastRun?.toString(),
        "evOptimize" to evOptimize,
        "evOnlyWhenPlugged" to evOnlyWhenPlugged,
        "evDepartures" to evDepartures,
        "evMinSocPct" to evMinSocPct,
        "evMaxSocPct" to evMaxSocPct,
        "evOnce" to evOnce?.toString(),
        "evOnceMinSocPct" to evOnceMinSocPct,
        "evWeek" to evWeek,
        "evOverride" to evOverride?.let {
            jsonOf(
                "kind" to it.kind, "powerW" to it.powerW, "requestedW" to it.requestedW,
                "startedAt" to it.startedAt.toString(), "until" to it.until?.toString(),
                "chargedPct" to it.chargedPct, "accountedAt" to it.accountedAt.toString(),
            )
        },
        "evExtraPct" to evExtraPct,
        "evExtraUntil" to evExtraUntil?.toString(),
        "events" to events.map {
            jsonOf(
                "at" to it.at.toString(), "emergencyStop" to it.emergencyStop,
                "alarms" to it.alarms, "severity" to it.severity,
            )
        },
    )

    companion object {
        /** Sollwert am Netzpunkt ab Werk: Eigenverbrauch. Der Akku gleicht aus, das Netz bleibt nahe null. */
        const val FACTORY_GRID_SETPOINT_W = -50.0

        private val NIGHT_RULE = jsonOf(
            "id" to "demo-nachtruhe", "enabled" to true, "target" to "chargeCurrentA",
            "start" to "22:00", "end" to "06:00", "value" to 60, "source" to "manual",
        )

        /** Abfahrt an Werktagen um 07:00, freitags mit höherem Ziel. */
        private fun factoryDeparture(day: Int): JsonObject = if (day > 5) EVEdit.emptyDeparture(day) else jsonOf(
            "day" to day, "departure" to "07:00", "homeFrom" to "08:30", "homeFromPrevDay" to true,
            "minSocPct" to (if (day == 5) 90 else null), "tripSocPct" to DemoWorld.EV_TRIP_PCT,
        )

        private class Unreadable : Exception()

        private fun <T : Any> JsonElement?.need(read: (JsonElement?) -> T?): T = read(this) ?: throw Unreadable()

        /** Darf fehlen oder `null` sein („wenn günstig“ aus, kein Einmal-Ziel) und bleibt dann leer. */
        private fun <T : Any> JsonElement?.maybe(read: (JsonElement?) -> T?): T? = if (present) need(read) else null

        private val text: (JsonElement?) -> String? = { it.string }
        private val flag: (JsonElement?) -> Boolean? = { it.bool }
        private val amount: (JsonElement?) -> Double? = { it.double }
        private val count: (JsonElement?) -> Int? = { it.long?.toInt() }
        private val time: (JsonElement?) -> Instant? = { parseIsoInstant(it.string) }
        private val list: (JsonElement?) -> List<JsonElement>? = { it.array }

        /**
         * Gespeicherten Zustand lesen. Ergänzt werden nur Felder, die ein älterer Stand noch
         * nicht kannte (`evExtraPct`, `chargedPct`, `accountedAt`). Was bedient wurde, bleibt.
         * null, wenn das kein Zustand der Demo ist.
         */
        fun fromJson(v: JsonElement?): DemoState? = try {
            DemoState(
                startedAt = v["startedAt"].need(time),
                emergencyStop = v["emergencyStop"].need(flag),
                emergencyStopSince = v["emergencyStopSince"].maybe(time),
                manualRules = v["manualRules"].need(list),
                disabledPlanRules = v["disabledPlanRules"].need(list).map { it.need(text) },
                defaultGridSetpointW = v["defaultGridSetpointW"].need(amount),
                defaultChargeCurrentA = v["defaultChargeCurrentA"].need(amount),
                defaultFeedExcessDcPv = v["defaultFeedExcessDcPv"].need(amount),
                automationEnabled = v["automationEnabled"].need(flag),
                automationWindowStart = v["automationWindowStart"].need(text),
                automationWindowEnd = v["automationWindowEnd"].need(text),
                automationMinSocPct = v["automationMinSocPct"].need(amount),
                automationMaxDischargeW = v["automationMaxDischargeW"].need(amount),
                automationRules = v["automationRules"].need(list),
                automationLastRun = v["automationLastRun"].maybe(time),
                evOptimize = v["evOptimize"].need(flag),
                evOnlyWhenPlugged = v["evOnlyWhenPlugged"].need(flag),
                evDepartures = v["evDepartures"].need(flag),
                evMinSocPct = v["evMinSocPct"].need(amount),
                evMaxSocPct = v["evMaxSocPct"].maybe(amount),
                evOnce = v["evOnce"].maybe(time),
                evOnceMinSocPct = v["evOnceMinSocPct"].maybe(amount),
                evWeek = v["evWeek"].need(list),
                evOverride = v["evOverride"].maybe { readOverride(it) },
                evExtraPct = v["evExtraPct"].maybe(amount) ?: 0.0,
                evExtraUntil = v["evExtraUntil"].maybe(time),
                events = v["events"].need(list).map {
                    Event(it["at"].need(time), it["emergencyStop"].need(flag), it["alarms"].need(count), it["severity"].need(count))
                },
            )
        } catch (_: Unreadable) {
            null
        }

        private fun readOverride(v: JsonElement?): Override {
            val startedAt = v["startedAt"].need(time)
            return Override(
                kind = v["kind"].need(text),
                powerW = v["powerW"].need(amount),
                requestedW = v["requestedW"].need(amount),
                startedAt = startedAt,
                until = v["until"].maybe(time),
                // Aus einem älteren Stand: noch nichts verbucht, gezählt wird ab dem Beginn.
                chargedPct = v["chargedPct"].maybe(amount) ?: 0.0,
                accountedAt = v["accountedAt"].maybe(time) ?: startedAt,
            )
        }
    }
}
