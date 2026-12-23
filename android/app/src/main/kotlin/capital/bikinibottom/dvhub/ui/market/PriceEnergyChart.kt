// PriceEnergyChart.kt: Preis und Energie eines Tages in einem Diagramm. Links ct/kWh, rechts kW,
// mit gemeinsamer Nulllinie und gemeinsamem Raster (`DualAxis`). Wie PriceEnergyChart.swift.
//
// Unterscheidbar auch ohne Farbe: Energie sind Balken, der Börsenpreis ist eine durchgezogene,
// der Bezugspreis eine gestrichelte Linie. Farben und Regeln: ios/docs/ANSICHTEN.md.

package capital.bikinibottom.dvhub.ui.market

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.plant.DualAxis
import capital.bikinibottom.dvhub.plant.EnergyDay
import capital.bikinibottom.dvhub.plant.EnergySlot
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.TariffPoint
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AXIS_DP
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.ChartLine
import capital.bikinibottom.dvhub.ui.design.EqualGrid
import capital.bikinibottom.dvhub.ui.design.LABEL_DP
import capital.bikinibottom.dvhub.ui.design.LineSample
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.chartTouch
import capital.bikinibottom.dvhub.ui.design.guide
import capital.bikinibottom.dvhub.ui.design.isLargeText
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.design.timeAxis
import capital.bikinibottom.dvhub.ui.design.valueAxis
import java.time.Duration
import java.time.Instant

/** Farben nur für dieses Diagramm samt Legende, in beiden Apps gleich und auf Kontrast geprüft. */
object PriceEnergyColors {
    // Ins Netz (blau) und aus dem Netz (rot) sind zwei Reihen. Das Warnrot der App liegt bei Farbfehlsichtigkeit zu
    // nah an Solar und Akku, deshalb ein eigener Ton derselben Familie (PriceEnergyColorTest).
    fun series(s: EnergySeries, isDark: Boolean): Color = when (s) {
        EnergySeries.SOLAR -> Color(if (isDark) 0xFFB99B10 else 0xFF967800)
        EnergySeries.HOME -> Color(if (isDark) 0xFFDA5E1C else 0xFF784100)
        EnergySeries.BATTERY -> Color(if (isDark) 0xFF0E957A else 0xFF017A5D)
        EnergySeries.GRID_IMPORT -> Color(if (isDark) 0xFFFF8B8B else 0xFFC31D41)
        EnergySeries.GRID_EXPORT -> Color(if (isDark) 0xFF4D8DEB else 0xFF3675EC)
    }

    fun exchange(isDark: Boolean) = if (isDark) Color(0xFF34DBFF) else Color(0xFF2A5089)
    fun imported(isDark: Boolean) = if (isDark) Color(0xFFFF7AC6) else Color(0xFFCE4791)
}

private val IMPORT_DASH = listOf(5f, 3f)

