// EV.kt: Stand der E-Auto-Planung, Körper für Änderungen und die Antworten auf „Sofort laden“.
// Wie Control.swift.
//
// Quellen (der Node-Code ist die Referenz):
//   GET/POST /api/ev → dvhub/routes-api.js, services/optimizer/ev-departure.js

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.isNull
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.parseIsoInstant
import capital.bikinibottom.dvhub.link.present
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.text.NumberFormat
import java.time.Instant

/** Stand aus `GET /api/ev`: nur die Felder, die die App zeigt oder ändert. */
data class EVState(
    val optimizeEv: Boolean = false,
    val onlyWhenPlugged: Boolean = true,
    val chargerConfigured: Boolean = false,
    val vehicle: Vehicle = Vehicle(),
    val departureEnabled: Boolean = false,
    /** Allgemeiner Mindest-Ladestand bis zur Abfahrt in %. */
    val defaultMinSocPct: Double? = null,
    /** Ladestand „wenn günstig“; null = aus. */
    val maxSocPct: Double? = null,
    val once: Instant? = null,
    val onceMinSocPct: Double? = null,
    val nextDeparture: Instant? = null,
    val nextTargetSocPct: Double? = null,
    /** „once“ oder „weekly“. */
    val nextSource: String? = null,
    /** Die Zeilen des Wochenplans, die die App versteht. */
    val week: List<WeekRow> = emptyList(),
    /** Der ganze Wochenplan, wie die Box ihn hält; null, wenn sie keinen geliefert hat. */
    val weekRaw: List<JsonElement>? = null,
    /** Nächste Ankunft vor dieser Abfahrt, falls bekannt. */
    val arrivalAt: Instant? = null,
    val maxChargeW: Double? = null,
    /** Ladeplan, wie ihn die Box liefert. Nur über `chargePlanState` lesen: Er kann unpassend sein. */
    internal val chargePlan: ChargePlan? = null,
    val planError: String? = null,
    /** „Sofort laden“ oder „Laden stoppen“, solange es gilt. */
    val activeOverride: Override? = null,
    val overrideLimits: OverrideLimits? = null,
    val lastCommandError: String? = null,
) {
    data class Vehicle(
        val title: String? = null,
        val socPct: Double? = null,
        val rangeKm: Double? = null,
        val connected: Boolean? = null,
        val charging: Boolean? = null,
        val chargePowerW: Double? = null,
        val plugged: Boolean? = null,
        /** Ist das Auto bei EOS angemeldet? */
        val registered: Boolean? = null,
        val registrationReason: String? = null,
        /** „preplan“, „plugged“ oder „always“. */
        val registrationMode: String? = null,
        /** Frühester Ladestart beim Vorplanen. */
        val chargeStartAt: Instant? = null,
        /** Warum Vorplanen nicht geht. */
        val preplanBlocked: String? = null,
    )

    /** Was die Karte „Ladeplan von EOS“ zeigt. Reihenfolge wie ev-tile.js renderSummary. */
    fun chargePlanState(now: Instant): ChargePlanState {
        val here = vehicle.plugged == true || vehicle.connected == true
        return when {
            !optimizeEv -> ChargePlanState.NotPlanned
            vehicle.registered == false && !vehicle.preplanBlocked.isNullOrEmpty() ->
                ChargePlanState.Blocked(vehicle.preplanBlocked)
            vehicle.registered == false && onlyWhenPlugged && vehicle.plugged != true -> ChargePlanState.WaitingForPlug
            vehicle.registered == false -> ChargePlanState.NotRegistered(vehicle.registrationReason)
            chargePlan == null -> ChargePlanState.NoPlan(planError)
            // Vor der Ankunft kann das Auto nicht laden.
            !here && arrivalAt != null && arrivalAt > now && chargePlan.chargesBefore(arrivalAt) ->
                ChargePlanState.Unreliable
            else -> ChargePlanState.Plan(chargePlan)
        }
    }

    /** Eine Zeile des Wochenplans. Sie gehört zum Tag der Abfahrt. */
    data class WeekRow(
        val raw: JsonObject,
        /** Platz in `weekRaw`. */
        val index: Int,
        /** 1 = Montag … 7 = Sonntag. */
        val day: Int,
        /** „HH:MM“ oder leer (an dem Tag keine Abfahrt). */
        val departure: String,
        val minSocPct: Double?,
        /** Verbrauch der Fahrt ab dieser Abfahrt in % des Akkus. */
        val tripSocPct: Double?,
        /** „Zuhause ab“: wann das Auto vor dieser Abfahrt wieder da ist („HH:MM“ oder leer). */
        val homeFrom: String,
        /** „Zuhause ab“ liegt am Vortag der Abfahrt. */
        val homeFromPrevDay: Boolean,
    ) {
        val hasDeparture: Boolean get() = departure.isNotEmpty()
    }

    data class Override(val stop: Boolean, val powerW: Double?, val until: Instant?)

    /** Leistung, die „Sofort laden“ annehmen kann. Die Box begrenzt selbst darauf. */
    data class OverrideLimits(val minPowerW: Double, val maxPowerW: Double)

    companion object {
        fun from(v: JsonElement?): EVState? {
            if (v !is JsonObject || v["ok"].bool == false) return null
            val vehicle = v["vehicle"]
            val departure = v["departure"]
            val next = departure["resolved"]
            val weekRaw = departure["weeklyDepartures"].array
            return EVState(
                optimizeEv = v["optimizeEv"].bool == true,
                onlyWhenPlugged = v["onlyWhenPlugged"].bool != false,
                chargerConfigured = v["chargerConfigured"].bool == true,
                vehicle = Vehicle(
                    title = vehicle["title"].string,
                    socPct = vehicle["socPct"].number,
                    rangeKm = vehicle["rangeKm"].number,
                    connected = vehicle["connected"].bool,
                    charging = vehicle["charging"].bool,
                    chargePowerW = vehicle["chargePowerW"].number,
                    plugged = vehicle["plugged"].bool,
                    registered = vehicle["registered"].bool,
                    registrationReason = vehicle["registrationReason"].string,
                    registrationMode = vehicle["registrationMode"].string,
                    chargeStartAt = parseIsoInstant(vehicle["chargeStartAt"].string),
                    preplanBlocked = vehicle["preplanBlocked"].string,
                ),
                departureEnabled = departure["enabled"].bool == true,
                defaultMinSocPct = departure["defaultMinSocPct"].number,
                maxSocPct = departure["maxSocPct"].number,
                once = parseIsoInstant(departure["once"].string),
                onceMinSocPct = departure["onceMinSocPct"].number,
                nextDeparture = parseIsoInstant(next["departureAt"].string),
                nextTargetSocPct = next["targetSocPct"].number,
                nextSource = next["source"].string,
                week = weekRaw.orEmpty().mapIndexedNotNull(::weekRow),
                weekRaw = weekRaw,
                arrivalAt = parseIsoInstant(next["arrivalAt"].string),
                maxChargeW = v["maxChargeW"].number,
                chargePlan = ChargePlan.from(v["plan"]),
                planError = v["planError"].string,
                activeOverride = (v["override"] as? JsonObject)?.let {
                    Override(it["kind"].string == "stop", it["powerW"].number, parseIsoInstant(it["until"].string))
                },
                overrideLimits = limits(v["overrideLimits"]),
                lastCommandError = v["lastCommandError"].string,
            )
        }

        private fun weekRow(index: Int, row: JsonElement): WeekRow? {
            val day = row["day"].number?.toInt()?.takeIf { it in 1..7 } ?: return null
            return WeekRow(
                raw = row as JsonObject,
                index = index,
                day = day,
                departure = row["departure"].string.orEmpty(),
                minSocPct = row["minSocPct"].number,
                tripSocPct = row["tripSocPct"].number,
                homeFrom = row["homeFrom"].string.orEmpty(),
                homeFromPrevDay = row["homeFromPrevDay"].bool == true,
            )
        }

        private fun limits(v: JsonElement?): OverrideLimits? {
            val low = v["minPowerW"].number ?: return null
            val high = v["maxPowerW"].number ?: return null
            return if (low > 0 && high >= low) OverrideLimits(low, high) else null
        }
    }
}

