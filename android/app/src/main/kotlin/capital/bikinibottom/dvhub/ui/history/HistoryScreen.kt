// HistoryScreen.kt: Historie für Tag, Woche, Monat und Jahr als kompakte Zahlenkarten, gerechnet
// wie die Weboberfläche (HistoryFigures). Antippen klappt die Einzelposten auf. Wie HistoryView.swift.

package capital.bikinibottom.dvhub.ui.history

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.selectable
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DatePicker
import androidx.compose.material3.DatePickerDialog
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SelectableDates
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberDatePickerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.Figure
import capital.bikinibottom.dvhub.plant.FigureChange
import capital.bikinibottom.dvhub.plant.HistoryAnswer
import capital.bikinibottom.dvhub.plant.HistoryComparison
import capital.bikinibottom.dvhub.plant.HistoryFigures
import capital.bikinibottom.dvhub.plant.HistoryPeriod
import capital.bikinibottom.dvhub.plant.HistoryRow
import capital.bikinibottom.dvhub.plant.HistorySummary
import capital.bikinibottom.dvhub.plant.Shares
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.dashboard.LegendText
import capital.bikinibottom.dvhub.ui.dashboard.dayDomain
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.BarChart
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.ChartBar
import capital.bikinibottom.dvhub.ui.design.ChartLine
import capital.bikinibottom.dvhub.ui.design.ChartPoint
import capital.bikinibottom.dvhub.ui.design.Chevron
import capital.bikinibottom.dvhub.ui.design.DayChartCard
import capital.bikinibottom.dvhub.ui.design.EqualGrid
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Hairline
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Pill
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.SegmentBar
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.figureColumns
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.rememberNow
import kotlinx.coroutines.delay
import java.time.Instant
import java.time.LocalDate
import java.time.ZoneId
import java.time.ZoneOffset

/** Auswahl der Historie. Sie bleibt beim Wechsel des Reiters und beim Drehen erhalten. */
@Stable
class HistorySelection(period: HistoryPeriod = HistoryPeriod.DAY, date: LocalDate? = null, metric: Metric = Metric.PV) {
    var period by mutableStateOf(period)

    /** null: heute. Ein festes Datum würde über Nacht veralten. */
    var date by mutableStateOf(date)
    var metric by mutableStateOf(metric)

    fun choose(day: LocalDate, today: LocalDate) {
        date = day.takeIf { it < today }
    }

    companion object {
        val Saver = listSaver<HistorySelection, String>(
            save = { listOf(it.period.name, it.date?.toString().orEmpty(), it.metric.name) },
            restore = { (period, date, metric) ->
                HistorySelection(
                    HistoryPeriod.valueOf(period), date.takeIf { it.isNotEmpty() }?.let(LocalDate::parse), Metric.valueOf(metric),
                )
            },
        )
    }
}

private class Loaded(val period: HistoryPeriod, val date: LocalDate, val answer: HistoryAnswer)

