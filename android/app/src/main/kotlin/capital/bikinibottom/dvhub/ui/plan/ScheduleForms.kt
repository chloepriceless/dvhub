// ScheduleForms.kt: Entwürfe und Texte des Zeitplans, ohne Oberfläche.

package capital.bikinibottom.dvhub.ui.plan

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.decodeJsonOrNull
import capital.bikinibottom.dvhub.link.double
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.jsonOf
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.ScheduleEdit
import capital.bikinibottom.dvhub.plant.ScheduleRule
import capital.bikinibottom.dvhub.plant.SetpointOrigin
import capital.bikinibottom.dvhub.shared.Format
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import java.io.Serializable
import kotlin.math.abs

fun targetName(target: String?): String = when (target) {
    ScheduleEdit.GRID_SETPOINT -> tr("Netz-Sollwert")
    ScheduleEdit.CHARGE_CURRENT -> tr("Ladestrom")
    "minSocPct" -> tr("Mindest-Ladestand")
    "maxDischargeW" -> tr("Max. Entladeleistung")
    "feedExcessDcPv" -> tr("DC-Überschuss einspeisen")
    else -> tr("Vorgabe")
}

fun targetValue(target: String?, v: Double?): String = when {
    v == null -> Format.NONE
    target == ScheduleEdit.GRID_SETPOINT -> Format.signedPower(v)
    target == "maxDischargeW" -> if (v < 0) tr("unbegrenzt") else Format.power(v)
    target == "minSocPct" -> Format.percent(v)
    target == ScheduleEdit.CHARGE_CURRENT -> "${Format.number(v, 0)} A"
    else -> Format.number(v, 0)
}

/** Woher eine Vorgabe kommt; eine unbekannte Kennung wird nicht roh gezeigt. */
fun originName(source: String?, rules: List<JsonElement> = emptyList()): String? =
    if (source.isNullOrEmpty()) null else SetpointOrigin.from(source, rules)?.title ?: tr("Steuerung")

fun ruleSummary(r: ScheduleRule): String = listOfNotNull(
    "${targetName(r.target)} ${targetValue(r.target, r.value)}",
    r.stopSocPct?.let { tr("solange Akku über %@", Format.percent(it)) },
    originName(r.source),
).joinToString(" · ")

/** Zahl fürs Eingabefeld, unverändert: Gerundet gälte sie schon beim Öffnen als geändert. */
fun plain(v: Double): String = if (v == Math.rint(v) && abs(v) < 1e12) v.toLong().toString() else v.toString().replace('.', ',')

/** Nur Ziffern und Komma: Ein Tausenderpunkt („5.000“) darf nie als Dezimalpunkt gelten. */
fun typedNumber(text: String): String = text.filter { it.isDigit() || it == ',' }

fun parseNumber(text: String): Double? = text.replace(',', '.').toDoubleOrNull()?.takeIf { it.isFinite() && it >= 0 }

/** DVhub schreibt Einspeisung negativ, Bezug positiv. */
private fun signed(feedIn: Boolean, amount: Double) = if (feedIn && amount > 0) -amount else amount

/** Eine Regel im Editor. Ohne `original` ist sie neu. */
data class RuleForm(
    /** Die Regel, wie sie beim Öffnen war: Grundlage der Konfliktprüfung. */
    private val original: String? = null,
    /** Zeile, unter der der Editor steht. */
    val rowId: String? = null,
    val target: String = ScheduleEdit.GRID_SETPOINT,
    val start: String = "12:00",
    val end: String = "14:00",
    val feedIn: Boolean = true,
    val amount: String = "",
    val stopOn: Boolean = false,
    val stopSoc: Double = 20.0,
    val enabled: Boolean = true,
) : Serializable {
    val isNew: Boolean get() = original == null
    val isGrid: Boolean get() = target == ScheduleEdit.GRID_SETPOINT

    /** Watt und Ampere sind nicht dasselbe: Bei einer anderen Art fängt der Betrag neu an. */
    fun withTarget(next: String): RuleForm = if (next == target) this else copy(target = next, amount = "")

    /** Ohne brauchbare Zahl zählt die Richtung. */
    private val signedAmount: Double get() = signed(feedIn, parseNumber(amount) ?: 1.0)
    val offersStop: Boolean get() = isGrid && ScheduleEdit.offersStop(signedAmount, stopOn)
    val warnsStop: Boolean get() = isGrid && ScheduleEdit.stopNeedsWarning(signedAmount, stopOn)

    val draft: ScheduleEdit.Draft?
        get() = parseNumber(amount)?.let { n ->
            ScheduleEdit.Draft(
                target, start, end, if (isGrid) signed(feedIn, n) else n,
                stopSoc.takeIf { offersStop && stopOn }, enabled,
            )
        }

    val problem: ScheduleEdit.Problem?
        get() = draft.let {
            if (it != null) ScheduleEdit.validate(it)
            else ScheduleEdit.Problem.ValueOutOfRange(if (isGrid) ScheduleEdit.MAX_GRID_SETPOINT_W else ScheduleEdit.MAX_CHARGE_CURRENT_A)
        }

    private val rule: ScheduleRule?
        get() = original?.let(::decodeJsonOrNull)?.let { ScheduleEdit.rules(jsonOf("rules" to listOf(it))).firstOrNull() }

    fun change(): ScheduleEdit.Change? = draft?.let { d ->
        if (isNew) ScheduleEdit.Change.Add(d) else rule?.let { ScheduleEdit.Change.Update(it, d) }
    }

    fun removal(): ScheduleEdit.Change? = rule?.let(ScheduleEdit.Change::Remove)

    /** „12:00–14:00 · Netz-Sollwert …“, wie die Anlage die Regel hält. */
    val title: String get() = rule?.let { "${it.start}–${it.end} · ${ruleSummary(it)}" }.orEmpty()

    companion object {
        fun of(rule: ScheduleRule) = RuleForm(
            original = rule.raw.toString(),
            rowId = rule.id,
            target = rule.target,
            start = ScheduleEdit.normalizeTime(rule.start) ?: "00:00",
            end = ScheduleEdit.normalizeTime(rule.end) ?: "00:00",
            feedIn = (rule.value ?: 0.0) < 0,
            amount = plain(abs(rule.value ?: 0.0)),
            stopOn = rule.stopSocPct != null,
            stopSoc = rule.stopSocPct ?: 20.0,
            enabled = rule.enabled,
        )
    }
}