/** Körper für `POST /api/ev`. Die Box übernimmt nur die Felder, die im Körper stehen. */
object EVEdit {
    fun optimize(on: Boolean): JsonObject = jsonOf("optimizeEv" to on)
    fun onlyWhenPlugged(on: Boolean): JsonObject = jsonOf("onlyWhenPlugged" to on)
    fun departurePlanning(on: Boolean): JsonObject = departure("enabled" to on)

    /** Allgemeiner Mindest-Ladestand in % (10 … 100). */
    fun minSoc(pct: Double): JsonObject? =
        if (pct in 10.0..100.0) departure("targetMode" to "percent", "targetValue" to rounded(pct)) else null

    /** Ladestand „wenn günstig“ (10 … 100), null schaltet ihn aus. */
    fun maxSoc(pct: Double?): JsonObject? = when {
        pct == null -> departure("maxSocPct" to null)
        pct in 10.0..100.0 -> departure("maxSocPct" to rounded(pct))
        else -> null
    }

    /**
     * Einmal-Ziel „y % bis x Uhr“. Die Box verlangt mehr Vorlauf. Hier wird nur grob geprüft
     * (Zukunft, 0 … 100 %).
     */
    fun once(at: Instant, minSocPct: Double, now: Instant): JsonObject? =
        if (at > now && minSocPct in 0.0..100.0) {
            departure("once" to isoSeconds(at), "onceMinSocPct" to rounded(minSocPct))
        } else {
            null
        }

