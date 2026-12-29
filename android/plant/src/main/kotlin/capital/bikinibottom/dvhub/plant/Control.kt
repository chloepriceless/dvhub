// Control.kt: Zeitplan-Regeln bedienen und Antworten der Box auf Schreibanfragen lesen.
// Wie Control.swift. Hier entstehen nur die Anfragen, gesendet und wiederholt wird nichts.
//
// Quellen (der Node-Code ist die Referenz):
//   GET/POST /api/schedule… → dvhub/routes-api.js, schedule-runtime.js
//   Freigaben              → dvhub/services/mobile-link/permissions.js

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.ControlOutcome
import capital.bikinibottom.dvhub.link.LinkResponse
import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.json
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.util.UUID
import kotlin.math.abs

/** Der fertige Körper einer Schreibanfrage oder der Grund, warum nichts hinausgeht. */
sealed interface EditResult<out P> {
    data class Send(val body: JsonObject) : EditResult<Nothing>
    data class Refused<P>(val problem: P) : EditResult<P>
}

// ── Zeitplan ────────────────────────────────────────────────────────────────

/** Eine Regel des Zeitplans, wie `/api/schedule` sie liefert. */
data class ScheduleRule(
    /** Die Regel, wie die Box sie hält. Unbekannte Felder bleiben beim Speichern erhalten. */
    val raw: JsonObject,
    val index: Int,
    val ruleId: String?,
    val enabled: Boolean,
    val target: String,
    val start: String,
    val end: String,
    val value: Double?,
    val stopSocPct: Double?,
    val source: String?,
    /** Vom Optimierer oder von der Börsenautomatik: Die Box verwaltet sie selbst. */
    val isAutomation: Boolean,
) {
    /** Eindeutig in der Liste, auch wenn Kennungen fehlen oder doppelt sind. */
    val id: String get() = "${ruleId.orEmpty()}#$index"

    /** In der App änderbar: Netz-Sollwert und Ladestrom, von Hand angelegt. */
    val isEditable: Boolean get() = !isAutomation && target in ScheduleEdit.EDITABLE_TARGETS

    /** Umschalten geht für jede Regel mit Kennung, wie in der Weboberfläche auch für Plan-Regeln. */
    val canToggle: Boolean get() = ruleId != null
}

object ScheduleEdit {
    const val GRID_SETPOINT = "gridSetpointW"
    const val CHARGE_CURRENT = "chargeCurrentA"
    val EDITABLE_TARGETS = listOf(GRID_SETPOINT, CHARGE_CURRENT)

    /** Grenzen wie auf der Box (server-utils.js controlWriteBoundsError). */
    const val MAX_GRID_SETPOINT_W = 100_000.0
    const val MAX_CHARGE_CURRENT_A = 1000.0

    /** Wie die Box: Quelle oder Vorsatz der Kennung (market-automation-builder.js, schedule-builder.js). */
    fun isAutomation(rule: JsonElement?): Boolean {
        val source = rule["source"].string
        val id = rule["id"].string.orEmpty()
        return source == "small_market_automation" || source == "forecast_optimizer" ||
            id.startsWith("sma-") || id.startsWith("opt-")
    }

    fun rules(schedule: JsonElement?): List<ScheduleRule> =
        schedule["rules"].array.orEmpty().mapIndexedNotNull { index, rule ->
            val target = rule["target"].string ?: return@mapIndexedNotNull null
            ScheduleRule(
                raw = rule as JsonObject,
                index = index,
                ruleId = rule["id"].string?.takeIf { it.isNotEmpty() },
                enabled = rule["enabled"].bool != false,
                target = target,
                start = rule["start"].string.orEmpty(),
                end = rule["end"].string.orEmpty(),
                value = rule["value"].number,
                stopSocPct = rule["stopSocPct"].number,
                source = rule["source"].string,
                isAutomation = isAutomation(rule),
            )
        }

    /** Eingaben einer Regel, bevor sie zur Box gehen. */
    data class Draft(
        val target: String,
        val start: String,
        val end: String,
        val value: Double,
        /** Nur beim Netz-Sollwert: Die Regel endet, sobald der Akku unter diesen Stand fällt. */
        val stopSocPct: Double? = null,
        val enabled: Boolean = true,
    )

    sealed interface Problem {
        data object BadTime : Problem
        data object SameTime : Problem
        data object BadTarget : Problem
        data class ValueOutOfRange(val max: Double) : Problem
        data object BadStopSoc : Problem

        /** Die Regel steht auf der Box inzwischen anders oder fehlt, oder der Zeitplan war nicht lesbar. */
        data object ChangedMeanwhile : Problem
        data object NotEditable : Problem

