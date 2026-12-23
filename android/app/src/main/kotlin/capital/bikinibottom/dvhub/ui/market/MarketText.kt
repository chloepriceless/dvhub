// MarketText.kt: Wörter und Zahlen der Marktansicht (wie MarketStyle in MarketView.swift).
// Uhrzeiten und Tage immer in deutscher Zeit, der Zeit der Börse.

package capital.bikinibottom.dvhub.ui.market

import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.EnergyDay
import capital.bikinibottom.dvhub.plant.EnergyParty
import capital.bikinibottom.dvhub.plant.EnergySlot
import capital.bikinibottom.dvhub.plant.MarketDay
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.PriceBandZone
import capital.bikinibottom.dvhub.plant.TariffPoint
import capital.bikinibottom.dvhub.shared.Format
import java.time.Duration
import java.time.Instant
import java.time.format.DateTimeFormatter

object MarketText {
    private fun date(pattern: String, at: Instant) =
        DateTimeFormatter.ofPattern(pattern, Format.locale).format(at.atZone(MarketTime.zone))

    fun weekday(at: Instant, now: Instant): String = when (at.atZone(MarketTime.zone).toLocalDate()) {
        now.atZone(MarketTime.zone).toLocalDate() -> tr("Heute")
        now.atZone(MarketTime.zone).toLocalDate().plusDays(1) -> tr("Morgen")
        else -> date("EE", at).removeSuffix(".")
    }

    fun dayMonth(at: Instant): String = date("d.MM.", at)
    fun longDay(at: Instant): String = date("EEEE, d. MMMM", at)
    fun hour(at: Instant): String = Format.time(at, MarketTime.zone)
    fun range(from: Instant, to: Instant): String = "${hour(from)}–${hour(to)}"
    fun ct1(v: Double?): String = Format.number(v, 1)

    /** Lage in Worten: eine Darstellung, keine zweite Einstufung. */
    fun zone(z: PriceBandZone): String = when (z) {
        PriceBandZone.BELOW -> tr("unter dem üblichen Bereich")
        PriceBandZone.LOW -> tr("nahe günstig")
        PriceBandZone.MIDDLE -> tr("mittig")
        PriceBandZone.HIGH -> tr("nahe teuer")
        PriceBandZone.ABOVE -> tr("über dem üblichen Bereich")
    }

    /** „nahe günstig · 8 %“ (0 % = untere, 100 % = obere Schwelle). Außerhalb sagt der Text schon alles. */
    fun zoneDetail(d: MarketDay, short: Boolean = false): String? {
        val z = d.zone ?: return null
        return when (z) {
            PriceBandZone.BELOW -> if (short) tr("unter dem Üblichen") else zone(z)
            PriceBandZone.ABOVE -> if (short) tr("über dem Üblichen") else zone(z)
            else -> "${zone(z)} · ${Format.percent(d.position?.times(100))}"
        }
    }

    /** Herkunft und Einstufung: „Börse · günstig“, „Prognose · normal“. */
    fun classLine(d: MarketDay): String =
        listOfNotNull(if (d.isFixed) tr("Börse") else tr("Prognose"), d.priceClass?.title).joinToString(" · ")

    fun spokenDay(d: MarketDay): String = listOfNotNull(
        longDay(d.date),
        (if (d.isFixed) tr("Börsenpreis im Mittel %@", Format.ct(d.meanCt)) else tr("Prognose im Mittel %@", Format.ct(d.meanCt))),
        d.rangeCt?.let { tr("Spanne %@ bis %@", Format.ct(it.low), Format.ct(it.high)) },
        d.priceClass?.let { tr("Einstufung %@", it.title) },
        d.zone?.let(::zone),
    ).joinToString(", ")
}

/** Die fünf Energiereihen. Das Netz zählt doppelt: Bezug und Einspeisung. */
enum class EnergySeries {
    SOLAR, HOME, BATTERY, GRID_IMPORT, GRID_EXPORT;

    companion object {
        /** Das Netz als Quelle (über null) ist Bezug, als Ziel (darunter) Einspeisung. */
        fun of(party: EnergyParty, isSource: Boolean): EnergySeries = when (party) {
            EnergyParty.SOLAR -> SOLAR
            EnergyParty.HOME -> HOME
            EnergyParty.BATTERY -> BATTERY
            EnergyParty.GRID -> if (isSource) GRID_IMPORT else GRID_EXPORT
        }
    }
}

