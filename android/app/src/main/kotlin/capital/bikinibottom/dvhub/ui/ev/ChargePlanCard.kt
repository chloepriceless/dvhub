// ChargePlanCard.kt: „Ladeplan von EOS“. Wann das Auto lädt, mit welcher Leistung und wie voll es
// zur Abfahrt ist. Wie ChargePlanCard.swift; Zustände: ios/docs/ANSICHTEN.md.

package capital.bikinibottom.dvhub.ui.ev

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.AxisTicks
import capital.bikinibottom.dvhub.plant.ChargePlan
import capital.bikinibottom.dvhub.plant.ChargePlanState
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AXIS_DP
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.IconLine
import capital.bikinibottom.dvhub.ui.design.LABEL_DP
import capital.bikinibottom.dvhub.ui.design.Rows
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import capital.bikinibottom.dvhub.ui.design.chartTouch
import capital.bikinibottom.dvhub.ui.design.guide
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.design.timeAxis
import capital.bikinibottom.dvhub.ui.design.valueAxis
import java.time.Duration
import java.time.Instant
import java.time.ZoneId
import kotlin.math.ceil

@Composable
fun ChargePlanCard(ev: EVState, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    GlassCard(Modifier.testTag("ev.plan"), tint = c.violet) {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Eyebrow(tr("Ladeplan von EOS"), icon = Symbols.Plan, tint = c.violet)
            val (text, icon) = when (val state = ev.chargePlanState(now)) {
                is ChargePlanState.Plan -> {
                    PlanContent(ev, state.plan, now, zone)
                    return@Column
                }
                ChargePlanState.Unreliable -> tr(
                    "Der Plan passt nicht zur Ankunft des Autos und ist deshalb nicht verlässlich. Ladezeiten erscheinen " +
                        "wieder, sobald EOS einen passenden Plan hat.",
                ) to Symbols.Warning
                ChargePlanState.NotPlanned -> tr("EOS plant das Auto nicht mit. Einschalten lässt sich das unten unter „Planung“.") to Symbols.Info
                is ChargePlanState.Blocked -> tr("EOS kann noch nicht vorplanen: %@", state.reason) to Symbols.Warning
                ChargePlanState.WaitingForPlug -> tr("Wartet aufs Anstecken. Danach plant EOS das Laden neu.") to Symbols.Plug
                is ChargePlanState.NotRegistered ->
                    tr("EOS plant das Auto gerade nicht: %@", state.reason ?: tr("kein Ladestand bekannt")) to Symbols.Warning
                is ChargePlanState.NoPlan ->
                    (state.error?.let { tr("Noch kein Plan: %@", it) } ?: tr("EOS hat noch keinen Plan für das Auto.")) to Symbols.Clock
            }
            Note(text, icon)
        }
    }
}

@Composable
private fun Note(text: String, icon: ImageVector) =
    IconLine(text, icon, Brand.colors.text2, Modifier.testTag("ev.planState"))

private fun ChargePlan.Slot.end(plan: ChargePlan): Instant = start.plusMillis((plan.slotMinutes * 60_000).toLong())
private fun hours(a: Instant, b: Instant) = Duration.between(a, b).toMillis() / 3_600_000.0

@Composable
private fun PlanContent(ev: EVState, plan: ChargePlan, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    var selection by remember { mutableStateOf<Instant?>(null) }
    val departure = ev.nextDeparture
    val steps = plan.steps.filter { it.end > now && (departure == null || it.start < departure) }
    Summary(ev, plan, steps, now, zone)
    if (plan.slots.size > 1) {
        Readout(plan, selection ?: now, now, zone)
        Row(Modifier.fillMaxWidth().clearAndSetSemantics {}, Arrangement.SpaceBetween) {
            for (unit in listOf("kW", tr("Ladestand"))) Text(unit, color = c.text2, style = MaterialTheme.typography.labelSmall, fontWeight = FontWeight.SemiBold)
        }
        PlanChart(ev, plan, now, zone, selection) { selection = it }
    }
    if (steps.isEmpty()) {
        Note(tr("Bis zur Abfahrt plant EOS kein weiteres Laden."), Symbols.Check)
    } else {
        Column(Modifier.testTag("ev.planSteps")) {
            Rows(steps.map { s ->
                {
                    val running = s.start <= now
                    ValueRow(
                        if (running) tr("Jetzt bis %@", evWhen(s.end, now, zone, inSentence = true))
                        else "${evWhen(s.start, now, zone)}–${Format.time(s.end, zone)}",
                        Format.power(s.powerW), tint = c.green.takeIf { running },
                        hint = tr("%@ in dieser Zeit", Format.energy(s.powerW / 1000 * hours(s.start, s.end))),
                    )
                }
            })
        }
    }
    plan.generatedAt?.let {
        Text(tr("Plan gerechnet: %@", Format.dateTime(it, now, zone)), color = c.text2, style = MaterialTheme.typography.bodySmall)
    }
}

