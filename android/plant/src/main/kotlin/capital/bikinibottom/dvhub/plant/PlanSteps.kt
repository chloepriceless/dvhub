// PlanSteps.kt: was die Anlage als Nächstes tut, als Liste von Schritten. Der Statussatz nennt
// daraus den nächsten, die Seite „Plan“ zeigt alle. Wie PlanSteps.swift.

package capital.bikinibottom.dvhub.plant

import capital.bikinibottom.dvhub.link.array
import capital.bikinibottom.dvhub.link.bool
import capital.bikinibottom.dvhub.link.get
import capital.bikinibottom.dvhub.link.string
import capital.bikinibottom.dvhub.link.tr
import kotlinx.serialization.json.JsonElement
import java.time.Instant
import java.time.LocalTime
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.temporal.ChronoUnit
import java.util.Locale

data class PlanStep(
    val start: Instant,
    val end: Instant,
    /** Was geschieht: „Akku aus dem Netz laden“. */
    val text: String,
    /** Wer es vorgibt; null: Die Box nennt gerade eine Quelle, die diese App nicht kennt. */
    val origin: SetpointOrigin?,
    /** Mittlerer Preis im Plan über den Schritt; null, wenn er für einen Teil fehlt. */
    val averageCt: Double? = null,
    /** Mindestens ein Preis davon ist geschätzt. */
    val priceEstimated: Boolean = false,
    /** Geplanter Ladestand am Ende des Schritts. */
    val socPct: Double? = null,
    /** Dafür schreibt DVhub keine Vorgabe: Die Anlage regelt selbst. */
    internal val needsNoSetpoint: Boolean = false,
) {
    fun isNow(now: Instant): Boolean = start <= now && now < end

    /** Endet ein Schritt um Mitternacht, gehört das Ende noch zum alten Tag. */
    private val lastMoment: Instant get() = maxOf(start, end.minusSeconds(1))

    /** Tag unter der Uhrzeit: „jetzt“, „heute“, „morgen“, „heute bis morgen“, sonst Wochentage. */
    fun dayText(now: Instant, zone: ZoneId): String {
        val from = if (isNow(now)) tr("jetzt") else dayName(start, now, zone, short = true)
        val sameDay = (if (isNow(now)) now else start).localDate(zone) == lastMoment.localDate(zone)
        return if (sameDay) from else tr("%@ bis %@", from, dayName(lastMoment, now, zone, short = true))
    }

    /** Für die Sprachausgabe: „heute 19:00 bis morgen 11:30“, laufend „jetzt, bis morgen 11:30“. */
    fun spokenTime(now: Instant, zone: ZoneId): String {
        val until = PlantSentence.clock(end, zone)
        val lastDay = dayName(lastMoment, now, zone)
        if (isNow(now)) {
            return if (now.localDate(zone) == lastMoment.localDate(zone)) tr("jetzt, bis %@", until)
            else tr("jetzt, bis %@ %@", lastDay, until)
        }
        val from = dayName(start, now, zone)
        val at = PlantSentence.clock(start, zone)
        return if (start.localDate(zone) == lastMoment.localDate(zone)) tr("%@ %@ bis %@", from, at, until)
        else tr("%@ %@ bis %@ %@", from, at, lastDay, until)
    }

    companion object {
        internal fun dayName(at: Instant, now: Instant, zone: ZoneId, short: Boolean = false): String =
            when (ChronoUnit.DAYS.between(now.localDate(zone), at.localDate(zone))) {
                0L -> tr("heute")
                1L -> tr("morgen")
                else -> DateTimeFormatter.ofPattern(if (short) "EE" else "EEEE", Locale.GERMANY)
                    .format(at.atZone(zone)).removeSuffix(".")
            }
    }
}

object PlanSteps {
    /** Regeln wiederholen sich täglich: Weiter als einen Tag im Voraus stünde alles doppelt da. */
    internal const val HORIZON_SECONDS = 24 * 3600.0