@Composable
fun HistoryScreen(
    controller: SystemController,
    state: PlantUiState,
    padding: PaddingValues,
    selection: HistorySelection,
    /** Zählt hoch, wenn neu geladen werden soll. */
    refresh: Int,
) {
    val now by rememberNow()
    val zone = ZoneId.systemDefault()
    val today = now.atZone(zone).toLocalDate()
    val period = selection.period
    val date = selection.date ?: today
    val loader = remember(controller, zone) { HistoryLoader { p, d -> controller.history(p, d.toString(), zone, repeat = true) } }
    var loaded by remember(controller) { mutableStateOf<Loaded?>(null) }
    var previous by remember(controller) { mutableStateOf<HistorySummary?>(null) }
    var loading by remember { mutableStateOf(false) }
    var expanded by rememberSaveable { mutableStateOf<String?>(null) }

    // Heute wächst weiter: der offene Tag lädt alle fünf Minuten neu. Während des Ladens nicht: Das
    // bräche das Warten auf die Anlage ab.
    val tick = if (period == HistoryPeriod.DAY && date == today) now.epochSecond / 300 else 0
    var round by remember { mutableLongStateOf(tick) }
    if (!loading) round = tick
    LaunchedEffect(controller, period, date, state.isOnline, refresh, round) {
        if (!state.isOnline) return@LaunchedEffect
        // Meldungen nicht über der neuen Rechnung stehen lassen, dann steht wieder der Ladekreis da.
        if (loaded?.answer !is HistoryAnswer.Ok) loaded = null
        loading = true
        try {
            val answer = loader.load(period, date)
            loaded = Loaded(period, date, answer)
        } finally {
            loading = false
        }
        // Voriger Zeitraum, erst wenn die Hauptzahlen stehen. Scheitert das, fehlt nur der Vergleich.
        val before = HistoryText.shift(period, HistoryText.first(period, date), -1)
        if (previous?.view == period && previous?.date == before.toString()) return@LaunchedEffect
        previous = null
        previous = (controller.history(period, before.toString(), zone, repeat = true) as? HistoryAnswer.Ok)?.summary
    }

    // Nur zeigen, was zum gewählten Zeitraum gehört, nie Werte eines anderen.
    val answer = loaded?.takeIf { it.period == period && it.date == date }?.answer
    AuroraPage(padding, spacing = 10.dp) { wide ->
        PeriodPicker(period) { selection.period = it }
        // Ohne Zahlen steht schon der große Kreis da.
        Navigator(period, date, today, loading && answer != null) { selection.choose(it, today) }
        when (answer) {
            is HistoryAnswer.Ok -> {
                val s = answer.summary
                if (s.kpis.isEmpty()) NoticeBanner(tr("Für diesen Zeitraum liegen keine Werte vor."))
                val comparison = previous?.let { HistoryComparison.make(s, it, now, zone) }
                val open = { id: String -> expanded = if (expanded == id) null else id }
                Figures(HistoryFigures(s), comparison, period, wide, expanded, open)
                if (period == HistoryPeriod.DAY) DayChart(s, date, zone)
                else {
                    PeriodChart(s, zone, selection)
                    s.tariff?.let { TariffCard(it) }
                    RowsTable(s, zone) { row ->
                        selection.period = if (period == HistoryPeriod.YEAR) HistoryPeriod.MONTH else HistoryPeriod.DAY
                        selection.choose(row, today)
                    }
                }
            }
            HistoryAnswer.ProRequired -> NoticeBanner(
                tr("Woche, Monat und Jahr gibt es mit DVhub Pro. Die Tagesansicht ist frei."),
                icon = Symbols.Lock, tint = Brand.colors.violet,
            )
            is HistoryAnswer.Failed -> NoticeBanner(answer.message)
            null -> if (state.isOnline) {
                Column(
                    Modifier.fillMaxWidth().padding(vertical = 80.dp, horizontal = 16.dp),
                    Arrangement.spacedBy(12.dp), Alignment.CenterHorizontally,
                ) {
                    CircularProgressIndicator()
                    key(period, date) { ComputingHint(period == HistoryPeriod.YEAR) }
                }
            } else {
                NoticeBanner(tr("Die Historie braucht eine Verbindung zur Anlage."), icon = Symbols.NoLink)
            }
        }
    }
}

/**
 * Unter dem Ladekreis, wenn die Anlage länger als ein paar Sekunden rechnet. Der Platz ist von Anfang
 * an belegt, damit nichts springt.
 */
@Composable
private fun ComputingHint(year: Boolean) {
    var visible by remember { mutableStateOf(false) }
    LaunchedEffect(Unit) {
        delay(4_000)
        visible = true
    }
    Column(
        Modifier.alpha(if (visible) 1f else 0f)
            .then(if (visible) Modifier.testTag("historyComputing") else Modifier.clearAndSetSemantics {}),
        Arrangement.spacedBy(4.dp), Alignment.CenterHorizontally,
    ) {
        val lines = listOfNotNull(
            tr("Die Anlage rechnet\u00A0…"), if (year) tr("Beim ersten Mal kann das ein paar Minuten dauern.") else null,
        )
        lines.forEach {
            Text(it, color = Brand.colors.text2, style = MaterialTheme.typography.bodySmall, textAlign = TextAlign.Center)
        }
    }
}