@Composable
private fun Summary(ev: EVState, plan: ChargePlan, steps: List<ChargePlan.Step>, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    fun at(t: Instant) = evWhen(t, now, zone, inSentence = true)
    Column(Modifier.semantics(mergeDescendants = true) {}.testTag("ev.planSummary"), Arrangement.spacedBy(4.dp)) {
        steps.firstOrNull()?.let {
            Text(
                if (it.start <= now) tr("Lädt laut Plan jetzt") else tr("Lädt %@", at(it.start)),
                style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold,
            )
            if (plan.energyKwh != null) Text(tr("%@ bis zur Abfahrt", Format.energy(plan.energyKwh)), color = c.text2, style = MaterialTheme.typography.bodyMedium)
        }
        val target = ev.nextTargetSocPct
        val reached = plan.targetReachedAt
        val soc = plan.socAtDeparture
        if (target != null && ev.nextDeparture != null) {
            if (reached != null) {
                IconLine(
                    if (reached <= now) tr("Ziel %@ ist schon erreicht", Format.percent(target)) else tr("%@ ab %@", Format.percent(target), at(reached)),
                    Symbols.Check, c.green,
                )
            } else if (soc != null && soc < target) {
                IconLine(tr("Nur %@ zur Abfahrt statt %@", Format.percent(soc), Format.percent(target)), Symbols.Warning, c.orange)
            }
        }
        ev.arrivalAt?.takeIf { ev.vehicle.plugged != true && it > now }?.let { IconLine(tr("Ankunft %@", at(it)), Symbols.Home, c.text2) }
        ev.nextDeparture?.let { IconLine(tr("Abfahrt %@", at(it)), Symbols.Car, c.text2) }
    }
}

@Composable
private fun Readout(plan: ChargePlan, at: Instant, now: Instant, zone: ZoneId) {
    val c = Brand.colors
    val slot = plan.slots.firstOrNull { at >= it.start && at < it.end(plan) }
    val style = MaterialTheme.typography.bodySmall.tabular
    FlowRow(
        Modifier.fillMaxWidth().semantics(mergeDescendants = true) {}.testTag("ev.planReadout"), Arrangement.spacedBy(12.dp),
    ) {
        if (slot == null) {
            Text(tr("Für diese Zeit gibt es keinen Plan."), color = c.text2, style = style)
            return@FlowRow
        }
        Text("${evWhen(slot.start, now, zone)}–${Format.time(slot.end(plan), zone)}", color = c.text2, style = style)
        val kw = slot.powerW?.let { it / 1000 }
        Text(kw?.let { "${Format.number(it)} kW · ${Format.number(it * plan.slotMinutes / 60, 2)} kWh" } ?: Format.NONE, style = style)
        Text(Format.percent(slot.socPct), color = c.green, style = style)
    }
}