/** Ein Wert der Ablesung im gewählten Abschnitt. */
data class EnergyValue(val series: EnergySeries, val name: String, val kwh: Double?, val kw: Double?) {
    /** „1,2 kW · 0,30 kWh“. Ohne Messwert „–“, nicht 0. */
    val text: String
        get() = if (kwh == null || kw == null) Format.NONE
        else "${Format.number(kotlin.math.abs(kw))} kW · ${Format.number(kotlin.math.abs(kwh), 2)} kWh"
}

/** Werte des gewählten (sonst des laufenden) Abschnitts, für Auge und Sprachausgabe. */
class PriceEnergyReading(points: List<TariffPoint>, energy: List<EnergySlot>, private val at: Instant, private val now: Instant) {
    val price: TariffPoint? = points.firstOrNull { at in it }
    private val slot: EnergySlot? = energy.firstOrNull { at in it }
    private val isRunning get() = slot != null && now in slot

    val title: String
        get() {
            val base = when {
                price == null && slot == null -> return tr("Für diese Zeit gibt es keine Werte.")
                price == null -> MarketText.range(slot!!.start, slot.end)
                // Die Energie gilt immer je Viertelstunde, auch wenn der Preis eine Stunde lang gilt.
                slot != null && Duration.between(price.start, price.end) > Duration.between(slot.start, slot.end) ->
                    tr("Preis %@ · Energie %@", MarketText.range(price.start, price.end), MarketText.range(slot.start, slot.end))
                else -> MarketText.range(price.start, price.end)
            }
            return if (isRunning) tr("%@ · läuft noch", base) else base
        }

    val values: List<EnergyValue>
        get() {
            fun net(plus: Double?, minus: Double?) = if (plus == null || minus == null) null else plus - minus
            val battery = slot?.let { net(it.sinkKwh(EnergyParty.BATTERY), it.sourceKwh(EnergyParty.BATTERY)) }
            fun value(s: EnergySeries, name: String, kwh: Double?) = EnergyValue(s, name, kwh, kwh?.let { slot?.kw(it) })
            val charging = when {
                battery == null || battery == 0.0 -> tr("Akku")
                battery > 0 -> tr("Akku lädt")
                else -> tr("Akku entlädt")
            }
            return listOf(
                value(EnergySeries.SOLAR, tr("Solar"), slot?.sourceKwh(EnergyParty.SOLAR)),
                value(EnergySeries.HOME, tr("Haus"), slot?.sinkKwh(EnergyParty.HOME)),
                value(EnergySeries.BATTERY, charging, battery),
                // Zählerwerte je Richtung, nie gegeneinander verrechnet.
                value(EnergySeries.GRID_IMPORT, tr("Netzbezug"), slot?.sourceKwh(EnergyParty.GRID)),
                value(EnergySeries.GRID_EXPORT, tr("Einspeisung"), slot?.sinkKwh(EnergyParty.GRID)),
            )
        }

    fun spoken(hasEnergy: Boolean): String = (
        listOf(title) +
            listOfNotNull(price?.let { tr("Börse %@", Format.ct(it.exportCt)) }, price?.let { tr("Bezug %@", Format.ct(it.importCt)) }) +
            if (hasEnergy && slot != null) values.map { "${it.name} ${it.text}" } else emptyList()
        ).joinToString(", ")
}

/** Alle Anfänge, zwischen denen die Auswahl springt. */
fun slotStarts(points: List<TariffPoint>, energy: List<EnergySlot>): List<Instant> =
    (points.map { it.start } + energy.map { it.start }).distinct().sorted()

/** Antippen wählt einen Abschnitt, noch einmal auf denselben hebt die Auswahl auf. */
fun toggled(selection: Instant?, tapped: Instant, starts: List<Instant>): Instant? {
    fun start(at: Instant) = starts.lastOrNull { it <= at }
    return if (selection != null && start(selection) == start(tapped)) null else tapped
}

/** Energie gibt es nur für heute. Sie wird gemessen, nicht vorhergesagt. */
fun energyOf(day: MarketDay, slots: List<EnergySlot>, now: Instant): List<EnergySlot> =
    if (day.key == MarketTime.key(now) && EnergyDay.hasFlows(slots)) slots else emptyList()