    /**
     * Laufende und kommende Schritte. Der EOS-Plan zählt nur, wenn er wirklich im Zeitplan steht,
     * sonst ist er bloß eine Vorschau. Gibt er nichts mehr vor, gelten die Regeln der Automatik.
     * Regeln von Hand gehen immer vor.
     */
    fun list(schedule: JsonElement?, plan: EosPlan?, now: Instant, zone: ZoneId): List<PlanStep> =
        reconcile(planned(schedule, plan, now, zone), schedule, now)

    private fun planned(schedule: JsonElement?, plan: EosPlan?, now: Instant, zone: ZoneId): List<PlanStep> {
        val raw = schedule["rules"].array.orEmpty()
        val (automatic, manual) = ScheduleEdit.rules(schedule)
            .filter { it.enabled && it.target == ScheduleEdit.GRID_SETPOINT }
            .partition { it.isAutomation }
            .let { (a, m) -> a.flatMap { claims(it, now, zone) } to m.flatMap { claims(it, now, zone) } }
        val fromPlan = if (steersByPlan(raw)) plan?.rows.orEmpty().filter { it.end > now }.map(::Claim) else emptyList()
        // Ändert der Plan nichts mehr, reicht er für „als Nächstes“ nicht: dann die Regeln.
        val planGoesOn = merge(fromPlan, now).any { it.start > now }
        return merge(manual + if (planGoesOn || automatic.isEmpty()) fromPlan else automatic, now)
    }

    /** Wer die Anlage jetzt führt, für den Statussatz. Läuft ein Schritt, ist es genau dessen Grund. */
    internal fun currentOrigin(schedule: JsonElement?, plan: EosPlan?, now: Instant, zone: ZoneId): SetpointOrigin? {
        // Ohne Meldung der Box bleibt der Grund offen: Der Plan allein beweist nicht, dass er ausgeführt wird.
        val active = active(schedule) ?: return null
        val step = list(schedule, plan, now, zone).firstOrNull()
        return if (step != null && step.isNow(now)) step.origin
        else SetpointOrigin.from(active.source, schedule["rules"].array.orEmpty())
    }

    private class Active(val source: String, val value: Double?, val at: Instant?)

    private fun active(schedule: JsonElement?): Active? {
        val a = schedule["active"]["gridSetpointW"]
        val source = a["source"].string?.takeIf { it.isNotEmpty() } ?: return null
        return Active(source, a["value"].number, PriceSeries.timestampMs(a["at"])?.let(Instant::ofEpochMilli))
    }

    /**
     * Der laufende Schritt nach dem, was die Box wirklich vorgibt (`schedule.active`). Weicht sie
     * ab, etwa durch eine Vorgabe von Hand oder eine gesperrte Regel, steht das da und nicht der Plan.
     */
    private fun reconcile(steps: List<PlanStep>, schedule: JsonElement?, now: Instant): List<PlanStep> {
        val active = active(schedule) ?: return steps
        val step = steps.firstOrNull()?.takeIf { it.isNow(now) } ?: return steps
        // Noch vom Schritt davor: Die Box hat seit dem Wechsel nichts Neues gemeldet.
        if (active.at != null && active.at < step.start) return steps
        val origin = SetpointOrigin.from(active.source, schedule["rules"].array.orEmpty())
        // „Eigenverbrauch“ aus dem Plan ist keine Regel, die Box meldet dann die Grundeinstellung.
        if (origin == step.origin || (origin == SetpointOrigin.STANDARD && step.needsNoSetpoint)) return steps
        // Preis und Ladestand gehören zum Plan, der gerade nicht ausgeführt wird.
        val real = PlanStep(step.start, step.end, active.value?.let(PlantSentence::setpointText) ?: step.text, origin)
        return listOf(real) + steps.drop(1)
    }

    fun steersByPlan(rules: List<JsonElement>): Boolean =
        rules.any { it["enabled"].bool != false && SetpointOrigin.ofRule(it) == SetpointOrigin.EOS }

    /** Wer in einer Zeitspanne eine Vorgabe macht. */
    private class Claim(
        val start: Instant,
        val end: Instant,
        /** null: Die Vorgabe ist unbekannt. Sie belegt die Zeit, ist aber kein Schritt. */
        val text: String?,
        val origin: SetpointOrigin,
        val row: EosPlan.Row? = null,
    ) {
        constructor(r: EosPlan.Row) : this(r.start, r.end, PlantSentence.planText(r), SetpointOrigin.EOS, r)
    }

