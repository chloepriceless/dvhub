// MarketScreen.kt: Markt. Oben die nächsten Tage als Karten mit Ampel und Lage, darunter Preis und
// Energie des Tages in einem Diagramm, getrennt davon die Prognose. Wie MarketView.swift.
//
// Börsenpreise und Prognose kommen von dvhub.online, Bezugspreis und Energie von der Anlage.

package capital.bikinibottom.dvhub.ui.market

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.drawWithContent
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.CompositingStrategy
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.compositeOver
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import capital.bikinibottom.dvhub.core.MarketState
import capital.bikinibottom.dvhub.core.MarketStore
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.plant.DualAxis
import capital.bikinibottom.dvhub.plant.EnergyDay
import capital.bikinibottom.dvhub.plant.EnergySlot
import capital.bikinibottom.dvhub.plant.ImportOutlook
import capital.bikinibottom.dvhub.plant.MarketDay
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.OnlinePrices
import capital.bikinibottom.dvhub.plant.PriceBandZone
import capital.bikinibottom.dvhub.plant.PriceClass
import capital.bikinibottom.dvhub.plant.PricePoint
import capital.bikinibottom.dvhub.plant.PriceSeries
import capital.bikinibottom.dvhub.plant.ResidualOutlook
import capital.bikinibottom.dvhub.plant.Tariff
import capital.bikinibottom.dvhub.plant.TariffPoint
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.ChartBand
import capital.bikinibottom.dvhub.ui.design.ChartLine
import capital.bikinibottom.dvhub.ui.design.ChartPoint
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Hairline
import capital.bikinibottom.dvhub.ui.design.LineSample
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.SectionTitle
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.TimeChart
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.spokenChart
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.rememberNow
import kotlinx.coroutines.delay
import java.time.Duration
import java.time.Instant

@Composable
fun MarketScreen(
    controller: SystemController,
    state: PlantUiState,
    store: MarketStore,
    market: MarketState,
    padding: PaddingValues,
    selected: String?,
    select: (String) -> Unit,
) {
    val now by rememberNow()
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    LaunchedEffect(market.source) {
        // Im Hintergrund wird nichts geholt.
        lifecycle.repeatOnLifecycle(Lifecycle.State.STARTED) {
            while (true) {
                store.refresh()
                delay(60_000)
            }
        }
    }
    LaunchedEffect(controller, state.isOnline) {
        while (state.isOnline) {
            controller.refreshMarketExtras()
            delay(60_000)
        }
    }
    val days = remember(market.prices, market.outlook, MarketTime.key(now)) { market.days(now) }
    // Ein vergangener oder verschwundener Tag fällt auf den ersten zurück.
    val key = selected?.takeIf { k -> days.any { it.key == k } } ?: days.firstOrNull()?.key
    AuroraPage(padding) { wide ->
        if (market.priceError != null && market.prices.isEmpty()) NoticeBanner(market.priceError, icon = Symbols.NoLink)
        if (key != null) {
            DayStrip(days, key, market.outlook, now, select)
            ExchangeCard(days.filter { it.slots.isNotEmpty() }, market, state, now, key, select)
            val forecast = days.filter { !it.isFixed }
            if (market.outlook != null && forecast.isNotEmpty()) {
                ForecastCard(forecast, market.outlook.hours, state.extras.importOutlook, state.detail?.prices.orEmpty(), key, now, wide)
            }
        } else if (market.loading) {
            CircularProgressIndicator(Modifier.padding(60.dp).align(Alignment.CenterHorizontally))
        }
        val error = market.outlookError
        if (market.outlook != null && market.outlook.isStale(now)) {
            NoticeBanner(tr("Die Prognose ist älter als 18 Stunden und kann überholt sein."))
        } else if (error != null && market.outlook == null) {
            NoticeBanner(tr("Prognose nicht verfügbar: %@", error), icon = Symbols.NoLink)
        }
        Text(
            if (market.isSample) tr(
                "Preise und Prognose der Demo sind Beispielwerte, keine Börsendaten. Einspeisung zum Börsenpreis, wie DVhub " +
                    "die Erlöse rechnet – ohne Marktprämie. Bezug: der Tarif der Beispielanlage mit Netzentgelten, Abgaben und Steuern.",
            ) else tr(
                "Börsenpreise (Day-Ahead DE-LU) und Prognose: dvhub.online%@. Einspeisung zum Börsenpreis, wie DVhub die " +
                    "Erlöse rechnet – ohne Marktprämie. Bezug: dein Tarif aus DVhub mit Netzentgelten, Abgaben und Steuern. " +
                    "Prognose ohne Gewähr.",
                market.pricesAt?.let { " · " + tr("Stand %@", Format.dateTime(it, now)) }.orEmpty(),
            ),
            color = Brand.colors.dim, style = MaterialTheme.typography.labelSmall,
        )
    }
}

