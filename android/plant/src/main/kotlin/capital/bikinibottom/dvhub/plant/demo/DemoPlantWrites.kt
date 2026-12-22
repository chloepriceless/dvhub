// DemoPlantWrites.kt: Schreibanfragen an die Demo-Anlage, geprüft wie auf der Box. Eine
// abgelehnte Anfrage ändert nichts. Wie DemoPlant+API.swift.

package capital.bikinibottom.dvhub.plant.demo

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.isNull
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.long
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.present
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.changed
import capital.bikinibottom.dvhub.plant.number
import capital.bikinibottom.dvhub.plant.plusSec
import capital.bikinibottom.dvhub.plant.rounded
import capital.bikinibottom.dvhub.plant.secondsBetween
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import java.time.Instant
import kotlin.math.abs
import kotlin.math.max

private fun JsonElement?.asObject(error: String = "invalid body"): JsonObject = this as? JsonObject ?: reject(error)

private fun JsonElement?.percent(range: ClosedFloatingPointRange<Double>, error: String): Double =
    number?.takeIf { it in range } ?: reject(error)

// ── Not-Halt ────────────────────────────────────────────────────────────────

private const val MAX_EVENTS = 40

internal fun DemoPlant.emergencyStop(stop: Boolean, now: Instant): JsonObject {
    if (state.emergencyStop != stop) {
        // Bis hierher zählt „Sofort laden“ nach dem alten Zustand, ab jetzt nach dem neuen.
        checkpointOverride(now)
        state = state.copy(
            emergencyStop = stop,
            emergencyStopSince = if (stop) now else null,
            events = (state.events + DemoState.Event(now, stop, alarms = 0, severity = 0)).takeLast(MAX_EVENTS),
        )
    }
    return jsonOf("ok" to true, "emergencyStop" to stop)
}

// ── Zeitplan ────────────────────────────────────────────────────────────────

/** `POST /api/schedule/rules` ersetzt alle Regeln von Hand. Plan-Regeln bleiben, wie sie sind. */
internal fun DemoPlant.setRules(body: JsonElement?): JsonObject {
    val list = body["rules"].array
    val valid = list != null && list.all { rule ->
        rule["target"].string != null && (rule["value"] == null || rule["value"].number != null)
    }
    if (list == null || !valid) reject("invalid rule structure")
    val manual = list.filterNot(ScheduleEdit::isAutomation)
    state = state.copy(manualRules = manual)
    return jsonOf("ok" to true, "count" to manual.size)
}

internal fun DemoPlant.toggleRules(body: JsonElement?, now: Instant): JsonObject {
    val ids = body["ids"].array.orEmpty().mapNotNull { it.string }.toSet()
    val enabled = body["enabled"].bool
    if (ids.isEmpty() || enabled == null) reject("ids array required")

    fun hit(rule: JsonElement) = rule["id"].string in ids
    fun switched(rules: List<JsonElement>) = rules.map {
        if (it is JsonObject && hit(it)) it.changed("enabled" to json(enabled)) else it
    }
    val planned = dayRunAt(now).rules.map { it.id }.filter { it in ids }
    val hits = (state.manualRules + state.automationRules).count(::hit) + planned.size
    if (hits == 0) reject("no matching rules", 404)
    val disabled = state.disabledPlanRules.toSet().let { if (enabled) it - planned.toSet() else it + planned }
    state = state.copy(
        manualRules = switched(state.manualRules),
        automationRules = switched(state.automationRules),
        // Merker alter Tage nicht ansammeln.
        disabledPlanRules = disabled.sorted().takeLast(16),
    )
    return jsonOf("ok" to true, "toggled" to hits)
}

internal fun DemoPlant.setScheduleConfig(body: JsonElement?, now: Instant): JsonObject {
    val fields = body.asObject()
    fun field(key: String, old: Double): Double =
        if (key in fields) fields[key].number ?: reject("$key invalid") else old
    val next = state.copy(
        defaultGridSetpointW = field("defaultGridSetpointW", state.defaultGridSetpointW),
        defaultChargeCurrentA = field("defaultChargeCurrentA", state.defaultChargeCurrentA),
        defaultFeedExcessDcPv = field("defaultFeedExcessDcPv", state.defaultFeedExcessDcPv),
    )
    if (abs(next.defaultGridSetpointW) > ScheduleEdit.MAX_GRID_SETPOINT_W ||
        next.defaultChargeCurrentA !in 0.0..ScheduleEdit.MAX_CHARGE_CURRENT_A
    ) {
        reject("value out of range")
    }
    state = next
    return jsonOf("ok" to true, "config" to scheduleConfigJson())
}