    private val selfRegulating = setOf("hold", "charge", "pv_export", "pv_charge_export")

    /**
     * Je Zeitpunkt gilt genau eine Vorgabe, wie in der Box (schedule-eval.js,
     * effectiveTargetValue): die erste passende der Liste, Regeln von Hand stehen vorn. Gleiche
     * Vorgaben ohne Lücke dazwischen sind ein Schritt.
     */
    private fun merge(claims: List<Claim>, now: Instant): List<PlanStep> {
        val edges = claims.flatMap { listOf(it.start, it.end) }.distinct().sorted()
        val groups = ArrayList<ArrayList<Claim>>()
        for ((a, b) in edges.zipWithNext()) {
            val claim = claims.firstOrNull { it.start <= a && b <= it.end } ?: continue
            if (claim.text == null) continue
            val part = Claim(a, b, claim.text, claim.origin, claim.row)
            val last = groups.lastOrNull()?.last()
            if (last != null && last.end == a && last.text == part.text && last.origin == part.origin) groups.last() += part
            else groups += arrayListOf(part)
        }
        return groups.filter { it.last().end > now }.map { group ->
            val prices = group.mapNotNull { p -> p.row?.priceCt?.let { it to secondsBetween(p.start, p.end) } }
            val seconds = prices.sumOf { it.second }
            PlanStep(
                start = group.first().start,
                end = group.last().end,
                text = group.first().text.orEmpty(),
                origin = group.first().origin,
                averageCt = if (prices.size == group.size && seconds > 0) prices.sumOf { it.first * it.second } / seconds else null,
                priceEstimated = group.any { it.row?.priceEstimated == true },
                socPct = group.last().row?.socPct,
                needsNoSetpoint = group.first().row?.action in selfRegulating,
            )
        }
    }

    private fun claims(r: ScheduleRule, now: Instant, zone: ZoneId): List<Claim> {
        val text = r.value?.let(PlantSentence::setpointText) ?: return emptyList()
        return spans(r, now, zone)
            .filter { (start, end) -> end > now && secondsBetween(now, start) <= HORIZON_SECONDS }
            .map { (start, end) -> Claim(start, end, text, SetpointOrigin.ofRule(r.raw)) }
    }

    /**
     * Wann eine Regel gilt: täglich zu ihrer Uhrzeit (gestern über Mitternacht, heute, morgen).
     * Regeln der Automatik mit festem Zeitpunkt nur in dieser Viertelstunde (schedule-eval.js, ruleSlotOpen).
     */
    private fun spans(r: ScheduleRule, now: Instant, zone: ZoneId): List<Pair<Instant, Instant>> {
        val a = ScheduleEdit.minuteOfDay(r.start) ?: return emptyList()
        val b = ScheduleEdit.minuteOfDay(r.end) ?: return emptyList()
        // Mit Ende = Beginn gilt eine Regel in der Box nie.
        if (a == b) return emptyList()
        val minutes = if (b > a) b - a else b - a + 24 * 60
        val slotStart = if (r.isAutomation) PriceSeries.timestampMs(r.raw["slotTs"])?.let(Instant::ofEpochMilli) else null
        val slotEnd = slotStart?.let { PriceSeries.timestampMs(r.raw["slotEndTs"])?.let(Instant::ofEpochMilli) ?: it.plusSeconds(900) }
        return listOf(-1L, 0L, 1L).mapNotNull { offset ->
            // Uhrzeit, nicht Minuten ab Mitternacht: An Tagen mit Zeitumstellung ist das nicht dasselbe.
            val start = now.localDate(zone).plusDays(offset).atTime(LocalTime.of(a / 60, a % 60)).atZone(zone).toInstant()
            val end = start.plusSeconds(minutes * 60L)
            if (slotStart == null || slotEnd == null) return@mapNotNull start to end
            (maxOf(start, slotStart) to minOf(end, slotEnd)).takeIf { it.first < it.second }
        }
    }
}