/** Farbe nach Lage im üblichen Bereich: grün (unten) über gelb zu rot (oben). */
@Composable
private fun zoneColor(z: PriceBandZone?): Color = Brand.colors.let { c ->
    when (z) {
        PriceBandZone.BELOW -> c.green
        PriceBandZone.LOW -> if (c.isDark) Color(0xFF9BE36A) else Color(0xFF4D7C0F)
        PriceBandZone.MIDDLE -> c.yellow
        PriceBandZone.HIGH -> c.orange
        PriceBandZone.ABOVE -> c.red
        null -> c.dim
    }
}

// ── Tagesleiste ─────────────────────────────────────────────────────────────

@Composable
private fun DayStrip(days: List<MarketDay>, selected: String, outlook: ResidualOutlook?, now: Instant, select: (String) -> Unit) {
    SectionTitle(tr("Die nächsten Tage"))
    // Die Kachel wächst mit der Schrift. Nebeneinander stehen alle nur, wenn jede ihre volle Breite bekommt.
    val density = LocalDensity.current
    val tile = 124.dp * density.fontScale.coerceAtLeast(1f)
    val gap = 10.dp
    BoxWithConstraints(Modifier.testTag("dayStrip")) {
        val fits = maxWidth >= tile * days.size + gap * (days.size - 1)
        val scroll = rememberScrollState()
        LaunchedEffect(selected, fits) {
            val i = days.indexOfFirst { it.key == selected }
            if (fits || i < 0) return@LaunchedEffect
            val center = with(density) { ((tile + gap) * i + tile / 2 - maxWidth / 2).roundToPx() }
            scroll.animateScrollTo(center.coerceAtLeast(0))
        }
        val more = scroll.canScrollForward
        Row(
            // Der weiche Rand zeigt, dass es weitergeht.
            Modifier
                .fillMaxWidth()
                .graphicsLayer { compositingStrategy = CompositingStrategy.Offscreen }
                .drawWithContent {
                    drawContent()
                    val w = 24.dp.toPx()
                    if (more) drawRect(
                        Brush.horizontalGradient(listOf(Color.Black, Color.Transparent), size.width - w, size.width),
                        Offset(size.width - w, 0f), Size(w, size.height), blendMode = BlendMode.DstIn,
                    )
                }
                .then(if (fits) Modifier else Modifier.horizontalScroll(scroll)),
            Arrangement.spacedBy(gap),
        ) {
            for (day in days) {
                DayTile(day, day.key == selected, outlook, now, if (fits) Modifier.weight(1f) else Modifier.width(tile)) { select(day.key) }
            }
        }
    }
}