// ── Zeitraum ────────────────────────────────────────────────────────────────

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PeriodPicker(current: HistoryPeriod, choose: (HistoryPeriod) -> Unit) {
    val names = mapOf(
        HistoryPeriod.DAY to tr("Tag"), HistoryPeriod.WEEK to tr("Woche"),
        HistoryPeriod.MONTH to tr("Monat"), HistoryPeriod.YEAR to tr("Jahr"),
    )
    if (isLargeText()) {
        // Vier Knöpfe nebeneinander würden „Woche“ und „Monat“ abschneiden.
        EqualGrid(HistoryPeriod.entries, 2) { p, modifier ->
            FilterChip(
                p == current, { choose(p) }, { Text(names.getValue(p), Modifier.fillMaxWidth(), textAlign = TextAlign.Center) },
                modifier.testTag("period.${p.param}"),
            )
        }
        return
    }
    SingleChoiceSegmentedButtonRow(Modifier.fillMaxWidth()) {
        HistoryPeriod.entries.forEachIndexed { i, p ->
            SegmentedButton(
                p == current, { choose(p) }, SegmentedButtonDefaults.itemShape(i, HistoryPeriod.entries.size),
                Modifier.testTag("period.${p.param}"), icon = {},
            ) { Text(names.getValue(p), maxLines = 1, overflow = TextOverflow.Ellipsis) }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun Navigator(period: HistoryPeriod, date: LocalDate, today: LocalDate, loading: Boolean, choose: (LocalDate) -> Unit) {
    var picking by rememberSaveable { mutableStateOf(false) }
    val c = Brand.colors
    GlassCard(padding = 0.dp) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton({ choose(HistoryText.shift(period, date, -1)) }) {
                Icon(Symbols.Forward, tr("Zurück"), Modifier.rotate(180f), c.cyan)
            }
            Column(
                Modifier
                    .weight(1f)
                    .clickable(onClickLabel = tr("Datum wählen"), role = Role.Button) { picking = true }
                    .heightIn(min = 52.dp)
                    .padding(vertical = 4.dp)
                    .testTag("historyRange"),
                Arrangement.Center, Alignment.CenterHorizontally,
            ) {
                Text(
                    HistoryText.title(period, date, today), textAlign = TextAlign.Center,
                    style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
                )
                HistoryText.subtitle(period, date, today)?.let {
                    Text(it, color = c.text2, style = MaterialTheme.typography.bodySmall)
                }
            }
            if (loading) CircularProgressIndicator(Modifier.size(16.dp), strokeWidth = 2.dp)
            val last = HistoryText.isCurrent(period, date, today)
            IconButton({ choose(minOf(today, HistoryText.shift(period, date, 1))) }, enabled = !last) {
                Icon(Symbols.Forward, tr("Weiter"), tint = if (last) c.dim.copy(alpha = 0.5f) else c.cyan)
            }
        }
    }
    if (picking) {
        fun millis(d: LocalDate) = d.atStartOfDay(ZoneOffset.UTC).toInstant().toEpochMilli()
        val picker = rememberDatePickerState(
            initialSelectedDateMillis = millis(date),
            selectableDates = object : SelectableDates {
                override fun isSelectableDate(utcTimeMillis: Long) = utcTimeMillis <= millis(today)
                override fun isSelectableYear(year: Int) = year <= today.year
            },
        )
        DatePickerDialog(
            onDismissRequest = { picking = false },
            confirmButton = {
                TextButton({
                    picking = false
                    picker.selectedDateMillis?.let { choose(Instant.ofEpochMilli(it).atZone(ZoneOffset.UTC).toLocalDate()) }
                }) { Text(tr("Fertig")) }
            },
            dismissButton = { TextButton({ picking = false }) { Text(tr("Abbrechen")) } },
        ) { DatePicker(picker) }
    }
}

// ── Zahlenkarten ────────────────────────────────────────────────────────────

/** Ein Posten im aufgeklappten Teil. */
private class Item(val name: String, val value: String, val hint: String? = null)

private class FigureCard(
    val id: String,
    val title: String,
    val tint: Color,
    val value: String,
    val change: FigureChange?,
    val items: List<Item>,
    val valueColor: Color? = null,
    /** Zweite Größe derselben Karte, z. B. die Energie zum Betrag. */
    val note: String? = null,
)

@Composable
private fun Figures(
    f: HistoryFigures, c: HistoryComparison?, period: HistoryPeriod, wide: Boolean, expanded: String?, open: (String) -> Unit,
) {
    val columns = if (isLargeText()) 1 else if (wide) 3 else 2
    if (c != null) {
        Row(
            Modifier.testTag("historyComparison"), Arrangement.spacedBy(6.dp), Alignment.CenterVertically,
        ) {
            Icon(Symbols.Swap, null, Modifier.size(14.dp), Brand.colors.text2)
            Text(HistoryText.comparison(c.scope, period), color = Brand.colors.text2, style = MaterialTheme.typography.bodySmall)
        }
    }
    FigureGrid(moneyCards(f, c), columns, expanded, open)
    EnergyCard(f, c, expanded == ENERGY) { open(ENERGY) }
    FigureGrid(plantCards(f, c), if (columns == 3) 4 else columns, expanded, open)
    if (f.hasCurtailment) FigureGrid(listOf(curtailedCard(f, c)), 1, expanded, open)
    if (f.hasDirectMarketing) FigureGrid(listOf(marketingCard(f, c)), 1, expanded, open)
    f.fixedFeedInCt?.let { FigureGrid(listOf(fixedFeedInCard(f, c, it)), 1, expanded, open) }
}

/** Kosten stehen wie im Web mit Minus. */
private fun cost(eur: Double?): String = Format.signedEuro(eur?.let { -it })

@Composable
private fun moneyCards(f: HistoryFigures, c: HistoryComparison?): List<FigureCard> {
    val b = Brand.colors
    fun sign(v: Double?) = if (v == null) b.text else if (v >= 0) b.money else b.red
    fun change(figure: Figure) = c?.change(figure, Format::euro)
    val split = f.importSplit
    return listOf(
        FigureCard(
            "net", tr("Netto"), sign(f.netEur), Format.signedEuro(f.netEur), change(HistoryFigures::netEur),
            listOf(Item(tr("Einnahmen"), Format.signedEuro(f.revenueEur)), Item(tr("Netzbezug"), cost(f.importCostEur))),
            valueColor = sign(f.netEur),
        ),
        FigureCard(
            "gross", tr("Gesamtbilanz"), sign(f.grossReturnEur), Format.signedEuro(f.grossReturnEur),
            change(HistoryFigures::grossReturnEur),
            listOf(
                Item(tr("Netto"), Format.signedEuro(f.netEur)),
                Item(tr("Vermiedene Kosten"), Format.signedEuro(f.avoidedEur)),
                Item(tr("Gestehungskosten"), cost(f.generationCostEur)),
            ),
            valueColor = sign(f.grossReturnEur),
        ),
        FigureCard(
            "revenue", tr("Einnahmen"), b.money, Format.euro(f.revenueEur), change(HistoryFigures::revenueEur),
            listOf(
                Item(tr("Solar"), Format.euro(f.exportPvRevenueEur), Format.energy(f.exportFromPvKwh)),
                Item(tr("Akku"), Format.euro(f.exportBatteryRevenueEur), Format.energy(f.exportFromBatteryKwh)),
            ),
            note = Format.energy(f.exportKwh),
        ),
        FigureCard(
            "imports", tr("Netzbezug"), b.red, cost(f.importCostEur), change(HistoryFigures::importCostEur),
            listOf(
                Item(tr("Fürs Haus"), Format.energy(split?.homeKwh)),
                Item(tr("In den Akku"), Format.energy(split?.batteryKwh)),
                Item(tr("Übriger Bezug"), Format.energy(split?.restKwh)),
            ),
            note = Format.energy(f.importKwh),
        ),
        FigureCard(
            "avoided", tr("Vermiedene Kosten"), b.cyan, Format.signedEuro(f.avoidedEur), change(HistoryFigures::avoidedEur),
            listOf(
                Item(tr("Solar"), Format.euro(f.avoidedPvEur), Format.energy(f.loadFromPvKwh)),
                Item(tr("Akku"), Format.euro(f.avoidedBatteryEur), Format.energy(f.loadFromBatteryKwh)),
            ),
        ),
        FigureCard(
            "generation", tr("Gestehungskosten"), b.orange, cost(f.generationCostEur), change(HistoryFigures::generationCostEur),
            listOf(Item(tr("Solar"), cost(f.pvCostEur)), Item(tr("Akku"), cost(f.batteryCostEur))),
        ),
    )
}

@Composable
private fun plantCards(f: HistoryFigures, c: HistoryComparison?): List<FigureCard> {
    val b = Brand.colors
    val hours = { h: Double -> "${Format.number(h)}\u00A0h" }
    return listOf(
        FigureCard(
            "autarky", tr("Autarkie"), b.green, Format.percent(f.autarkyPct),
            c?.change(HistoryFigures::autarkyPct) { tr("%@ Punkte", Format.number(it, 0)) },
            listOf(Item(tr("Verbrauch"), Format.energy(f.loadKwh)), Item(tr("davon aus dem Netz"), Format.energy(f.loadFromGridKwh))),
        ),
        FigureCard(
            "loss", tr("Akku-Verlust"), b.battery, Format.energy(f.batteryLossKwh),
            c?.change(HistoryFigures::batteryLossKwh, Format::energy),
            listOf(
                Item(tr("Geladen"), Format.energy(f.batteryChargeKwh)),
                Item(tr("Entladen"), Format.energy(f.batteryDischargeKwh)),
                Item(
                    tr("Mehr im Akku als zu Beginn"), Format.energy(f.batteryStoredDeltaKwh),
                    tr("unbekannt, im Verlust noch enthalten").takeIf { f.batteryStoredDeltaKwh == null && f.batteryLossKwh != null },
                ),
                Item(tr("Wirkungsgrad"), Format.percent(f.batteryEfficiencyPct)),
            ),
        ),
        FigureCard(
            "cycles", tr("Zyklen"), b.battery, Format.number(f.cycles, 2), c?.change(HistoryFigures::cycles) { Format.number(it, 2) },
            listOf(Item(tr("Entladen"), Format.energy(f.batteryDischargeKwh))),
        ),
        FigureCard(
            "hours", tr("Volllaststunden"), b.pv, f.fullLoadHours?.let(hours) ?: Format.NONE,
            c?.change(HistoryFigures::fullLoadHours, hours), listOf(Item(tr("Erzeugt"), Format.energy(f.pvKwh))),
        ),
    )
}

@Composable
private fun curtailedCard(f: HistoryFigures, c: HistoryComparison?) = FigureCard(
    "curtailed", tr("Abgeregelt"), Brand.colors.orange, Format.energy(f.curtailedKwh),
    c?.change(HistoryFigures::curtailedKwh, Format::energy),
    listOfNotNull(
        Item(tr("Negative Preise"), Format.hours(f.negativeSlots?.let { it / 4 })),
        if (f.fixedFeedInCt == null) {
            Item(tr("Entgangener Börsenwert"), Format.euro(f.curtailedValueEur), tr("zum mittleren Börsenpreis"))
        } else {
            Item(tr("Entgangene Vergütung"), Format.euro(f.curtailedValueEur), tr("zum mittleren Einspeisesatz"))
        },
        f.curtailedPerHourKwh?.let { Item(tr("Je Stunde"), Format.energy(it)) },
        f.fullLoadQuarterHours?.let { Item(tr("Volllast-Viertelstunden"), Format.number(it, 0)) },
        f.extensionMonths?.let { Item(tr("Förderung verlängert um"), tr("%@ Monate", Format.number(it))) },
    ),
)

/** Statt der Karte „Direktvermarktung“, wenn im ganzen Zeitraum die feste Einspeisevergütung galt. */
@Composable
private fun fixedFeedInCard(f: HistoryFigures, c: HistoryComparison?, ct: Double) = FigureCard(
    "marketing", tr("Einspeisevergütung"), Brand.colors.violet, Format.euro(f.revenueEur),
    c?.change(HistoryFigures::revenueEur, Format::euro),
    listOf(
        Item(tr("Einspeisevergütung Solar"), Format.euro(f.exportPvRevenueEur)),
        Item(tr("Einspeisevergütung Akku"), Format.euro(f.exportBatteryRevenueEur)),
    ),
    note = Format.ctPerKwh(ct),
)

@Composable
private fun marketingCard(f: HistoryFigures, c: HistoryComparison?) = FigureCard(
    "marketing", tr("Direktvermarktung"), Brand.colors.violet, Format.euro(f.dvRevenueEur),
    c?.change(HistoryFigures::dvRevenueEur, Format::euro),
    listOfNotNull(
        Item(tr("Börsenerlös Solar"), Format.euro(f.exportPvRevenueEur)),
        Item(tr("Börsenerlös Akku"), Format.euro(f.exportBatteryRevenueEur)),
        Item(tr("Marktprämie"), Format.euro(f.marketPremiumEur), f.marketPremiumCt?.let(Format::ctPerKwh)),
        f.marketValueCt?.let { Item(tr("Marktwert"), Format.ctPerKwh(it)) },
        f.applicableValueCt?.let { Item(tr("Anzulegender Wert"), Format.ctPerKwh(it)) },
        f.fixedSurplusEur?.let { Item(tr("Feste Vergütung, Überschuss"), Format.euro(it)) },
        f.fixedFullEur?.let { Item(tr("Feste Vergütung, Volleinspeisung"), Format.euro(it)) },
        f.dvCostEur?.takeIf { kotlin.math.abs(it) > 0.004 }?.let { Item(tr("Kosten der Direktvermarktung"), Format.signedEuro(-it)) },
        (f.dvAdvantageEur ?: f.dvExcessEur)?.let { Item(tr("Vorteil gegenüber fester Vergütung"), Format.signedEuro(it)) },
    ),
    note = f.dvRevenueCt?.let(Format::ctPerKwh),
)

/** Karten in Zeilen; die Posten der aufgeklappten stehen in voller Breite unter ihrer Zeile. */
@Composable
private fun FigureGrid(cards: List<FigureCard>, columns: Int, expanded: String?, open: (String) -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        for (row in cards.chunked(columns)) {
            Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min), Arrangement.spacedBy(8.dp)) {
                for (card in row) FigureButton(card, card.id == expanded, Modifier.weight(1f).fillMaxHeight()) { open(card.id) }
                // Letzte Zeile nicht voll: gleiche Breite behalten.
                repeat(columns - row.size) { Box(Modifier.weight(1f)) }
            }
            row.firstOrNull { it.id == expanded }?.let { ItemsCard(it.id, it.title, it.tint, it.items) }
        }
    }
}

