// Charts.kt: Zeitverläufe und Balken mit Ablesen per Finger. Eigene Zeichnung, keine Bibliothek.

package capital.bikinibottom.dvhub.ui.design

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextMeasurer
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.shared.Format
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import java.time.format.TextStyle as NameStyle
import kotlin.math.abs

data class ChartPoint(val at: Instant, val value: Double)

class ChartLine(
    val name: String,
    val color: Color,
    /** Zusammenhängende Stücke; über eine Lücke geht keine Linie. */
    val runs: List<List<ChartPoint>>,
    val area: Boolean = false,
    /** Der Wert gilt bis zum nächsten Punkt (Plan, Preise). */
    val step: Boolean = false,
    /** Strich und Lücke in dp; null: durchgezogen. */
    val dash: List<Float>? = null,
    /** Statt einer Linie Balken bis zur Nulllinie. */
    val bars: Boolean = false,
) {
    val points: List<ChartPoint> get() = runs.flatten()
}

/** Nächster Punkt zu einem Zeitpunkt. */
fun List<ChartPoint>.nearest(at: Instant): ChartPoint? = minByOrNull { abs(Duration.between(it.at, at).toMillis()) }

/** Spanne um eine Linie, blasser gefüllt. */
class ChartBand(val color: Color, val runs: List<List<Step>>) {
    class Step(val at: Instant, val low: Double, val high: Double)
}

internal const val AXIS_DP = 34
internal const val LABEL_DP = 18

/** Antippen oder waagerecht ziehen; senkrecht rollt weiter die Seite. */
@Composable
internal fun Modifier.chartTouch(
    domain: ClosedRange<Instant>, rightDp: Int = 0, select: (at: Instant, tap: Boolean) -> Unit,
): Modifier {
    val current by rememberUpdatedState(select)
    val span = Duration.between(domain.start, domain.endInclusive).toMillis().coerceAtLeast(1)
    fun PointerInputScope.at(x: Float): Instant {
        val left = AXIS_DP.dp.toPx()
        val f = ((x - left) / (size.width - left - rightDp.dp.toPx())).coerceIn(0f, 1f)
        // Der rechte Rand gehört noch zum letzten Abschnitt.
        return domain.start.plusMillis((span * f.toDouble()).toLong().coerceAtMost(span - 1))
    }
    return pointerInput(domain, rightDp) { detectTapGestures { current(at(it.x), true) } }
        .pointerInput(domain, rightDp) { detectHorizontalDragGestures { change, _ -> current(at(change.position.x), false) } }
}

/**
 * Verlauf über `domain`. `range`: feste Zahlenachse, sonst nach den Werten. `shadedFrom`: ab hier
 * grau (geschätzt). `description` liest TalkBack statt des Bildes vor.
 */