@Composable
private fun DayTile(d: MarketDay, isSelected: Boolean, outlook: ResidualOutlook?, now: Instant, modifier: Modifier, select: () -> Unit) {
    val c = Brand.colors
    val tint = zoneColor(d.zone)
    val shape = RoundedCornerShape(18.dp)
    val edge = if (isSelected) tint else if (d.zone == null) c.border else tint.copy(alpha = 0.4f)
    val small = MaterialTheme.typography.labelSmall.tabular
    val spoken = MarketText.spokenDay(d)
    Column(
        modifier
            .clip(shape)
            .background(tint.copy(alpha = if (isSelected) 0.24f else 0.10f).compositeOver(c.card))
            // Prognose gestrichelt: Sie ist eine Schätzung, kein Börsenpreis.
            .drawWithContent {
                drawContent()
                val w = (if (isSelected) 2.dp else 1.dp).toPx()
                val dash = if (d.isFixed) null else PathEffect.dashPathEffect(floatArrayOf(5.dp.toPx(), 3.dp.toPx()))
                drawRoundRect(
                    edge, Offset(w / 2, w / 2), Size(size.width - w, size.height - w), CornerRadius(18.dp.toPx()),
                    style = Stroke(w, pathEffect = dash),
                )
            }
            .clickable(onClick = select)
            .clearAndSetSemantics {
                contentDescription = spoken
                this.selected = isSelected
                role = Role.Button
                onClick { select(); true }
            }
            .testTag("marketDay.${d.key}")
            .padding(10.dp),
        Arrangement.spacedBy(6.dp),
    ) {
        Row(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
            Column {
                Text(MarketText.weekday(d.date, now), color = c.text, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold, maxLines = 1)
                Text(MarketText.dayMonth(d.date), color = c.text2, style = small)
            }
            Lights(d.priceClass, d.zone)
        }
        Row(horizontalArrangement = Arrangement.spacedBy(3.dp)) {
            MetricValue(MarketText.ct1(d.meanCt), Modifier.alignByBaseline(), MaterialTheme.typography.titleLarge)
            Text("ct", Modifier.alignByBaseline(), c.text2, style = small)
        }
        Text(d.rangeCt?.let { "${MarketText.ct1(it.low)}–${MarketText.ct1(it.high)}" } ?: Format.NONE, color = c.text2, style = small, maxLines = 1)
        PositionScale(d.position)
        DaySpark(d, outlook, tint)
        Column {
            Text(MarketText.classLine(d), color = if (d.priceClass == null) c.text2 else tint, style = small, fontWeight = FontWeight.SemiBold, maxLines = 1)
            Text(MarketText.zoneDetail(d, short = true) ?: " ", color = c.text2, style = small, maxLines = 1)
        }
    }
}

/**
 * Ampel: Das Licht der Einstufung leuchtet. Liegt ein normaler Tag nahe an einer Schwelle, glimmt
 * das Nachbarlicht mit (gelb mit grün = normal, nahe günstig).
 */
@Composable
private fun Lights(priceClass: PriceClass?, zone: PriceBandZone?) {
    val c = Brand.colors
    val leaning = if (priceClass != PriceClass.NORMAL) null else when (zone) {
        PriceBandZone.LOW, PriceBandZone.BELOW -> PriceClass.CHEAP
        PriceBandZone.HIGH, PriceBandZone.ABOVE -> PriceClass.EXPENSIVE
        else -> null
    }
    Column(
        Modifier.background(c.bg0.copy(alpha = 0.55f), CircleShape).border(BorderStroke(1.dp, c.border), CircleShape).padding(4.dp),
        Arrangement.spacedBy(3.dp),
    ) {
        for ((k, color) in listOf(PriceClass.EXPENSIVE to c.red, PriceClass.NORMAL to c.yellow, PriceClass.CHEAP to c.green)) {
            Box(Modifier.size(9.dp).background(color.copy(alpha = if (k == priceClass) 1f else if (k == leaning) 0.6f else 0.16f), CircleShape))
        }
    }
}

