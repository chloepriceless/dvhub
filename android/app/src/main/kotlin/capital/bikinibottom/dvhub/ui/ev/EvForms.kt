// EvForms.kt: Entwürfe und Texte der E-Auto-Seite, ohne Oberfläche.

package capital.bikinibottom.dvhub.ui.ev

import capital.bikinibottom.dvhub.link.decodeJsonOrNull
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.EVEdit
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.shared.Format
import kotlinx.serialization.json.JsonObject
import java.io.Serializable
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.TextStyle
import kotlin.math.roundToInt

private fun soc(pct: Double?) = (pct ?: 80.0).roundToInt()

/** „Morgen 07:00“, „Fr 07:00“, ab sechs Tagen mit Datum. `inSentence`: klein, mitten im Satz. */
fun evWhen(at: Instant, now: Instant, zone: ZoneId, inSentence: Boolean = false): String {
    val day = at.atZone(zone).toLocalDate()
    val today = now.atZone(zone).toLocalDate()
    val name = when {
        day == today -> if (inSentence) tr("heute") else tr("Heute")
        day == today.plusDays(1) -> if (inSentence) tr("morgen") else tr("Morgen")
        Duration.between(now, at).abs() < Duration.ofDays(6) ->
            day.dayOfWeek.getDisplayName(TextStyle.SHORT_STANDALONE, Format.locale).removeSuffix(".")
        else -> DateTimeFormatter.ofPattern("d.MM.", Format.locale).format(day)
    }
    return "$name ${Format.time(at, zone)}"
}

/** Planung, die erst „Speichern“ übernimmt. */
data class PlanningDraft(val departures: Boolean, val minSoc: Int, val maxOn: Boolean, val maxSoc: Int) : Serializable {
    /** „Höchstens bis“ zählt nur, wenn es an ist. */
    fun sameAs(other: PlanningDraft) = copy(maxSoc = if (maxOn) maxSoc else 0) == other.copy(maxSoc = if (other.maxOn) other.maxSoc else 0)

    val maxBelowMin: Boolean get() = maxOn && maxSoc < minSoc

    /** Nur was gegenüber `base` geändert ist; null: nichts. */
    fun body(base: PlanningDraft): JsonObject? {
        if (sameAs(base)) return null
        return EVEdit.merge(
            listOfNotNull(
                EVEdit.departurePlanning(departures).takeIf { departures != base.departures },
                EVEdit.minSoc(minSoc.toDouble()).takeIf { minSoc != base.minSoc },
                EVEdit.maxSoc(if (maxOn) maxSoc.toDouble() else null)
                    .takeIf { maxOn != base.maxOn || maxOn && maxSoc != base.maxSoc },
            ),
        )
    }

    /**
     * Die Anlage hat einen neuen Stand: Was man selbst geändert hat, bleibt stehen, alles andere
     * folgt der Anlage. Sonst nähme „Speichern“ eine Änderung von anderswo zurück.
     */
    fun rebased(old: PlanningDraft, new: PlanningDraft) = PlanningDraft(
        if (departures == old.departures) new.departures else departures,
        if (minSoc == old.minSoc) new.minSoc else minSoc,
        if (maxOn == old.maxOn) new.maxOn else maxOn,
        if (maxSoc == old.maxSoc) new.maxSoc else maxSoc,
    )

    companion object {
        fun of(ev: EVState) = PlanningDraft(ev.departureEnabled, soc(ev.defaultMinSocPct), ev.maxSocPct != null, soc(ev.maxSocPct))
    }
}

/** Eine Abfahrt des Wochenplans im Editor. Ohne `index` ist sie neu. */
data class WeekForm(
    val day: Int,
    val index: Int? = null,
    /** Die Zeile, wie sie beim Öffnen war: Grundlage der Konfliktprüfung. */
    private val original: String = "",
    val departure: String = "07:00",
    val ownTarget: Boolean = false,
    val minSoc: Double = 80.0,
    val tripOn: Boolean = false,
    val trip: Double = 20.0,
    val homeOn: Boolean = false,
    val home: String = "18:00",
    /** null: folgt wie auf der Anlage der Uhrzeit. */
    val homePrevDay: Boolean? = null,
) : Serializable {
    val draft: EVEdit.WeekDraft
        get() = EVEdit.WeekDraft(
            day, departure, minSoc.takeIf { ownTarget }, trip.takeIf { tripOn },
            if (homeOn) home else "", if (homeOn) homePrevDay else null,
        )

    val showsPrevDay: Boolean get() = homePrevDay ?: EVEdit.defaultHomeFromPrevDay(home, departure)

    /** Null, wenn die Zeile auf der Anlage inzwischen anders dasteht. */
    fun change(ev: EVState): EVEdit.WeekChange? =
        if (index == null) EVEdit.WeekChange.Add(draft) else row(ev)?.let { EVEdit.WeekChange.Update(it, draft) }

    fun removal(ev: EVState): EVEdit.WeekChange? = row(ev)?.let(EVEdit.WeekChange::Remove)

    private fun row(ev: EVState): EVState.WeekRow? =
        ev.week.firstOrNull { it.index == index && it.raw == decodeJsonOrNull(original) }

    companion object {
        fun new(day: Int, ev: EVState) = WeekForm(day, minSoc = soc(ev.defaultMinSocPct).toDouble())

        fun of(row: EVState.WeekRow, ev: EVState) = WeekForm(
            day = row.day,
            index = row.index,
            original = row.raw.toString(),
            departure = row.departure.ifEmpty { "07:00" },
            ownTarget = row.minSocPct != null,
            minSoc = row.minSocPct ?: soc(ev.defaultMinSocPct).toDouble(),
            tripOn = row.tripSocPct != null,
            trip = row.tripSocPct ?: 20.0,
            homeOn = row.homeFrom.isNotEmpty(),
            home = row.homeFrom.ifEmpty { "18:00" },
            homePrevDay = row.homeFromPrevDay.takeIf { row.homeFrom.isNotEmpty() },
        )
    }
}

/** „zuhause ab 18:00 am Vortag · Fahrt braucht 20 %“ */
fun weekRowDetail(row: EVState.WeekRow): String? = listOfNotNull(
    row.homeFrom.takeIf { it.isNotEmpty() }
        ?.let { if (row.homeFromPrevDay) tr("zuhause ab %@ am Vortag", it) else tr("zuhause ab %@", it) },
    row.tripSocPct?.takeIf { it > 0 }?.let { tr("Fahrt braucht %@", Format.percent(it)) },
).joinToString(" · ").ifEmpty { null }

/** Dauer in Minuten; 0: bis zum Abstecken. */
val chargeDurations: List<Pair<Int, String>>
    get() = listOf(
        0 to tr("bis zum Abstecken"), 30 to tr("30 Minuten"), 60 to tr("1 Stunde"),
        120 to tr("2 Stunden"), 240 to tr("4 Stunden"), 480 to tr("8 Stunden"),
    )