private fun Modifier.foldable(expanded: Boolean) = semantics(mergeDescendants = true) {
    stateDescription = if (expanded) tr("aufgeklappt") else tr("zugeklappt")
}

@Composable
private fun FoldMark(expanded: Boolean) =
    Icon(Symbols.Down, null, Modifier.size(12.dp).rotate(if (expanded) 180f else 0f), Brand.colors.dim)

@Composable
private fun FigureButton(card: FigureCard, expanded: Boolean, modifier: Modifier, onClick: () -> Unit) {
    val c = Brand.colors
    GlassCard(
        modifier.foldable(expanded).testTag("history.card.${card.id}"), tint = card.tint, padding = 10.dp,
        onClick = onClick, onClickLabel = tr("Einzelposten zeigen"),
    ) {
        Row(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, Alignment.CenterVertically) {
            Text(card.title, Modifier.weight(1f), c.text2, style = MaterialTheme.typography.bodySmall)
            FoldMark(expanded)
        }
        FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
            MetricValue(card.value, style = MaterialTheme.typography.titleLarge, color = card.valueColor ?: c.text)
            card.note?.let { Text(it, color = c.text2, style = MaterialTheme.typography.bodySmall.tabular) }
        }
        ChangeLine(card.change)
    }
}

/** Ohne Vergleich bleibt die Zeile leer stehen: Nichts springt, wenn er nachkommt. */
@Composable
private fun ChangeLine(change: FigureChange?, short: Boolean = false) {
    val style = MaterialTheme.typography.bodySmall.tabular
    if (change == null) Text(" ", Modifier.clearAndSetSemantics {}, style = style)
    else ChangeLabel(change, short)
}