/** Lage des Tagesmittels zwischen den Schwellen: links günstig (unter P20), rechts teuer (über P80). */
@Composable
private fun PositionScale(position: Double?) {
    val c = Brand.colors
    Canvas(Modifier.fillMaxWidth().height(11.dp)) {
        val h = 6.dp.toPx()
        val top = (size.height - h) / 2
        val colors = Brush.horizontalGradient(0f to c.green, 0.16f to c.green, 0.5f to c.yellow, 0.84f to c.red, 1f to c.red)
        drawRoundRect(colors, Offset(0f, top), Size(size.width, h), CornerRadius(h / 2), alpha = if (position == null) 0.2f else 0.9f)
        for (mark in listOf(1f / 6, 5f / 6)) drawLine(c.bg0, Offset(size.width * mark, 0f), Offset(size.width * mark, size.height), 1.5.dp.toPx())
        if (position != null) {
            // Ein Sechstel Rand je Seite für Werte außerhalb des Bereichs.
            val r = size.height / 2
            val x = (((position.coerceIn(-0.25, 1.25) + 0.25) / 1.5).toFloat() * size.width).coerceIn(r, size.width - r)
            drawCircle(c.bg0, r, Offset(x, r))
            drawCircle(c.text, r - 2.dp.toPx(), Offset(x, r))
        }
    }
}

/** Stündlicher Verlauf; die vier günstigsten Stunden sind grün, die vier teuersten rot. */
@Composable
private fun DaySpark(d: MarketDay, outlook: ResidualOutlook?, tint: Color) {
    val c = Brand.colors
    // Feste Tage zeigen die Börsenpreise selbst, nie die Prognose für denselben Tag.
    val values = remember(d, outlook) {
        if (d.slots.isEmpty()) outlook?.hoursOf(d.key).orEmpty().mapNotNull { it.ct }
        else d.slots.groupBy { it.start.epochSecond / 3600 }.toSortedMap().values.map { hour -> hour.map { it.ctKwh }.average() }
    }
    Canvas(Modifier.fillMaxWidth().height(20.dp)) {
        if (values.size < 2) return@Canvas
        val low = values.min()
        val span = (values.max() - low).coerceAtLeast(1e-4)
        val order = values.indices.sortedBy { values[it] }
        val cheap = order.take(4).toSet()
        val dear = order.takeLast(4).toSet()
        val w = size.width / values.size
        values.forEachIndexed { i, v ->
            val h = ((v - low) / span).toFloat() * (size.height - 2) + 2
            val color = if (i in cheap) c.green else if (i in dear) c.red else tint.copy(alpha = 0.45f)
            drawRoundRect(color, Offset(i * w + 0.5f, size.height - h), Size((w - 1).coerceAtLeast(1f), h), CornerRadius(1.dp.toPx()))
        }
    }
}

// ── Einspeisung und Bezug (heute und morgen) ────────────────────────────────

@Composable
private fun ExchangeCard(
    days: List<MarketDay>, market: MarketState, state: PlantUiState, now: Instant, selectedKey: String, select: (String) -> Unit,
) {
    val c = Brand.colors
    // Ein Prognosetag hat hier keine Preise: Dann bleibt der zuletzt gezeigte Tag stehen.
    var shown by remember { mutableStateOf<String?>(null) }
    if (days.any { it.key == selectedKey }) shown = selectedKey
    val day = days.firstOrNull { it.key == shown } ?: days.firstOrNull()
    var selection by remember(day?.key) { mutableStateOf<Instant?>(null) }
    val box = state.detail?.prices.orEmpty()
    GlassCard(Modifier.testTag("exchangeCard"), tint = c.blue, padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, itemVerticalAlignment = Alignment.CenterVertically) {
                Eyebrow(tr("Einspeisung und Bezug"), icon = Symbols.Swap, tint = c.blue)
                if (days.size > 1) Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    for (d in days) FilterChip(
                        d.key == day?.key, { shown = d.key; select(d.key) }, { Text(MarketText.weekday(d.date, now)) },
                        Modifier.testTag("exchangeDay.${d.key}"),
                    )
                }
            }
            if (day == null) {
                Text(tr("Noch keine Börsenpreise geladen."), color = c.text2, style = MaterialTheme.typography.bodyMedium)
                return@Column
            }
            val points = remember(day, box) { Tariff.points(day.slots, box) }
            val energy = energyOf(day, state.extras.energySlots(now), now)
            NowLine(market, box, points, now)
            PriceEnergyReadout(points, energy, selection ?: now.takeIf { day.key == MarketTime.key(now) } ?: day.date, now, Modifier.testTag("priceEnergyReadout"))
            PriceEnergyChart(points, energy, day.date..MarketTime.dayEnd(day.date), now, selection, 260.dp, Modifier.testTag("priceChart")) { selection = it }
            val small = MaterialTheme.typography.bodySmall
            val notes = listOfNotNull(
                tr("Börse: so viel bringt die Einspeisung. Bezug: dein Tarif, brutto."),
                tr("Balken über der Nulllinie: woher der Strom kam. Darunter: wohin er ging.").takeIf { energy.isNotEmpty() },
                tariffNote(state, points),
                energyNote(state, day, energy, now),
            )
            Text(notes.joinToString("\n"), Modifier.testTag("tariffLegend"), c.text2, style = small)
            if (energy.isNotEmpty()) {
                val t = EnergyDay.totals(energy)
                Column(Modifier.testTag("energyTotals")) {
                    ValueRow(tr("Solar erzeugt"), Format.energy(t.solarKwh))
                    Hairline()
                    ValueRow(tr("Haus verbraucht"), Format.energy(t.homeKwh))
                    Hairline()
                    ValueRow(tr("Aus dem Netz bezogen"), Format.energy(t.importKwh))
                    Hairline()
                    ValueRow(tr("Ins Netz eingespeist"), Format.energy(t.exportKwh))
                }
            }
            DayStats(day, points)
        }
    }
}