    fun clearOnce(): JsonObject = departure("once" to "", "onceMinSocPct" to null)

    private fun departure(vararg fields: Pair<String, Any?>): JsonObject = jsonOf("departure" to jsonOf(*fields))

    /**
     * Mehrere Änderungen in einem Körper (eine Anfrage, eine Bestätigung). Die oberste Ebene und
     * `departure` werden zusammengelegt, spätere Werte gewinnen.
     */
    fun merge(bodies: List<JsonObject>): JsonObject {
        val top = LinkedHashMap<String, JsonElement>()
        val departure = LinkedHashMap<String, JsonElement>()
        for (body in bodies) {
            top += body - "departure"
            (body["departure"] as? JsonObject)?.let { departure += it }
        }
        if (departure.isNotEmpty()) top["departure"] = JsonObject(departure)
        return JsonObject(top)
    }

    // ── Wochenplan ──────────────────────────────────────────────────────────

    /** Höchstzahl der Abfahrten in der Woche (ev-departure.js MAX_WEEKLY_DEPARTURES). */
    const val MAX_WEEKLY_DEPARTURES = 14

    /** Eingaben einer Abfahrt im Wochenplan. */
    data class WeekDraft(
        /** 1 = Montag … 7 = Sonntag. Zählt beim Anlegen, eine bestehende Zeile behält ihren Tag. */
        val day: Int,
        val departure: String,
        /** Eigenes Mindestziel für diese Abfahrt; null = das allgemeine. */
        val minSocPct: Double? = null,
        /** Verbrauch der Fahrt in % des Akkus; null = keine Angabe. */
        val tripSocPct: Double? = null,
        /** „Zuhause ab“ („HH:MM“) oder leer. */
        val homeFrom: String = "",
        /** null = nach der Uhrzeit wie auf der Box (nicht vor der Abfahrt → Vortag). */
        val homeFromPrevDay: Boolean? = null,
    )