/**
 * Unterschied zum vorigen Zeitraum: Pfeil und Menge, dazu Daumen hoch oder runter, wenn sich
 * sagen lässt, ob das gut ist. Der Text bleibt neutral, damit er immer genug Kontrast hat.
 */
@Composable
private fun ChangeLabel(change: FigureChange, short: Boolean) {
    val c = Brand.colors
    val tint = when (change.verdict) {
        FigureChange.Verdict.BETTER -> c.green
        FigureChange.Verdict.WORSE -> c.red
        FigureChange.Verdict.NONE -> c.text2
    }
    val arrow = when (change.direction) {
        FigureChange.Direction.UP -> Symbols.ArrowUp
        FigureChange.Direction.DOWN -> Symbols.ArrowDown
        FigureChange.Direction.SAME -> Symbols.Equal
    }
    Row(
        Modifier.clearAndSetSemantics { contentDescription = change.spoken },
        Arrangement.spacedBy(3.dp), Alignment.CenterVertically,
    ) {
        Icon(arrow, null, Modifier.size(12.dp), tint)
        Text(
            if (short) change.amount else change.text, color = c.text2, maxLines = 1, overflow = TextOverflow.Ellipsis,
            style = MaterialTheme.typography.bodySmall.tabular,
        )
        if (change.verdict != FigureChange.Verdict.NONE) {
            val good = change.verdict == FigureChange.Verdict.BETTER
            Icon(if (good) Symbols.ThumbUp else Symbols.ThumbDown, null, Modifier.size(13.dp), tint)
        }
    }
}