/** Was gerade gilt, bewusst klein: Der Verlauf darunter sagt mehr als die eine Zahl. */
@Composable
private fun NowLine(market: MarketState, box: List<PricePoint>, points: List<TariffPoint>, now: Instant) {
    val price = PriceSeries.current(market.prices, now) ?: PriceSeries.current(box, now) ?: return
    val import = PriceSeries.current(box, now)?.importCtKwh ?: points.firstOrNull { now in it }?.importCt
    Text(
        if (import == null) tr("Gerade gilt: %@ ct/kWh an der Börse", MarketText.ct1(price.ctKwh))
        else tr("Gerade gilt: %@ ct Einspeisung · %@ ct Bezug", MarketText.ct1(price.ctKwh), MarketText.ct1(import)),
        Modifier.testTag("marketNowPrice"), Brand.colors.text2, style = MaterialTheme.typography.bodySmall.tabular,
    )
}

/** Warum kein Bezugstarif im Diagramm steht; null, wenn er da ist oder noch lädt. */
internal fun tariffNote(state: PlantUiState, points: List<TariffPoint>): String? = when {
    points.any { it.importCt != null } -> null
    !state.isOnline -> tr("Der Bezugstarif kommt von der Anlage – sie ist gerade nicht verbunden.")
    state.detail == null -> null
    state.detail.prices.none { it.importCtKwh != null } ->
        tr("Kein Bezugstarif eingerichtet. Das geht nur in DVhub unter „Strompreise“.")
    else -> null
}

/** Warum keine Energiemengen im Diagramm stehen; null, wenn sie da sind oder noch laden. */
internal fun energyNote(state: PlantUiState, day: MarketDay, energy: List<EnergySlot>, now: Instant): String? = when {
    energy.isNotEmpty() -> null
    day.key != MarketTime.key(now) ->
        tr("Energiemengen werden gemessen, nicht vorhergesagt – für diesen Tag gibt es noch keine.")
    !state.isOnline -> tr("Die Energiemengen kommen von der Anlage – sie ist gerade nicht verbunden.")
    state.extras.energyError != null -> state.extras.energyError
    state.extras.energyLoaded(now) -> tr("Für heute liegen noch keine Energiemengen vor.")
    else -> null
}