    /** `row` ist die Zeile, wie die Seite sie beim Öffnen des Editors zeigte. */
    sealed interface WeekChange {
        data class Add(val draft: WeekDraft) : WeekChange
        data class Update(val row: EVState.WeekRow, val draft: WeekDraft) : WeekChange

        /** Abfahrt löschen. Die letzte eines Tages hinterlässt den Tag ohne Abfahrt. */
        data class Remove(val row: EVState.WeekRow) : WeekChange
    }

    enum class WeekProblem {
        BAD_DAY, BAD_TIME, HOME_NOT_BEFORE_DEPARTURE, BAD_PERCENT, TOO_MANY,

        /** Die Zeile steht auf der Box inzwischen anders oder fehlt, oder der Plan war nicht lesbar. */
        UNKNOWN_ROW;

        val message: String
            get() = when (this) {
                BAD_DAY -> tr("Bitte einen Wochentag wählen.")
                BAD_TIME -> tr("Bitte die Uhrzeiten vollständig angeben.")
                HOME_NOT_BEFORE_DEPARTURE -> tr("„Zuhause ab“ muss vor der Abfahrt liegen – oder am Vortag.")
                BAD_PERCENT -> tr("Der Ladestand muss zwischen 0 und 100 % liegen.")
                TOO_MANY -> tr("Mehr als %@ Abfahrten in der Woche gehen nicht.", MAX_WEEKLY_DEPARTURES)
                UNKNOWN_ROW -> tr(
                    "Der Wochenplan hat sich inzwischen geändert. Bitte noch einmal ansehen und dann speichern.",
                )
            }
    }

    /** Wie die Box (defaultHomeFromPrevDay): „Zuhause ab“ nicht vor der Abfahrt → am Vortag. */
    fun defaultHomeFromPrevDay(homeFrom: String, departure: String): Boolean {
        val home = ScheduleEdit.minuteOfDay(homeFrom) ?: return false
        val leave = ScheduleEdit.minuteOfDay(departure) ?: return true
        return home >= leave
    }

    /**
     * Körper für `POST /api/ev` mit dem ganzen Wochenplan und genau einer Änderung. `fresh` ist
     * der eben von der Box gelesene Stand. Alle anderen Zeilen gehen unverändert zurück, auch
     * solche, die die App nicht versteht. In der geänderten Zeile bleiben unveränderte Zahlen
     * und unbekannte Felder stehen. Steht die Zeile inzwischen anders auf der Box, geht nichts
     * hinaus. Geprüft wird wie auf der Box (ev-departure.js parseWeeklyDepartures), sie prüft
     * trotzdem selbst.
     */
    fun weekPlan(fresh: EVState, change: WeekChange): EditResult<WeekProblem> {
        // Ohne den Plan der Box würde das Speichern alles überschreiben, was dort steht.
        val plan = fresh.weekRaw?.toMutableList() ?: return EditResult.Refused(WeekProblem.UNKNOWN_ROW)
        val departures = fresh.week.count { it.hasDeparture }
        fun find(row: EVState.WeekRow): EVState.WeekRow? =
            fresh.week.firstOrNull { it.index == row.index && sameJson(it.raw, row.raw) }

        when (change) {
            is WeekChange.Add -> {
                val draft = change.draft
                if (departures >= MAX_WEEKLY_DEPARTURES) return EditResult.Refused(WeekProblem.TOO_MANY)
                problem(draft, draft.day)?.let { return EditResult.Refused(it) }
                val row = filled(draft, draft.day, old = null)
                // Die leere Zeile des Tages ersetzen, sonst anhängen. Die Box ordnet nach Tag und Uhrzeit.
                val empty = fresh.week.firstOrNull { it.day == draft.day && !it.hasDeparture }
                if (empty != null) plan[empty.index] = row else plan += row
            }
            is WeekChange.Update -> {
                val old = find(change.row) ?: return EditResult.Refused(WeekProblem.UNKNOWN_ROW)
                if (!old.hasDeparture && departures >= MAX_WEEKLY_DEPARTURES) {
                    return EditResult.Refused(WeekProblem.TOO_MANY)
                }
                problem(change.draft, old.day)?.let { return EditResult.Refused(it) }
                plan[old.index] = filled(change.draft, old.day, old)
            }
            is WeekChange.Remove -> {
                val old = find(change.row) ?: return EditResult.Refused(WeekProblem.UNKNOWN_ROW)
                if (fresh.week.any { it.day == old.day && it.index != old.index }) {
                    plan.removeAt(old.index)
                } else {
                    plan[old.index] = emptyDeparture(old.day)
                }
            }
        }
        return EditResult.Send(departure("weeklyDepartures" to plan))
    }