// ── Börsenautomatik ─────────────────────────────────────────────────────────

/** Wie die Box (automation-view.js): nur benannte Felder, alles andere ist ein Fehler. */
internal fun DemoPlant.setAutomation(body: JsonElement?): JsonObject {
    val fields = body.asObject()
    if (fields.isEmpty()) reject("nothing to change")
    var next = state
    for ((key, v) in fields) {
        fun invalid(): Nothing = reject("$key invalid")
        fun time(): String = v.string?.takeIf { it.length == 5 }?.let(ScheduleEdit::normalizeTime) ?: invalid()
        next = when (key) {
            "enabled" -> next.copy(automationEnabled = v.bool ?: invalid())
            "searchWindowStart" -> next.copy(automationWindowStart = time())
            "searchWindowEnd" -> next.copy(automationWindowEnd = time())
            "maxDischargeW" ->
                next.copy(automationMaxDischargeW = v.number?.takeIf { abs(it) <= 100_000 } ?: invalid())
            "minSocPct" -> next.copy(automationMinSocPct = v.percent(0.0..100.0, "$key invalid"))
            "targetSlotCount" -> if (v.isNull || v.long in 0L..24L) next else invalid()
            else -> reject("field_not_allowed:${key.take(40)}")
        }
    }
    // Ausgeschaltet verschwinden die Regeln der Automatik aus dem Zeitplan.
    state = if (next.automationEnabled) next else next.copy(automationRules = emptyList())
    return jsonOf("ok" to true, "config" to automationConfigJson())
}

private const val REPLAN_SLOTS = 4

/** „Neu planen“: die vier teuersten Viertelstunden im Suchfenster der nächsten 24 Stunden. */
internal fun DemoPlant.replan(now: Instant): JsonObject {
    if (!state.automationEnabled) {
        state = state.copy(automationRules = emptyList(), automationLastRun = now)
        return jsonOf(
            "ok" to true, "generatedRuleCount" to 0, "availableEnergyKwh" to 0, "lastOutcome" to "disabled", "plan" to null,
        )
    }
    val from = ScheduleEdit.minuteOfDay(state.automationWindowStart) ?: (14 * 60)
    val to = ScheduleEdit.minuteOfDay(state.automationWindowEnd) ?: (9 * 60)
    val horizon = now.plusSeconds(24 * 3600L)
    val best = dayRuns(world.dayContaining(now), 2).flatMap { it.slots }
        .filter { it.start >= now && it.start < horizon }
        .filter { DemoPlant.inWindow(world.minuteOfDay(it.start), from, to) }
        .sortedByDescending { it.spotCt }
        .take(REPLAN_SLOTS)
        .sortedBy { it.start }
    // Aufeinanderfolgende Viertelstunden werden eine Regel.
    val windows = best.fold(emptyList<Pair<Instant, Instant>>()) { done, slot ->
        val last = done.lastOrNull()
        if (last != null && last.second == slot.start) {
            done.dropLast(1) + (last.first to slot.end)
        } else {
            done + (slot.start to slot.end)
        }
    }
    val rules = windows.mapIndexed { i, (start, end) ->
        jsonOf(
            "id" to "sma-${i + 1}", "enabled" to true, "target" to ScheduleEdit.GRID_SETPOINT,
            "start" to world.clock(start), "end" to world.clock(end),
            "value" to num(-abs(state.automationMaxDischargeW)),
            "stopSocPct" to num(state.automationMinSocPct), "source" to "small_market_automation",
        )
    }
    state = state.copy(automationRules = rules, automationLastRun = now)
    val freeKwh = max(0.0, soc(now) - state.automationMinSocPct) / 100 * DemoPlant.BATTERY_KWH
    return jsonOf(
        "ok" to true, "generatedRuleCount" to rules.size, "availableEnergyKwh" to num(freeKwh, 1),
        "lastOutcome" to "ok", "plan" to null,
    )
}