@Composable
fun TimeChart(
    lines: List<ChartLine>,
    domain: ClosedRange<Instant>,
    height: Dp,
    description: String,
    zone: ZoneId,
    modifier: Modifier = Modifier,
    range: AxisTicks? = null,
    threshold: Double? = null,
    shadedFrom: Instant? = null,
    now: Instant? = null,
    selection: Instant? = null,
    band: ChartBand? = null,
    /** Hinterlegter Abschnitt, etwa der gewählte Tag. */
    highlight: ClosedRange<Instant>? = null,
    onSelect: (Instant?) -> Unit = {},
) {
    val c = Brand.colors
    val axis = range ?: remember(lines) { AxisTicks.fit(lines.flatMap { l -> l.points.map { it.value } }) }
    val measurer = rememberTextMeasurer()
    val label = MaterialTheme.typography.labelSmall.tabular.copy(color = c.dim)
    val span = Duration.between(domain.start, domain.endInclusive).toMillis().coerceAtLeast(1)
    Canvas(
        modifier
            .fillMaxWidth()
            .height(height)
            .semantics { contentDescription = description }
            .chartTouch(domain) { at, _ -> onSelect(at) },
    ) {
        val plot = Rect(AXIS_DP.dp.toPx(), 4.dp.toPx(), size.width, size.height - LABEL_DP.dp.toPx())
        fun x(at: Instant) = plot.left + plot.width * (Duration.between(domain.start, at).toMillis().toFloat() / span)
        fun y(v: Double) = plot.bottom - plot.height * ((v - axis.min) / (axis.max - axis.min)).toFloat()
        valueAxis(axis, plot, measurer, label, c, ::y)
        timeAxis(domain, plot, measurer, label, c, zone, ::x)
        if (shadedFrom != null && shadedFrom < domain.endInclusive) {
            val from = x(maxOf(shadedFrom, domain.start))
            drawRect(c.text2.copy(alpha = 0.12f), Offset(from, plot.top), Size(plot.right - from, plot.height))
        }
        if (highlight != null) {
            val from = x(maxOf(highlight.start, domain.start))
            drawRect(c.text.copy(alpha = 0.07f), Offset(from, plot.top), Size(x(minOf(highlight.endInclusive, domain.endInclusive)) - from, plot.height))
        }
        clipRect(plot.left, 0f, plot.right, plot.bottom + 1.dp.toPx()) {
            for (run in band?.runs.orEmpty()) {
                val path = Path()
                run.forEachIndexed { i, s -> if (i == 0) path.moveTo(x(s.at), y(s.high)) else path.lineTo(x(s.at), y(s.high)) }
                run.asReversed().forEach { path.lineTo(x(it.at), y(it.low)) }
                path.close()
                drawPath(path, band!!.color)
            }
            for (line in lines) for (run in line.runs) drawRun(line, run, ::x, ::y)
            if (threshold != null) guide(c.orange, Offset(plot.left, y(threshold)), Offset(plot.right, y(threshold)))
        }
        if (now != null && now in domain) {
            drawLine(c.now, Offset(x(now), plot.top), Offset(x(now), plot.bottom), 1.5.dp.toPx())
        }
        if (selection != null && selection in domain) {
            guide(c.text, Offset(x(selection), plot.top), Offset(x(selection), plot.bottom))
        }
    }
}

internal fun DrawScope.guide(color: Color, a: Offset, b: Offset) {
    val dash = PathEffect.dashPathEffect(floatArrayOf(3.dp.toPx(), 3.dp.toPx()))
    drawLine(color.copy(alpha = 0.8f), a, b, 1.dp.toPx(), pathEffect = dash)
}

internal fun DrawScope.valueAxis(
    axis: AxisTicks, plot: Rect, measurer: TextMeasurer, style: TextStyle, c: Palette, y: (Double) -> Float,
) {
    for (v in axis.values) {
        drawLine(if (v == 0.0) c.border else c.hairline, Offset(plot.left, y(v)), Offset(plot.right, y(v)), 1.dp.toPx())
    }
    val tall = measurer.measure("0", style).size.height.toFloat()
    // Die oberste Zahl rutscht nach unten, wenn sie sonst aus dem Bild ragte. Die Lücke darunter muss das hergeben.
    val room = (plot.height / (tall + maxOf(0f, tall / 2 - plot.top))).toInt() + 1
    for (v in axis.labelled(room)) {
        val text = measurer.measure(Format.number(v, axis.digits), style)
        val top = (y(v) - text.size.height / 2f).coerceIn(0f, size.height - text.size.height)
        drawText(text, topLeft = Offset(plot.left - text.size.width - 5.dp.toPx(), top))
    }
}