@Composable
private fun ItemsCard(id: String, title: String, tint: Color, items: List<Item>) {
    GlassCard(Modifier.testTag("history.items.$id"), tint = tint, padding = 12.dp) {
        Text(title, color = Brand.colors.text2, style = MaterialTheme.typography.bodySmall)
        Rows(items.map { { ValueRow(it.name, it.value, hint = it.hint) } })
    }
}

// ── Energiebilanz ───────────────────────────────────────────────────────────

private const val ENERGY = "energy"

private class Cell(val name: String, val tint: Color, val kwh: Double?, val change: FigureChange?)

@Composable
private fun EnergyCard(f: HistoryFigures, c: HistoryComparison?, expanded: Boolean, toggle: () -> Unit) {
    val b = Brand.colors
    fun cell(name: String, tint: Color, figure: Figure) = Cell(name, tint, figure.get(f), c?.change(figure, Format::energy))
    val cells = listOf(
        cell(tr("Erzeugt"), b.pv, HistoryFigures::pvKwh),
        cell(tr("Verbraucht"), b.home, HistoryFigures::loadKwh),
        cell(tr("Bezug"), b.red, HistoryFigures::importKwh),
        cell(tr("Eingespeist"), b.grid, HistoryFigures::exportKwh),
    )
    GlassCard(
        Modifier.foldable(expanded).testTag("history.card.energy"), tint = b.home, padding = 12.dp,
        onClick = toggle, onClickLabel = tr("Einzelposten zeigen"),
    ) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, Alignment.CenterVertically) {
                Text(tr("Energiebilanz"), color = b.text2, style = MaterialTheme.typography.bodySmall)
                FoldMark(expanded)
            }
            EqualGrid(cells, figureColumns()) { cell, modifier ->
                Column(modifier) {
                    LegendText(cell.name, cell.tint)
                    MetricValue(Format.energy(cell.kwh), style = MaterialTheme.typography.bodyMedium)
                    ChangeLine(cell.change, short = true)
                }
            }
            OriginBar(f)
        }
    }
    if (expanded) {
        ItemsCard(
            ENERGY, tr("Energiebilanz"), b.home,
            listOf(
                Item(tr("Verbrauch aus Solar"), Format.energy(f.loadFromPvKwh)),
                Item(tr("Verbrauch aus dem Akku"), Format.energy(f.loadFromBatteryKwh)),
                Item(tr("Verbrauch aus dem Netz"), Format.energy(f.loadFromGridKwh)),
                Item(tr("Eingespeist aus Solar"), Format.energy(f.exportFromPvKwh)),
                Item(tr("Eingespeist aus dem Akku"), Format.energy(f.exportFromBatteryKwh)),
                Item(tr("Gesamtverlust"), Format.energy(f.totalLossKwh)),
            ),
        )
    }
}