// ── E-Auto ──────────────────────────────────────────────────────────────────

/** `POST /api/ev`: nur die Felder im Körper, mit den Grenzen der Box. */
internal fun DemoPlant.changeEv(body: JsonElement?, now: Instant): JsonObject {
    val fields = body.asObject()
    var next = state
    var changed = false
    fun JsonObject.on(key: String, change: (JsonElement) -> DemoState) {
        val v = this[key] ?: return
        next = change(v)
        changed = true
    }
    fields.on("optimizeEv") { next.copy(evOptimize = it.bool == true) }
    fields.on("onlyWhenPlugged") { next.copy(evOnlyWhenPlugged = it.bool == true) }
    if (fields["departure"].present) {
        val departure = fields["departure"].asObject("departure must be an object")
        departure.on("enabled") { next.copy(evDepartures = it.bool == true) }
        departure.on("targetValue") {
            next.copy(evMinSocPct = it.percent(0.0..100.0, "departure.targetValue must be 0..100"))
        }
        departure.on("maxSocPct") {
            val max = if (it.isNull) null else it.percent(10.0..100.0, "departure.maxSocPct must be 10..100 or empty")
            next.copy(evMaxSocPct = max?.let(::rounded))
        }
        departure.on("once") { next.copy(evOnce = onceOf(it, now)) }
        departure.on("onceMinSocPct") {
            val min = if (it.isNull) null else it.percent(0.0..100.0, "departure.onceMinSocPct must be 0..100 or empty")
            next.copy(evOnceMinSocPct = min)
        }
        departure.on("weeklyDepartures") {
            next.copy(evWeek = normalizeWeek(it.array ?: reject("departure.weeklyDepartures must be a list")))
        }
    }
    if (!changed) reject("nothing to change")
    state = next
    return jsonOf("ok" to true)
}

private fun onceOf(v: JsonElement, now: Instant): Instant? {
    if (v.isNull || v.string == "") return null
    val at = parseIsoInstant(v.string) ?: reject("departure.once must be an ISO date time or empty")
    if (secondsBetween(now, at) <= 30 * 60) reject("departure.once must be more than 30 min in the future")
    return at
}

/** Eine Abfahrt des Wochenplans. `minute` zählt seit Mitternacht. */
internal class WeekDeparture(
    val day: Int,
    val minute: Int,
    val minSocPct: Double?,
    /** „Zuhause ab“ vor dieser Abfahrt, am selben Tag oder am Vortag. */
    val homeFromMinute: Int?,
    val homeFromPrevDay: Boolean,
)

internal fun weekDepartures(week: List<JsonElement>): List<WeekDeparture> = week.mapNotNull { row ->
    val day = row["day"].long ?: return@mapNotNull null
    val minute = ScheduleEdit.minuteOfDay(row["departure"].string) ?: return@mapNotNull null
    WeekDeparture(
        day.toInt(), minute, row["minSocPct"].number,
        ScheduleEdit.minuteOfDay(row["homeFrom"].string), row["homeFromPrevDay"].bool == true,
    )
}

/**
 * Wochenplan prüfen und in feste Form bringen (ev-departure.js parseWeeklyDepartures und
 * normalizeDepartureRows): Montag bis Sonntag, je Tag die Abfahrten nach Uhrzeit. Ein Tag ohne
 * Abfahrt hat genau eine leere Zeile.
 */
internal fun normalizeWeek(list: List<JsonElement>): List<JsonObject> {
    val max = EVEdit.MAX_WEEKLY_DEPARTURES
    if (list.size > max + 7 || list.count { it["departure"].string.orEmpty().isNotBlank() } > max) {
        reject("departure.weeklyDepartures must be a list of up to $max departures")
    }
    val byDay = list.mapIndexed(::normalizeWeekRow)
        .filter { it["departure"].string != "" }
        .sortedWith(
            compareBy<JsonObject> { ScheduleEdit.minuteOfDay(it["departure"].string) }
                .thenByDescending { it["homeFromPrevDay"].bool == true },
        )
        .groupBy { it["day"].long?.toInt() }
    return (1..7).flatMap { day -> byDay[day] ?: listOf(EVEdit.emptyDeparture(day)) }
}