@Composable
fun PriceEnergyChart(
    points: List<TariffPoint>,
    energy: List<EnergySlot>,
    domain: ClosedRange<Instant>,
    now: Instant,
    selection: Instant?,
    height: Dp,
    modifier: Modifier = Modifier,
    select: (Instant?) -> Unit,
) {
    val c = Brand.colors
    val hasEnergy = EnergyDay.hasFlows(energy)
    val axis = remember(points, energy) {
        val ct = points.flatMap { listOfNotNull(it.exportCt, it.importCt) }
        val extent = EnergyDay.extentKw(energy)
        DualAxis.fit(
            ct = if (ct.isEmpty()) null else minOf(0.0, ct.min())..maxOf(0.0, ct.max()),
            kw = if (hasEnergy) -extent.downKw..extent.upKw else null,
        )
    }
    if (axis == null) {
        Text(tr("Noch keine Werte für diesen Tag."), modifier.padding(vertical = 24.dp), c.text2, style = MaterialTheme.typography.bodyMedium)
        return
    }
    val starts = remember(points, energy) { slotStarts(points, energy) }
    val measurer = rememberTextMeasurer()
    val label = MaterialTheme.typography.labelSmall.tabular.copy(color = c.text2)
    val nowLabel = MaterialTheme.typography.labelSmall.copy(color = c.now, fontWeight = FontWeight.Bold)
    val span = Duration.between(domain.start, domain.endInclusive).toMillis().coerceAtLeast(1)
    val right = if (hasEnergy) 26 else 0
    val reading = PriceEnergyReading(points, energy, selection ?: now, now).spoken(hasEnergy)
    fun step(by: Int): Boolean {
        val i = starts.indexOfLast { it <= (selection ?: now) }.coerceAtLeast(0)
        select(starts.getOrNull(i + by) ?: return false)
        return true
    }
    Column(modifier) {
        Row(Modifier.fillMaxWidth().clearAndSetSemantics {}, Arrangement.SpaceBetween) {
            for (unit in listOfNotNull("ct/kWh", "kW".takeIf { hasEnergy })) {
                Text(unit, color = c.text2, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
            }
        }
        Canvas(
            Modifier
                .fillMaxWidth()
                .height(height)
                .semantics {
                    contentDescription = if (hasEnergy) tr("Preise und Energie im Tagesverlauf") else tr("Preise im Tagesverlauf")
                    stateDescription = reading
                    customActions = listOf(
                        CustomAccessibilityAction(tr("Nächster Zeitabschnitt")) { step(1) },
                        CustomAccessibilityAction(tr("Voriger Zeitabschnitt")) { step(-1) },
                    )
                }
                .chartTouch(domain, rightDp = right) { at, tap -> select(if (tap) toggled(selection, at, starts) else at) },
        ) {
            val head = measurer.measure("0", nowLabel).size.height + 2.dp.toPx()
            val plot = Rect(AXIS_DP.dp.toPx(), head, size.width - right.dp.toPx(), size.height - LABEL_DP.dp.toPx())
            fun x(at: Instant) = plot.left + plot.width * (Duration.between(domain.start, at).toMillis().toFloat() / span)
            fun y(ct: Double) = plot.bottom - plot.height * ((ct - axis.minCt) / (axis.maxCt - axis.minCt)).toFloat()
            fun y(kw: Double, power: Unit) = y(axis.plot(kw))
            valueAxis(AxisTicks(axis.minCt, axis.maxCt, axis.ctStep), plot, measurer, label, c, ::y)
            if (hasEnergy) {
                // Dieselben Linien, rechts als kW. Unter null liegt eine Menge, kein Minus.
                val digits = AxisTicks(0.0, axis.kwStep, axis.kwStep).digits
                axis.ctTicks.zip(axis.kwTicks) { ct, kw ->
                    val text = measurer.measure(Format.number(kotlin.math.abs(kw), digits), label)
                    drawText(text, topLeft = Offset(plot.right + 5.dp.toPx(), y(ct) - text.size.height / 2f))
                }
            }
            timeAxis(domain, plot, measurer, label, c, MarketTime.zone, ::x, everyHours = 3)

            for (slot in energy) {
                val from = x(slot.start)
                val width = x(slot.end) - from
                for (bar in slot.bars) {
                    val a = y(bar.fromKw, Unit)
                    val b = y(bar.toKw, Unit)
                    val color = PriceEnergyColors.series(EnergySeries.of(bar.party, bar.isSource), c.isDark)
                    drawRect(color, Offset(from + width * 0.08f, minOf(a, b)), Size(width * 0.84f, kotlin.math.abs(a - b)))
                }
                // Schmaler Abstand zwischen den Teilen eines Stapels.
                for (bar in slot.bars) if (bar.fromKw != 0.0) {
                    val at = y(bar.fromKw, Unit)
                    drawLine(c.card, Offset(from, at), Offset(from + width, at), 1.dp.toPx())
                }
            }
            if (hasEnergy) drawLine(c.card, Offset(plot.left, y(0.0)), Offset(plot.right, y(0.0)), 3.dp.toPx())
            drawLine(c.text2.copy(alpha = 0.8f), Offset(plot.left, y(0.0)), Offset(plot.right, y(0.0)), 1.dp.toPx())
            val showsNow = now in domain
            // Der Saum der „jetzt“-Linie liegt unter den Preisen, sonst sähe er dort wie eine Datenlücke aus.
            if (showsNow && hasEnergy) drawLine(c.card, Offset(x(now), plot.top), Offset(x(now), plot.bottom), 4.dp.toPx())

            fun line(color: Color, dash: List<Float>?, value: (TariffPoint) -> Double?) {
                val path = Path()
                var end: Instant? = null
                for (p in points) {
                    val v = value(p) ?: continue
                    if (end == p.start) path.lineTo(x(p.start), y(v)) else path.moveTo(x(p.start), y(v))
                    path.lineTo(x(p.end), y(v))
                    end = p.end
                }
                drawPath(path, c.card, style = Stroke(5.dp.toPx(), join = StrokeJoin.Round))
                val effect = dash?.let { d -> PathEffect.dashPathEffect(FloatArray(d.size) { d[it].dp.toPx() }) }
                drawPath(path, color, style = Stroke(2.2.dp.toPx(), join = StrokeJoin.Round, pathEffect = effect))
            }
            line(PriceEnergyColors.exchange(c.isDark), null) { it.exportCt }
            line(PriceEnergyColors.imported(c.isDark), IMPORT_DASH) { it.importCt }

            if (showsNow) {
                drawLine(c.now, Offset(x(now), plot.top), Offset(x(now), plot.bottom), 1.5.dp.toPx())
                val text = measurer.measure(tr("jetzt"), nowLabel)
                val left = (x(now) - text.size.width / 2f).coerceIn(plot.left, plot.right - text.size.width)
                drawText(text, topLeft = Offset(left, 0f))
            }
            if (selection != null && selection in domain) guide(c.text, Offset(x(selection), plot.top), Offset(x(selection), plot.bottom))
        }
    }
}

/** Werte des gewählten, sonst des laufenden Abschnitts. Die Höhe bleibt beim Ablesen gleich. */
@Composable
fun PriceEnergyReadout(points: List<TariffPoint>, energy: List<EnergySlot>, at: Instant, now: Instant, modifier: Modifier = Modifier) {
    val c = Brand.colors
    val r = PriceEnergyReading(points, energy, at, now)
    val small = MaterialTheme.typography.bodySmall.tabular
    Column(
        modifier.clearAndSetSemantics { contentDescription = r.spoken(energy.isNotEmpty()) }, Arrangement.spacedBy(8.dp),
    ) {
        Text(r.title, color = c.text2, style = small)
        FlowRow(horizontalArrangement = Arrangement.spacedBy(14.dp)) {
            PriceValue(tr("Börse"), r.price?.exportCt, PriceEnergyColors.exchange(c.isDark), null)
            PriceValue(tr("Bezug"), r.price?.importCt, PriceEnergyColors.imported(c.isDark), IMPORT_DASH)
        }
        if (energy.isNotEmpty()) {
            EqualGrid(r.values, if (isLargeText()) 1 else 2) { v, cell ->
                Row(cell, Arrangement.spacedBy(6.dp)) {
                    LegendSwatch(PriceEnergyColors.series(v.series, c.isDark))
                    Column {
                        Text(v.name, color = c.text2, style = small)
                        Text(v.text, color = c.text, style = small)
                    }
                }
            }
        }
    }
}

@Composable
private fun PriceValue(name: String, ct: Double?, color: Color, dash: List<Float>?) {
    val c = Brand.colors
    Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
        LineSample(ChartLine(name, color, emptyList(), dash = dash))
        Text(name, color = c.text2, style = MaterialTheme.typography.bodySmall)
        MetricValue(Format.ct(ct), style = MaterialTheme.typography.bodyLarge, color = if ((ct ?: 0.0) < 0) c.red else c.text)
    }
}

/** Farbfeld der Legende. Der Rand in Textfarbe hebt es auf jeder Karte sicher ab; es wächst mit der Schrift. */
@Composable
private fun LegendSwatch(color: Color) {
    val size = 10.dp * LocalDensity.current.fontScale
    val shape = RoundedCornerShape(2.dp)
    Box(Modifier.padding(top = 3.dp).size(size).background(color, shape).border(1.dp, Brand.colors.text, shape))
}