/** Links kW (Balken), rechts der Ladestand (Linie). 100 % liegt auf der Höhe der größten Leistung. */
@Composable
private fun PlanChart(ev: EVState, plan: ChargePlan, now: Instant, zone: ZoneId, selection: Instant?, select: (Instant) -> Unit) {
    val c = Brand.colors
    val domain = plan.slots.first().start..plan.slots.last().end(plan)
    val top = maxOf(1.0, ceil(maxOf(ev.maxChargeW ?: 0.0, plan.slots.maxOf { it.powerW ?: 0.0 }) / 1000))
    val axis = AxisTicks(0.0, top, top / 2)
    val measurer = rememberTextMeasurer()
    val label = MaterialTheme.typography.labelSmall.tabular.copy(color = c.text2)
    // „100 %“ braucht bei großer Schrift mehr Platz.
    val right = (38 * LocalDensity.current.fontScale.coerceIn(1f, 2f)).toInt()
    val spoken = tr("Geplantes Laden: Leistung und Ladestand") + ". " +
        plan.steps.joinToString(". ") { "${evWhen(it.start, now, zone)}–${Format.time(it.end, zone)} ${Format.power(it.powerW)}" }
    Canvas(
        Modifier.fillMaxWidth().height(180.dp).semantics { contentDescription = spoken }.testTag("ev.planChart")
            .chartTouch(domain, rightDp = right) { at, _ -> select(at) },
    ) {
        val plot = Rect(AXIS_DP.dp.toPx(), 8.dp.toPx(), size.width - right.dp.toPx(), size.height - LABEL_DP.dp.toPx())
        val span = Duration.between(domain.start, domain.endInclusive).toMillis()
        fun x(at: Instant) = plot.left + plot.width * (Duration.between(domain.start, at).toMillis().toFloat() / span)
        fun y(kw: Double) = plot.bottom - plot.height * (kw / top).toFloat()
        fun soc(pct: Double) = plot.bottom - plot.height * (pct / 100).toFloat()
        valueAxis(axis, plot, measurer, label, c, ::y)
        for (pct in listOf(0.0, 50.0, 100.0)) {
            val text = measurer.measure(Format.percent(pct), label)
            drawText(text, topLeft = Offset(plot.right + 4.dp.toPx(), (soc(pct) - text.size.height / 2f).coerceAtLeast(0f)))
        }
        timeAxis(domain, plot, measurer, label, c, zone, ::x)
        for (s in plan.slots) {
            val kw = (s.powerW ?: 0.0) / 1000
            if (kw <= 0) continue
            drawRect(c.violet.copy(alpha = 0.65f), Offset(x(s.start), y(kw)), Size((x(s.end(plan)) - x(s.start)) * 0.94f, plot.bottom - y(kw)))
        }
        // Ein fehlender Ladestand trennt die Linie.
        val path = Path()
        var end: Instant? = null
        for (s in plan.slots) {
            val pct = s.socPct ?: continue
            if (end == s.start) path.lineTo(x(s.start), soc(pct)) else path.moveTo(x(s.start), soc(pct))
            end = s.end(plan)
        }
        drawPath(path, c.green, style = Stroke(2.2.dp.toPx(), join = StrokeJoin.Round))
        val dash = PathEffect.dashPathEffect(floatArrayOf(5.dp.toPx(), 3.dp.toPx()))
        ev.nextTargetSocPct?.let { target ->
            drawLine(c.green.copy(alpha = 0.8f), Offset(plot.left, soc(target)), Offset(plot.right, soc(target)), 1.dp.toPx(), pathEffect = dash)
            val text = measurer.measure(tr("Ziel"), label)
            val above = soc(target) - text.size.height
            drawText(text, topLeft = Offset(plot.left + 4.dp.toPx(), if (above >= 0) above else soc(target)))
        }
        ev.nextDeparture?.takeIf { it > domain.start && it < domain.endInclusive }?.let {
            drawLine(c.orange, Offset(x(it), plot.top), Offset(x(it), plot.bottom), 1.5.dp.toPx(), pathEffect = dash)
            val text = measurer.measure(tr("Abfahrt"), label.copy(color = c.orange))
            val left = x(it) + 4.dp.toPx()
            drawText(text, topLeft = Offset(if (left + text.size.width > plot.right) x(it) - text.size.width - 4.dp.toPx() else left, plot.bottom - text.size.height))
        }
        if (now in domain) drawLine(c.now, Offset(x(now), plot.top), Offset(x(now), plot.bottom), 1.5.dp.toPx())
        if (selection != null && selection in domain) guide(c.text, Offset(x(selection), plot.top), Offset(x(selection), plot.bottom))
    }
}