        val message: String
            get() = when (this) {
                BadTime -> tr("Bitte Beginn und Ende als Uhrzeit angeben.")
                SameTime -> tr("Beginn und Ende dürfen nicht gleich sein.")
                BadTarget -> tr("Diese Art von Regel lässt sich in der App nicht anlegen.")
                is ValueOutOfRange ->
                    tr("Der Wert liegt außerhalb des erlaubten Bereichs (höchstens %@).", max.toLong())
                BadStopSoc -> tr("Der Ladestand muss zwischen 0 und 100 % liegen.")
                ChangedMeanwhile ->
                    tr("Der Zeitplan hat sich inzwischen geändert. Bitte neu laden und noch einmal versuchen.")
                NotEditable ->
                    tr("Diese Regel verwaltet DVhub selbst. In der App lässt sie sich nur ein- und ausschalten.")
            }
    }

    private val clockTime = Regex("""([0-9]{1,2}):([0-9]{1,2})""")

    /** „7:5“ → „07:05“, alles andere null. Wie parseHHMM auf der Box (00:00 … 23:59). */
    fun normalizeTime(text: String): String? = minuteOfDay(text)?.let { "${twoDigits(it / 60)}:${twoDigits(it % 60)}" }

    /** Minuten seit Mitternacht aus „HH:MM“. */
    internal fun minuteOfDay(text: String?): Int? {
        val (hour, minute) = clockTime.matchEntire(text.orEmpty().trim())?.destructured ?: return null
        val h = hour.toInt()
        val m = minute.toInt()
        return if (h <= 23 && m <= 59) h * 60 + m else null
    }

    fun validate(draft: Draft): Problem? {
        if (draft.target !in EDITABLE_TARGETS) return Problem.BadTarget
        val start = minuteOfDay(draft.start) ?: return Problem.BadTime
        val end = minuteOfDay(draft.end) ?: return Problem.BadTime
        if (start == end) return Problem.SameTime
        val grid = draft.target == GRID_SETPOINT
        val max = if (grid) MAX_GRID_SETPOINT_W else MAX_CHARGE_CURRENT_A
        val allowed = if (grid) abs(draft.value) <= max else draft.value in 0.0..max
        if (!draft.value.isFinite() || !allowed) return Problem.ValueOutOfRange(max)
        val stop = draft.stopSocPct
        return if (stop != null && !(grid && stop in 0.0..100.0)) Problem.BadStopSoc else null
    }

    /**
     * Der Stopp-Stand ist auf der Box eine Untergrenze: Die Regel schaltet ab, sobald der Akku
     * UNTER ihn fällt (schedule-runtime.js). Sinnvoll ist er beim Einspeisen und bei 0 W (der
     * Akku deckt das Haus), dort bietet die App ihn an. Beim Beziehen nicht: Er würde das Laden
     * beenden, solange der Akku leer ist. Trägt eine Regel dort trotzdem einen (aus der
     * Weboberfläche oder aus einer umgestellten Einspeise-Regel), bleibt der Schalter sichtbar,
     * mit Warnung und abschaltbar. Gespeichert wird genau, was der Schalter zeigt.
     */
    fun offersStop(signedValue: Double, hasStop: Boolean): Boolean = signedValue <= 0 || hasStop

    /** Der Stopp-Stand passt nicht zur Richtung (Beziehen): warnen. */
    fun stopNeedsWarning(signedValue: Double, hasStop: Boolean): Boolean = signedValue > 0 && hasStop

    sealed interface Change {
        data class Add(val draft: Draft) : Change
        data class Update(val rule: ScheduleRule, val draft: Draft) : Change
        data class Remove(val rule: ScheduleRule) : Change
    }