/** Woher der Verbrauch kam. Fehlt ein Anteil, fehlt der ganze Balken. */
@Composable
private fun OriginBar(f: HistoryFigures) {
    val c = Brand.colors
    val parts = listOf(f.loadFromPvKwh ?: return, f.loadFromBatteryKwh ?: return, f.loadFromGridKwh ?: return)
    val shares = Shares.percent(parts) ?: return
    // Netz in der Farbe von „Bezug“, nicht im Blau von „Eingespeist“.
    SegmentBar(shares.zip(listOf(c.pv, c.battery, c.red)))
    val names = listOf(tr("Solar"), tr("Akku"), tr("Netz"))
    Text(
        tr("Verbrauch aus %@", names.zip(shares) { name, share -> "$name ${Format.percent(share.toDouble())}" }.joinToString(" · ")),
        color = c.text2, style = MaterialTheme.typography.bodySmall.tabular,
    )
}

// ── Das eine Diagramm ───────────────────────────────────────────────────────

/** Viertelstunden-Energie (kWh) als mittlere Leistung (kW). */
@Composable
private fun DayChart(s: HistorySummary, date: LocalDate, zone: ZoneId) {
    val c = Brand.colors
    fun line(name: String, key: String, color: Color, area: Boolean = false) = ChartLine(
        name, color,
        listOf(s.rows.mapNotNull { r -> r.date?.let { at -> r.value(key)?.let { ChartPoint(at, it * 4) } } }), area,
    )
    DayChartCard(
        tr("Leistung"), "kW",
        listOf(
            line(tr("PV"), "pvKwh", c.pv, area = true), line(tr("Haus"), "loadKwh", c.home),
            line(tr("Bezug"), "importKwh", c.red), line(tr("Einspeisung"), "exportKwh", c.cyan),
        ),
        s.dayDomain ?: dayDomain(date, zone), zone, height = 130.dp,
    )
}

enum class Metric(private val key: String) {
    PV("pvKwh"), LOAD("loadKwh"), IMPORT("importKwh"), EXPORT("exportKwh"), NET("netEur");

    val title: String
        get() = when (this) {
            PV -> tr("PV")
            LOAD -> tr("Verbrauch")
            IMPORT -> tr("Bezug")
            EXPORT -> tr("Einspeisung")
            NET -> tr("Netto €")
        }

    /** „Netto“ wie auf der Karte: Einnahmen minus Netzbezug, ohne Gestehungskosten. */
    fun value(row: HistoryRow): Double? = if (this == NET) HistoryFigures(row.values).netEur else row.value(key)

    fun format(v: Double?): String = if (this == NET) Format.signedEuro(v) else Format.energy(v)

    val color: Color
        @Composable get() = Brand.colors.let {
            when (this) {
                PV -> it.pv
                LOAD -> it.home
                IMPORT -> it.red
                EXPORT -> it.cyan
                NET -> it.money
            }
        }
}

private fun HistoryRow.day(zone: ZoneId): LocalDate? = date?.atZone(zone)?.toLocalDate()