@Composable
private fun DayStats(d: MarketDay, points: List<TariffPoint>) {
    val c = Brand.colors
    val rows = ArrayList<@Composable () -> Unit>()
    fun row(label: String, value: String, tint: Color? = null, hint: String? = null) {
        rows += { ValueRow(label, value, tint = tint, hint = hint) }
    }
    Tariff.stats(points)?.let { t ->
        row(tr("Einspeisung im Mittel"), Format.ct(t.meanExportCt), c.blue)
        row(tr("Bezug im Mittel"), Format.ct(t.meanImportCt), c.orange)
        row(
            tr("Spanne im Mittel"), Format.ct(t.meanSpreadCt),
            hint = tr(
                "kleinste %@ ct um %@ · größte %@ ct um %@", MarketText.ct1(t.minSpread.spreadCt), MarketText.hour(t.minSpread.start),
                MarketText.ct1(t.maxSpread.spreadCt), MarketText.hour(t.maxSpread.start),
            ),
        )
        Column(Modifier.testTag("tariffStats")) { Rows(rows.toList()) }
        rows.clear()
        Text(tr("Börsenpreise im Einzelnen"), color = c.text, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
    }
    val s = PriceSeries.stats(d.slots)
    if (d.slotsAreFallback) {
        // Ersatz-Stunden aus der Prognose-Antwort: die Tageswerte des Servers zeigen, nicht aus Lücken neu rechnen.
        d.rangeCt?.let { row(tr("Tief"), Format.ct(it.low), c.green) }
        d.meanCt?.let { row(tr("Mittel"), Format.ct(it)) }
        d.rangeCt?.let { row(tr("Hoch"), Format.ct(it.high), c.orange) }
    } else if (s != null) {
        row(tr("Tief"), "${Format.ct(s.min.ctKwh)} · ${MarketText.hour(s.min.start)}", c.green)
        row(tr("Mittel"), Format.ct(s.average))
        row(tr("Hoch"), "${Format.ct(s.max.ctKwh)} · ${MarketText.hour(s.max.start)}", c.orange)
        for ((cheapest, label) in listOf(true to tr("Günstigste 3 Stunden"), false to tr("Teuerste 3 Stunden"))) {
            val w = OnlinePrices.window(d.slots, 3.0, cheapest) ?: continue
            row(label, tr("%@ · ⌀ %@ ct", MarketText.range(w.start, w.end), MarketText.ct1(w.averageCt)), if (cheapest) c.green else c.orange)
        }
        if (s.negativeSlots > 0) {
            row(tr("Negative Preise"), Format.hours(d.slots.filter { it.ctKwh < 0 }.sumOf { it.seconds } / 3600), c.red)
        }
    }
    val priceClass = d.priceClass
    if (priceClass != null && d.p20Ct != null && d.p80Ct != null) {
        row(
            tr("Einstufung des Tagesmittels"), priceClass.title, zoneColor(d.zone),
            tr("%@ · üblich %@–%@ ct", MarketText.zoneDetail(d) ?: Format.NONE, MarketText.ct1(d.p20Ct), MarketText.ct1(d.p80Ct)),
        )
    }
    Column { Rows(rows) }
    if (d.slotsIncomplete) Text(tr("Für diesen Tag liegen noch nicht alle Stunden vor."), color = c.text2, style = MaterialTheme.typography.bodySmall)
}

// ── Preisprognose der nächsten Tage ─────────────────────────────────────────

@Composable
private fun ForecastCard(
    days: List<MarketDay>, hours: List<ResidualOutlook.Hour>, importOutlook: ImportOutlook?, fixedPrices: List<PricePoint>,
    selectedKey: String, now: Instant, wide: Boolean,
) {
    val c = Brand.colors
    val domain = days.first().date..MarketTime.dayEnd(days.last().date)
    var selection by remember(days.first().key) { mutableStateOf<Instant?>(null) }
    val forecast = remember(hours, domain.start) { hours.filter { it.band != null && it.start >= domain.start } }
    // Nur der Zeitraum der Karte; feste Preise haben Vorrang vor der Prognose.
    val import = remember(importOutlook, fixedPrices, domain) {
        importOutlook?.runs(fixedPrices).orEmpty()
            .map { run -> run.filter { it.start >= domain.start && it.start < domain.endInclusive } }.filter { it.isNotEmpty() }
    }
    val small = MaterialTheme.typography.bodySmall
    GlassCard(Modifier.testTag("forecastCard"), tint = c.cyan, padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Eyebrow(tr("Preisprognose · nächste Tage"), icon = Symbols.Market, tint = c.cyan)
            Row(Modifier.clearAndSetSemantics {}, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
                Box(Modifier.size(14.dp, 8.dp).background(c.cyan.copy(alpha = 0.3f)), Alignment.Center) {
                    Box(Modifier.fillMaxWidth().height(2.dp).background(c.cyan))
                }
                Text(tr("Börse: Mitte und Band 10–90 %"), color = c.text2, style = small)
            }
            val hour = selection?.let { at -> forecast.lastOrNull { it.start <= at } }
            val band = hour?.band
            Text(
                if (band == null) tr("Antippen zeigt die Stunde.")
                else "${MarketText.weekday(hour.start, now)} ${MarketText.hour(hour.start)}: ${Format.ct(band.p50)} (${MarketText.ct1(band.p10)}–${MarketText.ct1(band.p90)})",
                Modifier.testTag("forecastReadout"), if (band == null) c.text2 else c.text, style = MaterialTheme.typography.bodyMedium.tabular,
            )
            ForecastChart(forecast, import, domain, days.firstOrNull { it.key == selectedKey }, if (wide) 240 else 200, selection) { selection = it }
            if (importOutlook != null) ImportNote(importOutlook, import, selection, now)
            val day = days.firstOrNull { it.key == selectedKey } ?: return@Column
            val f = day.forecast ?: return@Column
            Hairline()
            Text(MarketText.longDay(day.date), color = c.text, style = MaterialTheme.typography.titleSmall, fontWeight = FontWeight.Bold)
            val tint = zoneColor(day.zone)
            Rows(
                listOfNotNull(
                    { ValueRow(tr("Erwartetes Tagesmittel"), Format.ct(f.band.p50), tint = c.cyan) },
                    { ValueRow(tr("Spanne (10–90 %)"), tr("%@–%@ ct", MarketText.ct1(f.band.p10), MarketText.ct1(f.band.p90))) },
                    if (f.minHourCt == null || f.maxHourCt == null) null else {
                        { ValueRow(tr("Günstigste / teuerste Stunde"), tr("%@ / %@ ct", MarketText.ct1(f.minHourCt), MarketText.ct1(f.maxHourCt))) }
                    },
                    { ValueRow(tr("Einstufung"), f.priceClass?.title ?: Format.NONE, tint = tint, hint = MarketText.zoneDetail(day)) },
                    if (f.p20Ct == null || f.p80Ct == null) null else {
                        {
                            ValueRow(
                                tr("Üblicher Bereich"), tr("%@–%@ ct", MarketText.ct1(f.p20Ct), MarketText.ct1(f.p80Ct)),
                                hint = tr("Tagesmittel der letzten vier Wochen"),
                            )
                        }
                    },
                ),
            )
        }
    }
}