    /** Ein Tag ohne Abfahrt. */
    internal fun emptyDeparture(day: Int): JsonObject = jsonOf(
        "day" to day, "departure" to "", "homeFrom" to "", "homeFromPrevDay" to false,
        "minSocPct" to null, "tripSocPct" to null,
    )

    private fun problem(draft: WeekDraft, day: Int): WeekProblem? {
        fun percentOk(v: Double?) = v == null || v in 0.0..100.0
        if (day !in 1..7) return WeekProblem.BAD_DAY
        val leave = ScheduleEdit.minuteOfDay(draft.departure) ?: return WeekProblem.BAD_TIME
        if (draft.homeFrom.isNotBlank()) {
            val home = ScheduleEdit.minuteOfDay(draft.homeFrom) ?: return WeekProblem.BAD_TIME
            if (!homeOnPrevDay(draft) && home >= leave) return WeekProblem.HOME_NOT_BEFORE_DEPARTURE
        }
        return if (percentOk(draft.minSocPct) && percentOk(draft.tripSocPct)) null else WeekProblem.BAD_PERCENT
    }

    private fun homeOnPrevDay(draft: WeekDraft): Boolean = draft.homeFrom.isNotBlank() &&
        (draft.homeFromPrevDay ?: defaultHomeFromPrevDay(draft.homeFrom, draft.departure))

    /** Der geprüfte Entwurf als Zeile. `old` trägt, was die Box sonst noch hält. */
    private fun filled(draft: WeekDraft, day: Int, old: EVState.WeekRow?): JsonObject {
        var row = (old?.raw ?: JsonObject(emptyMap())).changed(
            "day" to json(day),
            "departure" to json(ScheduleEdit.normalizeTime(draft.departure)),
            "homeFrom" to json(ScheduleEdit.normalizeTime(draft.homeFrom).orEmpty()),
            "homeFromPrevDay" to json(homeOnPrevDay(draft)),
        )
        // Nur wirklich geänderte Zahlen schreiben: Ein krummer Wert der Box wird nicht nebenbei gerundet.
        if (old == null || draft.minSocPct != old.minSocPct) {
            row = row.changed("minSocPct" to json(draft.minSocPct?.let(::rounded)))
        }
        if (old == null || draft.tripSocPct != old.tripSocPct) {
            row = row.changed("tripSocPct" to json(draft.tripSocPct?.let(::rounded)))
        }
        return row
    }

    // ── Sofort laden ────────────────────────────────────────────────────────

    private const val MAX_OVERRIDE_MIN = 48 * 60

    /**
     * Körper für `POST /api/ev/override`: jetzt mit `powerW` laden, egal was EOS plant.
     * `durationMin` null = bis zum Abstecken oder Beenden, sonst wie auf der Box höchstens 48 h.
     * Die Box begrenzt die Leistung selbst auf das, was die Wallbox kann.
     */
    fun chargeNow(powerW: Double, durationMin: Int?): JsonObject? =
        if (powerW > 0 && powerW <= 100_000) {
            overrideBody(durationMin, "kind" to "charge", "powerW" to rounded(powerW))
        } else {
            null
        }