/** Alle `everyHours` Stunden eine Marke, über mehrere Tage um Mitternacht der Wochentag, ab drei Tagen nur er. */
internal fun DrawScope.timeAxis(
    domain: ClosedRange<Instant>, plot: Rect, measurer: TextMeasurer, style: TextStyle, c: Palette, zone: ZoneId,
    x: (Instant) -> Float, everyHours: Int = 6,
) {
    val hours = Duration.between(domain.start, domain.endInclusive).toHours()
    val severalDays = hours > 26
    var end = 0f
    var day = domain.start.atZone(zone).toLocalDate()
    while (day.atStartOfDay(zone).toInstant() <= domain.endInclusive) {
        for (hour in if (hours > 72) 0..0 else 0..23 step everyHours) {
            val time = day.atTime(hour, 0).atZone(zone)
            val at = time.toInstant()
            if (at !in domain || (severalDays && at == domain.endInclusive)) continue
            drawLine(c.hairline, Offset(x(at), plot.top), Offset(x(at), plot.bottom), 1.dp.toPx())
            val name = if (severalDays && hour == 0) day.dayOfWeek.getDisplayName(NameStyle.SHORT, Format.locale).removeSuffix(".")
            else "%02d".format(hour)
            val text = measurer.measure(name, style)
            val left = (x(at) - text.size.width / 2f).coerceIn(plot.left - 6.dp.toPx(), size.width - text.size.width)
            // Bei großer Schrift lieber eine Marke weglassen als zwei übereinander.
            if (left < end) continue
            drawText(text, topLeft = Offset(left, plot.bottom + 2.dp.toPx()))
            end = left + text.size.width + 4.dp.toPx()
        }
        day = day.plusDays(1)
    }
}

private fun DrawScope.drawRun(line: ChartLine, run: List<ChartPoint>, x: (Instant) -> Float, y: (Double) -> Float) {
    if (run.isEmpty()) return
    if (line.bars) {
        run.zipWithNext { a, b ->
            val w = (x(b.at) - x(a.at)) * 0.8f
            val top = minOf(y(a.value), y(0.0))
            drawRect(line.color, Offset(x(a.at), top), Size(w, abs(y(a.value) - y(0.0)).coerceAtLeast(1f)))
        }
        return
    }
    val path = Path().apply {
        moveTo(x(run[0].at), y(run[0].value))
        run.zipWithNext { a, b ->
            if (line.step) lineTo(x(b.at), y(a.value))
            lineTo(x(b.at), y(b.value))
        }
    }
    if (line.area) {
        val fill = Path().apply {
            addPath(path)
            lineTo(x(run.last().at), y(0.0))
            lineTo(x(run.first().at), y(0.0))
            close()
        }
        drawPath(fill, Brush.verticalGradient(listOf(line.color.copy(alpha = 0.3f), line.color.copy(alpha = 0.03f))))
    }
    val dash = line.dash?.map { it.dp.toPx() }?.toFloatArray()?.let(PathEffect::dashPathEffect)
    drawPath(path, line.color, style = Stroke(1.8.dp.toPx(), join = StrokeJoin.Round, pathEffect = dash))
}

/** Tief und Hoch für die Sprachausgabe. */
fun spokenChart(title: String, lines: List<ChartLine>, format: (Double) -> String): String =
    (listOf(title) + lines.filter { it.points.isNotEmpty() }.map { line ->
        val values = line.points.map { it.value }
        tr("%@ zwischen %@ und %@", line.name, format(values.min()), format(values.max()))
    }).joinToString(". ")

/** Karte mit den Linien eines Tages, Legende und Ablesen. */
@Composable
fun DayChartCard(
    title: String,
    unit: String,
    lines: List<ChartLine>,
    domain: ClosedRange<Instant>,
    zone: ZoneId,
    modifier: Modifier = Modifier,
    tint: Color = Brand.colors.pv,
    height: Dp = 150.dp,
    range: AxisTicks? = null,
    threshold: Double? = null,
    digits: Int = 1,
) {
    val c = Brand.colors
    var selection by remember(domain) { mutableStateOf<Instant?>(null) }
    val shown = lines.filter { it.points.isNotEmpty() }
    GlassCard(modifier, padding = 12.dp) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
                Eyebrow(title, tint = tint)
                val at = selection
                val text = if (at == null) unit else (
                    listOf(Format.time(at, zone)) + shown.mapNotNull { l ->
                        l.points.nearest(at)?.let { p ->
                            (if (shown.size > 1) "${l.name} " else "") + Format.number(p.value, digits)
                        }
                    }
                    ).joinToString(" · ")
                Text(text, color = if (at == null) c.dim else c.text, style = MaterialTheme.typography.labelMedium.tabular)
            }
            if (shown.isEmpty()) {
                Text(tr("Keine Werte für diesen Tag."), Modifier.padding(vertical = 24.dp), color = c.text2)
            } else {
                val spoken = spokenChart(title, shown) { "${Format.number(it, digits)} $unit" }
                TimeChart(
                    shown, domain, height, spoken, zone,
                    range = range, threshold = threshold, selection = selection, onSelect = { selection = it },
                )
                if (shown.size > 1) Legend(shown)
            }
        }
    }
}