    /**
     * Körper für `POST /api/schedule/rules`. Der Endpunkt ersetzt ALLE Regeln von Hand. Deshalb
     * kommt hier der frisch geladene Stand (`schedule`) herein, genau eine Regel ändert sich, und
     * alle anderen gehen unverändert zurück. Plan-Regeln behält die Box selbst. Steht die Regel
     * dort inzwischen anders oder fehlt die Regelliste, geht nichts hinaus.
     */
    fun payload(
        schedule: JsonElement?,
        change: Change,
        newId: () -> String = { "app-" + UUID.randomUUID().toString().take(8) },
    ): EditResult<Problem> {
        // Ohne Liste wüsste die App nicht, was auf der Box steht, und würde es überschreiben.
        val current = schedule["rules"].array ?: return EditResult.Refused(Problem.ChangedMeanwhile)
        val manual = current.filterNot(::isAutomation).map(::clean).toMutableList()
        fun find(rule: ScheduleRule): Int = clean(rule.raw).let { raw -> manual.indexOfFirst { sameJson(it, raw) } }

        when (change) {
            is Change.Add -> {
                validate(change.draft)?.let { return EditResult.Refused(it) }
                manual += applied(change.draft, jsonOf("id" to newId(), "source" to "manual"))
            }
            is Change.Update -> {
                if (!change.rule.isEditable) return EditResult.Refused(Problem.NotEditable)
                val i = find(change.rule)
                if (i < 0) return EditResult.Refused(Problem.ChangedMeanwhile)
                validate(change.draft)?.let { return EditResult.Refused(it) }
                manual[i] = applied(change.draft, manual[i] as JsonObject)
            }
            is Change.Remove -> {
                if (!change.rule.isEditable) return EditResult.Refused(Problem.NotEditable)
                val i = find(change.rule)
                if (i < 0) return EditResult.Refused(Problem.ChangedMeanwhile)
                manual.removeAt(i)
            }
        }
        return EditResult.Send(jsonOf("rules" to manual))
    }

    /** Laufzeit-Markierungen der Box (`_wasActive` …) gehen nicht zurück, auch die Weboberfläche schickt sie nicht. */
    private fun clean(rule: JsonElement): JsonElement =
        if (rule is JsonObject) JsonObject(rule.filterKeys { !it.startsWith("_") }) else rule

    private fun applied(draft: Draft, base: JsonObject): JsonObject {
        val rule = base.changed(
            "target" to json(draft.target),
            "start" to json(normalizeTime(draft.start)),
            "end" to json(normalizeTime(draft.end)),
            "value" to json(draft.value),
            "enabled" to json(draft.enabled),
        )
        return if (draft.stopSocPct != null) rule.changed("stopSocPct" to json(draft.stopSocPct))
        else JsonObject(rule - "stopSocPct")
    }
}

// ── Antwort auf eine Schreibanfrage ─────────────────────────────────────────

/** Was die Box auf eine Schreibanfrage geantwortet hat (Zeitplan, E-Auto), in Worten. */
sealed interface WriteOutcome {
    data object Done : WriteOutcome
    data object ProRequired : WriteOutcome

    /** Diesem Gerät fehlt die Freigabe „Steuern“. */
    data object NotAllowed : WriteOutcome

    /** Das Gerät darf steuern, aber diese DVhub-Version gibt den Befehl noch nicht frei. */
    data object UpdateRequired : WriteOutcome

    /** Abgewiesen ohne eindeutigen Grund. */
    data object Refused : WriteOutcome
    data object Busy : WriteOutcome
    data class Invalid(val error: String?) : WriteOutcome
    data class Failed(val status: Int, val error: String?) : WriteOutcome

    val ok: Boolean get() = this == Done

    val message: String
        get() = when (this) {
            Done -> tr("Gespeichert.")
            ProRequired -> tr("Dafür braucht DVhub eine Pro-Lizenz.")
            NotAllowed ->
                tr("Dieses Gerät darf das nicht. Die Freigabe „Steuern“ vergibst du in DVhub unter Einstellungen → Freigaben → „Handy-App“.")
            UpdateRequired -> tr("Diese DVhub-Version kennt den Befehl noch nicht. Bitte DVhub aktualisieren.")
            Refused -> ControlOutcome.REFUSED_TEXT
            Busy -> tr("Gerade zu viele Anfragen. Bitte gleich noch einmal.")
            is Invalid -> tr("Die Anlage nimmt die Eingabe nicht an: %@.", error ?: tr("unbekannt"))
            is Failed -> tr("Die Anlage meldet einen Fehler: %@.", error ?: "HTTP $status")
        }

    companion object {
        /** `canControl`: das gespeicherte Recht „Steuern“ dieses Geräts (`LinkCredentials.canControl`). */
        fun from(response: LinkResponse, canControl: Boolean): WriteOutcome {
            val status = response.status
            val error = response.body["error"].string
            return when {
                status in 200..299 -> if (response.body["ok"].bool == false) Failed(status, error) else Done
                status == 400 -> Invalid(error)
                status == 403 && error == "pro_required" -> ProRequired
                status == 403 && error == "control_not_allowed" -> NotAllowed
                // So lehnt permissions.js einen Pfad ab, den es nicht kennt (DELETE mit 405). Dass
                // DVhub zu alt ist, steht erst fest, wenn das Gerät steuern darf.
                status == 403 && error == "forbidden" || status == 405 && error == "method_not_allowed" ->
                    if (canControl) UpdateRequired else Refused
                status == 403 -> Refused
                status == 429 -> Busy
                else -> Failed(status, error)
            }
        }
    }
}