    /** „Laden stoppen“: Die Wallbox lädt nicht, egal was EOS plant. */
    fun stopCharging(durationMin: Int?): JsonObject? = overrideBody(durationMin, "kind" to "stop")

    private fun overrideBody(durationMin: Int?, vararg fields: Pair<String, Any?>): JsonObject? = when (durationMin) {
        null -> jsonOf(*fields)
        in 1..MAX_OVERRIDE_MIN -> jsonOf(*fields, "durationMin" to durationMin)
        else -> null
    }
}

/**
 * Was die Box auf „Sofort laden“, „Laden stoppen“ und „Beenden“ antwortet (eos-evcc-bridge.js
 * setOverride/clearOverride). HTTP 200 mit `ok` heißt nur: gespeichert. Ob der Befehl an die
 * Wallbox ging, steht in `result` bzw. `error`.
 *
 * Keine Antwort belegt, dass das Auto lädt: Der Befehl geht auch ohne angestecktes Auto hinaus.
 * Auch die Leistung ist nicht belegt. `override.powerW` und `result.sent.chargePowerW` sind die
 * gewünschte, bei einer Teilgrenze fließt weniger. Beides zeigt erst `EVState.vehicle`.
 */
sealed interface OverrideOutcome {
    enum class Action { CHARGE, STOP, END }

    /** Beendet, oder die Wallbox hat genau diesen Befehl angenommen. */
    data class Done(val action: Action) : OverrideOutcome

    /**
     * Gespeichert, aber die Box lässt die Wallbox noch nicht laden. `limitW` ist die
     * Leistungsgrenze (§14a oder Netzanschluss), null bei einem anderen Grund.
     */
    data class ChargingHeld(val limitW: Double?) : OverrideOutcome

    /** Es ging kein Befehl an die Wallbox. `reason` kommt von der Box. Beenden hat trotzdem geklappt. */
    data class Skipped(val action: Action, val reason: String?) : OverrideOutcome

    /** Die Box hat die Vorgabe sofort wieder beendet, z. B. weil das Auto abgesteckt wurde. */
    data class EndedAtOnce(val action: Action) : OverrideOutcome

    /** Gespeichert. Die Antwort belegt aber nicht, dass der Befehl an die Wallbox ging. */
    data class Unconfirmed(val action: Action) : OverrideOutcome

    /** Gespeichert, aber im Not-Halt steuert die Box die Wallbox gerade nicht. */
    data class SavedButPaused(val action: Action) : OverrideOutcome

    /** Gespeichert, aber ohne Pro-Lizenz steuert DVhub die Wallbox nicht. */
    data class SavedButNoPro(val action: Action) : OverrideOutcome

    /** Gespeichert bzw. beendet, aber die Wallbox hat den Befehl nicht angenommen. */
    data class ChargerError(val action: Action, val error: String?) : OverrideOutcome

    /** Beenden abgelehnt: Im Not-Halt bleibt „Laden stoppen“ stehen. */
    data object KeptByEmergencyStop : OverrideOutcome
    data class Failed(val outcome: WriteOutcome) : OverrideOutcome

    /** Beendet, oder die Wallbox hat den Befehl angenommen. Eine Ladung belegt das nicht. */
    val ok: Boolean get() = this is Done || (this is Skipped && action == Action.END)