@Composable
private fun PeriodChart(s: HistorySummary, zone: ZoneId, selection: HistorySelection) {
    val metric = selection.metric
    val c = Brand.colors
    val tint = metric.color
    var chosen by remember(s, metric) { mutableStateOf<Int?>(null) }
    val known = s.rows.mapNotNull(metric::value)
    val sum = tr("Summe %@", metric.format(known.takeIf { it.isNotEmpty() }?.sum()))
    val title = if (s.view == HistoryPeriod.YEAR) tr("Je Monat") else tr("Je Tag")
    fun name(r: HistoryRow) = r.day(zone)?.let { HistoryText.row(s.view, it) } ?: r.label
    GlassCard(Modifier.testTag("periodChart"), padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
                Eyebrow(title, tint = tint)
                val row = chosen?.let(s.rows::getOrNull)
                Text(
                    if (row == null) sum else "${name(row)} · ${metric.format(metric.value(row))}",
                    color = if (row == null) c.text2 else c.text, style = MaterialTheme.typography.labelMedium.tabular,
                )
            }
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                for (m in Metric.entries) {
                    Box(
                        Modifier
                            .selectable(m == metric, role = Role.RadioButton) { selection.metric = m }
                            .heightIn(min = 40.dp),
                        Alignment.Center,
                    ) { Pill(m.title, tint = m.color, filled = m == metric) }
                }
            }
            val bars = s.rows.map { r ->
                val v = metric.value(r)
                val label = r.day(zone)?.let { HistoryText.axis(s.view, it) } ?: r.label
                ChartBar(label, v, if (metric == Metric.NET && v != null && v < 0) c.red else tint)
            }
            BarChart(bars, 140.dp, "$title, ${metric.title}. $sum", chosen, { chosen = it })
        }
    }
}

@Composable
private fun RowsTable(s: HistorySummary, zone: ZoneId, open: (LocalDate) -> Unit) {
    var shown by rememberSaveable { mutableStateOf(false) }
    val c = Brand.colors
    val style = MaterialTheme.typography.bodyMedium.tabular
    GlassCard(padding = 0.dp) {
        Row(
            Modifier
                .fillMaxWidth()
                .clickable(role = Role.Button) { shown = !shown }
                .foldable(shown)
                .heightIn(min = 48.dp)
                .padding(horizontal = 12.dp)
                .testTag("historyRows"),
            Arrangement.SpaceBetween, Alignment.CenterVertically,
        ) {
            Text(if (s.view == HistoryPeriod.YEAR) tr("Monate einzeln") else tr("Tage einzeln"), Modifier.weight(1f))
            FoldMark(shown)
        }
        if (!shown) return@GlassCard
        if (!isLargeText()) {
            Row(Modifier.padding(horizontal = 12.dp).clearAndSetSemantics {}, Arrangement.spacedBy(8.dp)) {
                val head = MaterialTheme.typography.labelSmall
                Text("", Modifier.weight(1.3f), style = head)
                for (name in listOf(tr("PV"), tr("Verbr."), tr("Netto"))) {
                    Text(name, Modifier.weight(1f), c.text2, textAlign = TextAlign.End, style = head)
                }
                Box(Modifier.size(16.dp))
            }
        }
        for (r in s.rows.asReversed()) {
            val day = r.day(zone)
            val pv = r.value("pvKwh")
            val load = r.value("loadKwh")
            val net = Metric.NET.value(r)
            val name = day?.let { HistoryText.row(s.view, it) } ?: r.label
            val spoken = tr("%@, PV %@, Verbrauch %@, Netto %@", name, Format.energy(pv), Format.energy(load), Format.signedEuro(net))
            Column(Modifier.padding(horizontal = 12.dp)) { Hairline() }
            Row(
                Modifier
                    .fillMaxWidth()
                    .clickable(enabled = day != null, onClickLabel = tr("Diesen Zeitraum öffnen"), role = Role.Button) { day?.let(open) }
                    .heightIn(min = 48.dp)
                    .padding(horizontal = 12.dp)
                    .clearAndSetSemantics { contentDescription = spoken },
                Arrangement.spacedBy(8.dp), Alignment.CenterVertically,
            ) {
                fun energy(v: Double?) = Format.number(v, if ((v ?: 0.0) >= 100) 0 else 1)
                val color = if ((net ?: 0.0) >= 0) c.money else c.red
                if (isLargeText()) {
                    Column(Modifier.weight(1f).padding(vertical = 6.dp)) {
                        Text(name, style = style)
                        Text(Format.signedEuro(net), color = color, style = style)
                    }
                } else {
                    Text(name, Modifier.weight(1.3f), style = style, maxLines = 1)
                    Text(energy(pv), Modifier.weight(1f), c.text2, textAlign = TextAlign.End, style = style)
                    Text(energy(load), Modifier.weight(1f), c.text2, textAlign = TextAlign.End, style = style)
                    Text(Format.signedEuro(net), Modifier.weight(1f), color, textAlign = TextAlign.End, style = style, maxLines = 1)
                }
                Chevron()
            }
        }
        Text(
            tr("PV und Verbrauch in kWh"), Modifier.padding(12.dp), c.text2, style = MaterialTheme.typography.bodySmall,
        )
    }
}