private fun normalizeWeekRow(index: Int, row: JsonElement): JsonObject {
    val path = "departure.weeklyDepartures[$index]"
    row.asObject("$path must be an object")
    val day = row["day"].long?.takeIf { it in 1..7 } ?: reject("$path.day must be a weekday 1..7")
    fun time(key: String): String {
        val text = row[key].string.orEmpty()
        return if (text.isBlank()) "" else ScheduleEdit.normalizeTime(text) ?: reject("$path.$key must be HH:MM or empty")
    }
    fun percent(key: String): JsonElement =
        if (!row[key].present) JsonNull else json(row[key].percent(0.0..100.0, "$path.$key must be 0..100 or empty"))

    val departure = time("departure")
    val home = time("homeFrom")
    if (home.isNotEmpty() && departure.isEmpty()) reject("$path.departure is required with homeFrom")
    val prevDay = home.isNotEmpty() &&
        (row["homeFromPrevDay"].bool ?: EVEdit.defaultHomeFromPrevDay(home, departure))
    // Beide Zeiten sind hier „HH:MM“, der Vergleich der Texte ist also der der Uhrzeiten.
    if (home.isNotEmpty() && !prevDay && home >= departure) {
        reject("$path.homeFrom must be before the departure on the same day")
    }
    return jsonOf(
        "day" to day, "departure" to departure, "homeFrom" to home, "homeFromPrevDay" to prevDay,
        "minSocPct" to percent("minSocPct"), "tripSocPct" to percent("tripSocPct"),
    )
}

// ── Sofort laden ────────────────────────────────────────────────────────────

/** „Sofort laden“ oder „Laden stoppen“, geprüft wie normalizeOverride auf der Box. */
internal fun DemoPlant.setOverride(body: JsonElement?, now: Instant): JsonObject {
    val until = body["durationMin"]?.takeIf { it.present }?.let { v ->
        val minutes = v.number?.takeIf { it > 0 } ?: reject("durationMin must be > 0")
        if (minutes > 48 * 60) reject("until must be within 48 h")
        now.plusSec(minutes * 60)
    }
    val next = if (body["kind"].string == "stop") {
        DemoState.Override("stop", powerW = 0.0, requestedW = 0.0, startedAt = now, until = until)
    } else {
        val power = body["powerW"].number?.takeIf { it > 0 } ?: reject("powerW must be > 0")
        DemoState.Override(
            "charge", powerW = rounded(power.coerceIn(EV_MIN_POWER_W, EV_MAX_POWER_W)),
            requestedW = rounded(power), startedAt = now, until = until,
        )
    }
    // Erst die gültige neue Vorgabe beendet eine laufende. Was die geladen hat, bleibt im Auto.
    finishOverride(now)
    state = state.copy(evOverride = next)
    return jsonOf("ok" to true, "override" to overrideJson(now), "result" to overrideResult(next))
}

internal fun DemoPlant.clearOverride(now: Instant): JsonObject {
    // Wie die Box: Im Not-Halt bleibt „Laden stoppen“ stehen.
    if (state.emergencyStop && state.evOverride?.kind == "stop") reject("emergency_stop_active", 409)
    finishOverride(now)
    return jsonOf("ok" to true, "override" to null, "result" to (pausedResult() ?: jsonOf("ok" to true)), "error" to null)
}

/** Im Not-Halt steuert DVhub die Wallbox nicht: gespeichert, wirkt aber erst nach dem Aufheben. */
private fun DemoPlant.pausedResult(): JsonObject? =
    if (state.emergencyStop) jsonOf("ok" to false, "skipped" to "paused") else null

/** Wie eos-evcc-bridge.js overrideTick: welcher Befehl an die Wallbox ging. */
private fun DemoPlant.overrideResult(o: DemoState.Override): JsonObject = pausedResult() ?: jsonOf(
    "ok" to true, "override" to true, "sent" to jsonOf("action" to o.kind, "chargePowerW" to num(o.powerW)),
)