@Composable
private fun ForecastChart(
    forecast: List<ResidualOutlook.Hour>, import: List<List<ImportOutlook.Slot>>, domain: ClosedRange<Instant>, day: MarketDay?,
    heightDp: Int, selection: Instant?, select: (Instant?) -> Unit,
) {
    val c = Brand.colors
    val chart = remember(forecast, import, c) {
        // Über eine fehlende Stunde geht weder Linie noch Band.
        val runs = ArrayList<ArrayList<ResidualOutlook.Hour>>()
        for (h in forecast) {
            val last = runs.lastOrNull()?.last()
            if (last != null && Duration.between(last.start, h.start).toMinutes() <= 60) runs.last() += h else runs += arrayListOf(h)
        }
        val band = ChartBand(c.cyan.copy(alpha = 0.22f), runs.map { r -> r.map { ChartBand.Step(it.start, it.band!!.p10, it.band!!.p90) } })
        val middle = ChartLine(tr("Mitte der Prognose"), c.cyan, runs.map { r -> r.map { ChartPoint(it.start, it.band!!.p50) } })
        fun steps(color: Color, dash: List<Float>?, value: (ImportOutlook.Slot) -> Double?) = ChartLine(
            tr("Bezugspreis-Prognose"), color,
            import.map { run ->
                val known = run.filter { value(it) != null }
                known.map { ChartPoint(it.start, value(it)!!) } + listOfNotNull(known.lastOrNull()?.let { ChartPoint(it.end, value(it)!!) })
            }.filter { it.isNotEmpty() },
            step = true, dash = dash,
        )
        val own = steps(c.pink, listOf(5f, 3f)) { it.ct }
        // Spanne als zwei blasse Linien, wie im Web.
        val lines = listOf(middle, steps(c.pink.copy(alpha = 0.4f), null) { it.band?.low }, steps(c.pink.copy(alpha = 0.4f), null) { it.band?.high }, own)
        val all = forecast.flatMap { listOf(it.band!!.p10, it.band!!.p90) } + lines.flatMap { l -> l.points.map { it.value } }
        val axis = if (all.isEmpty()) null else DualAxis.fit(minOf(0.0, all.min())..maxOf(0.0, all.max()), null)
        Triple(band, lines, axis) to spokenChart(tr("Preisprognose der nächsten Tage"), listOf(middle, own), Format::ct)
    }
    val (parts, spoken) = chart
    val (band, lines, axis) = parts
    Text("ct/kWh", Modifier.clearAndSetSemantics {}, c.text2, style = MaterialTheme.typography.labelSmall)
    TimeChart(
        lines, domain, heightDp.dp, spoken, MarketTime.zone, Modifier.testTag("forecastChart"),
        range = axis?.let { AxisTicks(it.minCt, it.maxCt, it.ctStep) }, selection = selection, band = band,
        highlight = day?.let { it.date..MarketTime.dayEnd(it.date) }, onSelect = select,
    )
}