    val message: String
        get() = when (this) {
            is Done -> when (action) {
                Action.CHARGE -> tr("Die Wallbox hat den Ladebefehl angenommen.")
                Action.STOP -> tr("Laden ist gestoppt.")
                Action.END -> tr("Beendet. Es gilt wieder der Plan von EOS.")
            }
            is ChargingHeld ->
                if (limitW == null) {
                    tr("Gespeichert – aber DVhub lässt die Wallbox gerade nicht laden.")
                } else {
                    tr(
                        "Gespeichert – aber wegen der Leistungsgrenze von %@ kW lädt die Wallbox noch nicht.",
                        kilowatts(limitW),
                    )
                }
            is Skipped ->
                if (action == Action.END) {
                    tr("Beendet. DVhub steuert die Wallbox gerade nicht (%@).", reason ?: tr("unbekannt"))
                } else {
                    tr("Gespeichert, aber nicht an die Wallbox gesendet: %@.", reason ?: tr("unbekannt"))
                }
            is EndedAtOnce ->
                tr("Nicht aktiv: DVhub hat die Vorgabe gleich wieder beendet, zum Beispiel weil das Auto abgesteckt ist.")
            is Unconfirmed -> tr("Gespeichert – aber DVhub bestätigt nicht, dass der Befehl an die Wallbox ging.")
            is SavedButPaused ->
                if (action == Action.END) {
                    tr("Beendet – der Not-Halt ist aktiv, DVhub steuert die Wallbox erst nach dem Aufheben wieder.")
                } else {
                    tr("Gespeichert – aber der Not-Halt ist aktiv. Es wirkt erst nach dem Aufheben.")
                }
            is SavedButNoPro -> tr("Gespeichert – aber ohne Pro-Lizenz steuert DVhub die Wallbox nicht.")
            is ChargerError ->
                if (action == Action.END) {
                    tr("Beendet, aber die Wallbox meldet: %@.", error ?: tr("unbekannt"))
                } else {
                    tr("Gespeichert, aber die Wallbox meldet: %@.", error ?: tr("keine Antwort"))
                }
            KeptByEmergencyStop ->
                tr("Der Not-Halt ist aktiv – „Laden stoppen“ bleibt bis zum Aufheben bestehen.")
            is Failed -> outcome.message
        }

    companion object {
        /** `canControl` wie bei `WriteOutcome.from`. */
        fun from(response: LinkResponse, action: Action, canControl: Boolean): OverrideOutcome {
            val error = response.body["error"].string
            if (action == Action.END && error == "emergency_stop_active") return KeptByEmergencyStop
            val outcome = WriteOutcome.from(response, canControl)
            if (!outcome.ok) return Failed(outcome)
            val result = response.body["result"]
            val skipped = result["skipped"].takeIf { it.present && it.bool != false }
            return when {
                skipped.string == "paused" -> SavedButPaused(action)
                skipped.string == "pro required" -> SavedButNoPro(action)
                // Beim Beenden nennt die Box einen Fehler der Wallbox oben in `error`.
                action == Action.END && !error.isNullOrEmpty() -> ChargerError(action, error)
                // Dann gehört `result` schon zum normalen Takt danach, nicht mehr zu dieser Vorgabe.
                action != Action.END && response.body["override"].isNull -> EndedAtOnce(action)
                skipped != null -> Skipped(action, skipped.string)
                result["ok"].bool == false -> ChargerError(action, result["error"].string)
                action == Action.END || wasSent(result, action) -> Done(action)
                // Die Box hat die Wallbox gestoppt, statt zu laden. Ohne Grenze (einphasig nicht
                // möglich) ist `gridCapW` null.
                action == Action.CHARGE && result["override"].bool == true && result["gridCapW"] != null ->
                    ChargingHeld(result["gridCapW"].number)
                else -> Unconfirmed(action)
            }
        }

        /** Ohne `override` stammt der Befehl aus dem Plan von EOS. */
        private fun wasSent(result: JsonElement?, action: Action): Boolean {
            val command = if (action == Action.CHARGE) "charge" else "stop"
            return result["ok"].bool == true && result["override"].bool == true &&
                result["sent"]["action"].string == command
        }

        private fun kilowatts(watts: Double): String =
            NumberFormat.getNumberInstance().apply { maximumFractionDigits = 1 }.format(rounded(watts / 100) / 10)
    }
}
