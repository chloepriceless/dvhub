// PlantExtras.kt: was Überblick und Plan über den Live-Stand hinaus zeigen (EOS-Plan, E-Auto,
// Energie und Verlauf von heute). Geholt wird nur, solange eine dieser Seiten offen ist.

package capital.bikinibottom.dvhub.core

import capital.bikinibottom.dvhub.link.LinkException
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.link.userMessage
import capital.bikinibottom.dvhub.plant.DayCourse
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.EnergyDay
import capital.bikinibottom.dvhub.plant.EnergySlot
import capital.bikinibottom.dvhub.plant.EosPlan
import capital.bikinibottom.dvhub.plant.EosPlanAnswer
import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryFigures
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.ImportOutlook
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.SeriesPoint
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId

data class PlantExtras(
    val eosPlan: EosPlanAnswer? = null,
    /** Letzter Abruf misslungen; `eosPlan` ist dann der letzte bekannte Stand. */
    val eosPlanError: String? = null,
    internal val eosPlanAt: Instant? = null,
    val ev: EVState? = null,
    internal val evAt: Instant? = null,
    /** Letzter Abruf auf der Seite des Autos misslungen. */
    val evError: String? = null,
    /** Deutscher Börsentag, zu dem `pvKwh` und `loadKwh` gehören. */
    internal val energyDay: String? = null,
    private val energyPvKwh: Double? = null,
    private val energyLoadKwh: Double? = null,
    private val energySlots: List<EnergySlot> = emptyList(),
    /** Letzter Abruf misslungen oder nicht freigegeben. */
    val energyError: String? = null,
    internal val energyAt: Instant? = null,
    /** Verlauf von `courseDay` in 5-Minuten-Mitteln. */
    private val course: List<SeriesPoint> = emptyList(),
    internal val courseDay: LocalDate? = null,
    internal val courseAt: Instant? = null,
    /** Prognose des eigenen Bezugspreises; null: Diese Anlage liefert keine. */
    val importOutlook: ImportOutlook? = null,
    internal val importOutlookAt: Instant? = null,
) {
    /** Vor der ersten Antwort ist offen, ob ein Plan führt: noch keinen Grund und keine Schritte nennen. */
    val planAnswered: Boolean get() = eosPlan != null || eosPlanError != null
    val plan: EosPlan? get() = (eosPlan as? EosPlanAnswer.Plan)?.plan

    /** Erzeugt und verbraucht heute, dieselben Zahlen wie in der Historie. */
    fun pvKwh(now: Instant): Double? = energyPvKwh.takeIf { energyDay == MarketTime.key(now) }
    fun loadKwh(now: Instant): Double? = energyLoadKwh.takeIf { energyDay == MarketTime.key(now) }

    /** Energie je Viertelstunde des laufenden Börsentags. */
    fun energySlots(now: Instant): List<EnergySlot> = if (energyLoaded(now)) energySlots else emptyList()
    fun energyLoaded(now: Instant): Boolean = energyDay == MarketTime.key(now)

    /** Werte einer Reihe von heute. Nach Mitternacht nie die von gestern. */
    fun course(key: String, today: LocalDate): List<SeriesPoint> =
        if (courseDay == today) course.filter { it.key == key } else emptyList()

    /** Reihe des Hausverbrauchs; ältere Stände schreiben nur die alte. */
    fun loadKey(today: LocalDate): String =
        if (course(DayCourse.LOAD, today).isEmpty()) DayCourse.LOAD_OLD else DayCourse.LOAD

    /** Stand des E-Autos für die Übersichten: nach fünf Minuten ohne Antwort keiner mehr, auch ohne Verbindung. */
    fun ev(now: Instant): EVState? = ev.takeIf { evAt != null && !evAt.plusSeconds(300).isBefore(now) }

    internal fun withEvOf(other: PlantExtras) = copy(ev = other.ev, evAt = other.evAt, evError = other.evError)

    internal fun withEnergyOf(other: PlantExtras) = copy(
        energyDay = other.energyDay, energyPvKwh = other.energyPvKwh, energyLoadKwh = other.energyLoadKwh,
        energySlots = other.energySlots, energyError = other.energyError, energyAt = other.energyAt,
    )

    internal fun withOutlookOf(other: PlantExtras) =
        copy(importOutlook = other.importOutlook, importOutlookAt = other.importOutlookAt)

    /** Holt nacheinander, was älter ist als sein Höchstalter. Misslingt etwas, bleibt der letzte Stand. */
    internal suspend fun refreshed(controller: SystemController, now: Instant, zone: ZoneId, force: Boolean): PlantExtras {
        var next = this
        if (due(eosPlanAt, 60, now, force)) {
            next = try {
                val answer = EosPlanAnswer.from(controller.get("/api/eos/plan?rows=192"))
                next.copy(eosPlan = answer, eosPlanError = null, eosPlanAt = now)
            } catch (e: LinkException) {
                next.copy(eosPlanError = userMessage(e))
            }
        }
        if (due(evAt, 50, now, force)) {
            val ev = quietly { controller.get(EV_PATH) }?.let(::evOf)
            if (ev != null) next = next.copy(ev = ev, evAt = now, evError = null)
            // Ohne Antwort bleibt der letzte Stand nur kurz stehen.
            else if (evAt != null && evAt.plusSeconds(300) < now) next = next.copy(ev = null)
        }
        val today = now.atZone(zone).toLocalDate()
        if (courseDay != today || due(courseAt, 600, now, force)) {
            val points = quietly { loadCourse(controller, today, zone) }
            if (points != null) next = next.copy(course = points, courseDay = today, courseAt = now)
        }
        return next
    }

    /** Prognose des Bezugspreises für den Markt. Die Energie dazu holt `withEnergy`. */
    internal suspend fun refreshedForMarket(controller: SystemController, now: Instant, force: Boolean): PlantExtras {
        if (!due(importOutlookAt, 290, now, force)) return this
        // Eine kurze Störung lässt die letzte Prognose stehen. Ältere Versionen antworten mit 403: Dann gibt es keine.
        val answer = quietly { controller.get("/api/price/outlook") }?.takeIf { it.status == 200 || it.status == 403 }
            ?: return this
        return copy(importOutlook = ImportOutlook.from(answer), importOutlookAt = now)
    }

    /** Energie des laufenden Börsentags. Werte desselben Tages bleiben bei einem Fehler stehen, die eines alten nicht. */
    internal suspend fun withEnergy(controller: SystemController, now: Instant, force: Boolean): PlantExtras {
        val day = MarketTime.key(now)
        if (energyDay == day && energyError == null && !due(energyAt, 240, now, force)) return this
        return when (val answer = controller.history(HistoryPeriod.DAY, day, MarketTime.zone)) {
            is HistoryAnswer.Ok -> {
                val f = HistoryFigures(answer.summary)
                val from = MarketTime.startOfDay(now)
                copy(
                    energyDay = day, energyPvKwh = f.pvKwh, energyLoadKwh = f.loadKwh, energyAt = now, energyError = null,
                    energySlots = EnergyDay.slots(answer.summary, from, MarketTime.dayEnd(from), now),
                )
            }
            HistoryAnswer.ProRequired -> copy(energyError = tr("Die Energiemengen des Tages gibt diese Anlage nicht frei."))
            is HistoryAnswer.Failed -> copy(energyError = answer.message)
        }
    }

    private suspend fun loadCourse(controller: SystemController, day: LocalDate, zone: ZoneId): List<SeriesPoint>? {
        val start = day.atStartOfDay(zone).toInstant()
        val end = day.plusDays(1).atStartOfDay(zone).toInstant()
        val fine = DayCourse.points(controller.get(DayCourse.path(start, end, 300))) ?: return null
        return fine.ifEmpty { DayCourse.points(controller.get(DayCourse.path(start, end, 900))) }
    }

    private fun due(at: Instant?, seconds: Long, now: Instant, force: Boolean) =
        force || at == null || at.plusSeconds(seconds) <= now

    private suspend fun <T> quietly(request: suspend () -> T): T? = try {
        request()
    } catch (_: LinkException) {
        null
    }
}