/** Stand und Zustand der Bezugspreis-Prognose. Ohne Freigabe (403) gibt es sie nicht. */
@Composable
private fun ImportNote(o: ImportOutlook, runs: List<List<ImportOutlook.Slot>>, selection: Instant?, now: Instant) {
    val c = Brand.colors
    val small = MaterialTheme.typography.bodySmall.tabular
    Column(Modifier.testTag("importOutlookState"), Arrangement.spacedBy(4.dp)) {
        if (runs.isNotEmpty()) {
            Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                LineSample(ChartLine("", c.pink, emptyList(), dash = listOf(5f, 3f)))
                Text(tr("Bezugspreis-Prognose (dein Tarif, brutto), blass: Spanne 10–90 %"), color = c.text2, style = small)
            }
        }
        val slot = selection?.let { at -> runs.flatten().firstOrNull { at >= it.start && at < it.end } }
        Text(importNote(o, runs.isNotEmpty(), slot, now), color = c.text2, style = small)
    }
}

internal fun importNote(o: ImportOutlook, hasPrices: Boolean, slot: ImportOutlook.Slot?, now: Instant): String {
    if (!hasPrices) {
        return o.unavailableSince?.let { tr("Bezugspreis-Prognose nicht verfügbar seit %@.", Format.dateTime(it, now)) }
            ?: tr("Bezugspreis-Prognose nicht verfügbar.")
    }
    return listOfNotNull(
        slot?.let { s ->
            tr("Prognose Bezug %@: %@", MarketText.range(s.start, s.end), Format.ct(s.ct)) +
                s.band?.let { " " + tr("(Spanne %@–%@ ct)", MarketText.ct1(it.low), MarketText.ct1(it.high)) }.orEmpty()
        },
        o.issuedAt?.let { tr("Prognose, Stand %@", Format.dateTime(it, now)) },
        tr("Gespeicherte Prognose, eine neue ist gerade nicht abrufbar.").takeIf { o.status == ImportOutlook.Status.CACHED },
    ).joinToString("\n")
}