@Composable
fun Legend(lines: List<ChartLine>) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
        for (line in lines) {
            Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
                if (line.dash == null) Dot(line.color) else LineSample(line)
                Text(line.name, color = Brand.colors.text2, style = MaterialTheme.typography.labelSmall)
            }
        }
    }
}

/** Ein Stück der Linie mit ihrem Strich, damit nicht nur die Farbe unterscheidet. */
@Composable
fun LineSample(line: ChartLine) {
    Canvas(Modifier.width(22.dp).height(8.dp)) {
        val dash = line.dash?.map { it.dp.toPx() }?.toFloatArray()?.let(PathEffect::dashPathEffect)
        drawLine(line.color, Offset(0f, center.y), Offset(size.width, center.y), 2.dp.toPx(), StrokeCap.Butt, dash)
    }
}

class ChartBar(val label: String, val value: Double?, val color: Color)

/** Ein Balken je Tag oder Monat. Antippen wählt einen aus. */
@Composable
fun BarChart(
    bars: List<ChartBar>,
    height: Dp,
    description: String,
    selected: Int?,
    onSelect: (Int?) -> Unit,
    modifier: Modifier = Modifier,
) {
    val c = Brand.colors
    val axis = remember(bars) { AxisTicks.fit(bars.mapNotNull { it.value }) }
    val measurer = rememberTextMeasurer()
    val label = MaterialTheme.typography.labelSmall.tabular.copy(color = c.dim)
    val current by rememberUpdatedState(selected)
    val select by rememberUpdatedState(onSelect)
    Canvas(
        modifier
            .fillMaxWidth()
            .height(height)
            .semantics { contentDescription = description }
            .pointerInput(bars.size) {
                detectTapGestures {
                    val left = AXIS_DP.dp.toPx()
                    val i = ((it.x - left) / (size.width - left) * bars.size).toInt()
                    select(i.takeIf { it in bars.indices && it != current })
                }
            },
    ) {
        val plot = Rect(AXIS_DP.dp.toPx(), 4.dp.toPx(), size.width, size.height - LABEL_DP.dp.toPx())
        fun y(v: Double) = plot.bottom - plot.height * ((v - axis.min) / (axis.max - axis.min)).toFloat()
        valueAxis(axis, plot, measurer, label, c, ::y)
        val slot = plot.width / bars.size.coerceAtLeast(1)
        var end = 0f
        bars.forEachIndexed { i, bar ->
            val left = plot.left + slot * i
            bar.value?.let { v ->
                val top = minOf(y(v), y(0.0))
                drawRoundRect(
                    bar.color.copy(alpha = if (selected == null || selected == i) 1f else 0.4f),
                    Offset(left + slot * 0.14f, top),
                    Size(slot * 0.72f, abs(y(v) - y(0.0))),
                    CornerRadius(minOf(3.dp.toPx(), slot * 0.3f)),
                )
            }
            // Bis zwölf Balken trägt jeder seinen Namen, darüber jeder fünfte.
            if (bars.size > 12 && i % 5 != 0) return@forEachIndexed
            val text = measurer.measure(bar.label, label)
            val x = (left + slot / 2 - text.size.width / 2f).coerceAtMost(size.width - text.size.width)
            if (x < end) return@forEachIndexed
            drawText(text, topLeft = Offset(x, plot.bottom + 2.dp.toPx()))
            end = x + text.size.width + 3.dp.toPx()
        }
    }
}