/** Grundwerte: gelten, wenn keine Regel greift. */
data class DefaultsForm(val feedIn: Boolean, val grid: String, val charge: String, val dcFeed: Boolean) : Serializable {
    /** Nur geänderte Felder; null: nichts geändert oder Eingabe unbrauchbar. */
    fun body(config: JsonElement?): JsonObject? {
        val fields = ArrayList<Pair<String, Any?>>()
        val g = parseNumber(grid)?.takeIf { it <= ScheduleEdit.MAX_GRID_SETPOINT_W } ?: return null
        if (signed(feedIn, g) != config["defaultGridSetpointW"].double) fields += "defaultGridSetpointW" to signed(feedIn, g)
        val old = config["defaultChargeCurrentA"].double
        if (charge.isNotEmpty() || old != null) {
            val a = parseNumber(charge)?.takeIf { it <= ScheduleEdit.MAX_CHARGE_CURRENT_A } ?: return null
            if (a != old) fields += "defaultChargeCurrentA" to a
        }
        config["defaultFeedExcessDcPv"].double?.let { if ((it == 1.0) != dcFeed) fields += "defaultFeedExcessDcPv" to if (dcFeed) 1 else 0 }
        return if (fields.isEmpty()) null else jsonOf(*fields.toTypedArray())
    }

    companion object {
        fun of(config: JsonElement?): DefaultsForm {
            val g = config["defaultGridSetpointW"].double
            return DefaultsForm(
                (g ?: 0.0) < 0, g?.let { plain(abs(it)) }.orEmpty(), config["defaultChargeCurrentA"].double?.let(::plain).orEmpty(),
                config["defaultFeedExcessDcPv"].double == 1.0,
            )
        }
    }
}

data class AutomationForm(val on: Boolean, val from: String, val to: String, val reserve: Double, val maxW: String) : Serializable {
    /** Nur geänderte Felder; null: nichts geändert oder Eingabe unbrauchbar. */
    fun body(config: JsonElement?): JsonObject? {
        val fields = ArrayList<Pair<String, Any?>>()
        if (on != (config["enabled"].bool == true)) fields += "enabled" to on
        for ((key, time) in listOf("searchWindowStart" to from, "searchWindowEnd" to to)) {
            val old = config[key].string ?: continue
            if (time != ScheduleEdit.normalizeTime(old)) fields += key to time
        }
        config["minSocPct"].double?.let { if (it != reserve) fields += "minSocPct" to reserve }
        val old = config["maxDischargeW"].double
        // Gibt „Meine Anlage“ die Leistung vor, gibt es hier nichts zu ändern.
        if (old != null && config["maxDischargeFromPlant"].bool != true) {
            val n = parseNumber(maxW)?.takeIf { it <= ScheduleEdit.MAX_GRID_SETPOINT_W } ?: return null
            // Das Vorzeichen der Anlage bleibt, geändert wird der Betrag.
            if (n != abs(old)) fields += "maxDischargeW" to if (old < 0) -n else n
        }
        return if (fields.isEmpty()) null else jsonOf(*fields.toTypedArray())
    }

    companion object {
        fun of(config: JsonElement?) = AutomationForm(
            config["enabled"].bool == true,
            ScheduleEdit.normalizeTime(config["searchWindowStart"].string.orEmpty()) ?: "14:00",
            ScheduleEdit.normalizeTime(config["searchWindowEnd"].string.orEmpty()) ?: "09:00",
            config["minSocPct"].double ?: 20.0,
            config["maxDischargeW"].double?.let { plain(abs(it)) }.orEmpty(),
        )
    }
}
