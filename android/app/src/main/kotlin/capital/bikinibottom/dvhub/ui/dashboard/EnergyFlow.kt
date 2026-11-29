// EnergyFlow.kt: Energiefluss mit Partikeln (wie EnergyFlowView.swift und dvhub-powerflow.js).
//
// PV oben, Haus links, Netz rechts, Akku unten, alles über die Mitte. Netz: + Bezug,
// − Einspeisung. Dichte und Tempo folgen der Leistung (FlowEdge in :plant), die Farbe der
// Quelle. Sind Animationen ausgeschaltet, zeigen Pfeile die Richtung.

package capital.bikinibottom.dvhub.ui.dashboard

import android.provider.Settings
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.BlendMode
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.FlowEdge
import capital.bikinibottom.dvhub.plant.FlowEdge.Node
import capital.bikinibottom.dvhub.plant.gridNetW
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Palette
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.tabular
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.atan2
import kotlin.math.cos
import kotlin.math.hypot
import kotlin.math.max
import kotlin.math.min
import kotlin.math.pow
import kotlin.math.sin
import kotlin.random.Random

/** Texte zum Kompakt-Status. Fehlt ein Zählerwert, steht „–“ statt einer halben Rechnung. */
object StatusText {
    fun battery(s: LiveStatus): String {
        val w = s.batteryPowerW ?: return Format.NONE
        return when {
            abs(w) < FlowEdge.IDLE_W -> tr("Ruhe")
            w > 0 -> tr("lädt %@", Format.power(w))
            else -> tr("entlädt %@", Format.power(w))
        }
    }

    fun gridCaption(s: LiveStatus): String {
        val net = s.gridNetW ?: return tr("kein Zähler")
        return when {
            abs(net) < FlowEdge.IDLE_W -> tr("ausgeglichen")
            net > 0 -> tr("Bezug")
            else -> tr("Einspeisung")
        }
    }

    /** „+1,2 kW“ bei Bezug, „−3,4 kW“ bei Einspeisung. */
    fun gridSigned(s: LiveStatus): String {
        val net = s.gridNetW ?: return Format.NONE
        val sign = if (abs(net) < FlowEdge.IDLE_W) "" else if (net > 0) "+" else "−"
        return sign + Format.power(net)
    }

    /** Der Fluss in Worten, für TalkBack. */
    fun summary(s: LiveStatus): String = listOf(
        tr("Erzeugung %@", Format.power(s.pvTotalW)),
        tr("Hausverbrauch %@", Format.power(s.loadW)),
        tr("Akku %@, %@", Format.percent(s.soc), battery(s)),
        tr("Netz: %@ %@", gridCaption(s), Format.power(s.gridNetW)),
    ).joinToString(". ")
}

private class NodeInfo(val title: String, val icon: ImageVector, val value: String, val caption: String)

private fun info(node: Node, s: LiveStatus): NodeInfo = when (node) {
    Node.PV -> NodeInfo(tr("PV"), Symbols.Solar, Format.power(s.pvTotalW), tr("Erzeugung"))
    Node.HOME -> NodeInfo(tr("Haus"), Symbols.Home, Format.power(s.loadW), tr("Verbrauch"))
    Node.GRID -> NodeInfo(tr("Netz"), Symbols.Grid, StatusText.gridSigned(s), StatusText.gridCaption(s))
    Node.BATTERY -> {
        val w = s.batteryPowerW
        val soc = Format.percent(s.soc)
        val caption = when {
            w == null -> soc
            abs(w) < FlowEdge.IDLE_W -> tr("Ruhe · %@", soc)
            w > 0 -> tr("lädt · %@", soc)
            else -> tr("entlädt · %@", soc)
        }
        NodeInfo(tr("Akku"), Symbols.Battery, Format.power(w), caption)
    }
}

internal fun Palette.of(node: Node): Color = when (node) {
    Node.PV -> pv
    Node.BATTERY -> battery
    Node.GRID -> grid
    Node.HOME -> home
}

/** Feste Eigenschaften je Partikel: Ändert sich die Leistung, springt nichts. */
private class Dust(r: Random) {
    val offset = r.nextDouble()
    val rank = r.nextDouble()
    val size = 0.9f + r.nextFloat() * 1.2f
    val sway = (r.nextFloat() - 0.5f) * 0.1f
    val wobble = r.nextDouble() * 2 * PI
}

private val dust = Random(0x00D0B5F1).let { r -> List(FlowEdge.MAX_PARTICLES * Node.entries.size) { Dust(r) } }

/** Die Phase läuft je Strecke weiter; mehr Leistung macht sie schneller, ohne Sprung. */
private class Phases {
    private val phase = DoubleArray(Node.entries.size)
    private var last = 0L

    operator fun get(node: Node) = phase[node.ordinal]

    fun advance(nanos: Long, edges: List<FlowEdge>) {
        val dt = if (last == 0L) 0.0 else ((nanos - last) / 1e9).coerceIn(0.0, 0.1)
        last = nanos
        for (e in edges) phase[e.node.ordinal] = (phase[e.node.ordinal] + dt * e.speed) % 1.0
    }
}

@Composable
internal fun animationsEnabled(): Boolean {
    val resolver = LocalContext.current.contentResolver
    return remember { Settings.Global.getFloat(resolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) > 0f }
}

@Composable
fun EnergyFlow(status: LiveStatus, modifier: Modifier = Modifier, onOpen: ((Node) -> Unit)? = null) {
    val c = Brand.colors
    val edges = remember(status) { FlowEdge.edges(status) }
    val current by rememberUpdatedState(edges)
    val animated = animationsEnabled()
    val phases = remember { Phases() }
    var frame by remember { mutableLongStateOf(0L) }
    if (animated) {
        LaunchedEffect(Unit) {
            while (true) withFrameNanos { now ->
                phases.advance(now, current)
                frame = now
            }
        }
    }
    // Feste Maße: Die Beschriftung wächst nur begrenzt mit, sonst liefe sie ineinander. Die Werte
    // stehen in den Karten darunter in voller Größe.
    val density = LocalDensity.current
    val limited = Density(density.density, min(density.fontScale, 1.3f))
    val spoken = StatusText.summary(status)
    CompositionLocalProvider(LocalDensity provides limited) {
        BoxWithConstraints(modifier.fillMaxWidth().semantics { contentDescription = spoken }.testTag("energyFlow")) {
            val r = (min(maxWidth.value, maxHeight.value) * 0.092f).coerceIn(24f, 36f).dp
            val w = maxWidth
            val h = maxHeight
            Canvas(Modifier.fillMaxSize()) {
                if (animated && frame < 0) return@Canvas // liest `frame`: je Bild neu zeichnen
                val hub = center
                val radius = r.toPx()
                for (e in edges) {
                    val from = when (e.node) {
                        Node.PV -> Offset(hub.x, radius + 6.dp.toPx())
                        Node.BATTERY -> Offset(hub.x, size.height - radius - 6.dp.toPx())
                        Node.HOME -> Offset(radius + 8.dp.toPx(), hub.y)
                        Node.GRID -> Offset(size.width - radius - 8.dp.toPx(), hub.y)
                    }
                    drawEdge(e, from, hub, radius, c, if (animated) phases[e.node] else null)
                }
            }
            Hub(Modifier.align(Alignment.Center), r * 0.64f)
            for (node in Node.entries) {
                val x = when (node) {
                    Node.HOME -> 8.dp
                    Node.GRID -> w - r * 2 - 8.dp
                    else -> w / 2 - r
                }
                val y = when (node) {
                    Node.PV -> 6.dp
                    Node.BATTERY -> h - r * 2 - 6.dp
                    else -> h / 2 - r
                }
                NodeCircle(node, status, edges.first { it.node == node }.active, r, Modifier.offset(x, y), onOpen)
                val labelX = when (node) {
                    Node.HOME -> 0.dp
                    Node.GRID -> w - LABEL_WIDTH
                    else -> w / 2 + r + 10.dp
                }
                // PV und Akku seitlich (die Leitung läuft senkrecht), Haus und Netz darunter.
                val labelY = if (node == Node.HOME || node == Node.GRID) y + r * 2 + 4.dp else y + r - 22.dp
                NodeLabel(node, status, Modifier.offset(labelX, labelY).width(LABEL_WIDTH))
            }
        }
    }
}

private val LABEL_WIDTH = 112.dp

@Composable
private fun Hub(modifier: Modifier, radius: Dp) {
    Box(
        modifier.size(radius * 2).background(Brand.colors.bg0, CircleShape).border(2.5.dp, Brand.aurora, CircleShape),
        Alignment.Center,
    ) { Icon(Symbols.Bolt, null, Modifier.size(radius), Brand.colors.yellow) }
}

@Composable
private fun NodeCircle(
    node: Node,
    status: LiveStatus,
    active: Boolean,
    r: Dp,
    modifier: Modifier,
    onOpen: ((Node) -> Unit)?,
) {
    val c = Brand.colors
    val color = c.of(node)
    val i = info(node, status)
    val spoken = "${i.title}, ${i.value}, ${i.caption}"
    val click = if (onOpen == null) Modifier else Modifier.clickable(
        onClickLabel = tr("Detailwerte zeigen"), role = Role.Button,
    ) { onOpen(node) }
    Box(
        modifier
            .size(r * 2)
            .clip(CircleShape)
            .background(c.card)
            .background(color.copy(alpha = if (active) 0.2f else 0.08f))
            .border(1.5.dp, color.copy(alpha = if (active) 0.9f else 0.35f), CircleShape)
            .then(click)
            .semantics { contentDescription = spoken }
            .testTag("flowNode.${node.name.lowercase()}"),
        Alignment.Center,
    ) {
        val soc = status.soc
        if (node == Node.BATTERY && soc != null) {
            Canvas(Modifier.fillMaxSize()) {
                val line = 3.5.dp.toPx()
                drawArc(
                    color, -90f, (360 * (soc / 100).coerceIn(0.0, 1.0)).toFloat(), false,
                    Offset(line, line), Size(size.width - 2 * line, size.height - 2 * line),
                    style = Stroke(line, cap = StrokeCap.Round),
                )
            }
        }
        Icon(i.icon, null, Modifier.size(r * 0.85f), color)
    }
}

/** Der Knoten trägt dieselben Werte schon als Beschreibung; TalkBack liest sie nur einmal. */
@Composable
private fun NodeLabel(node: Node, status: LiveStatus, modifier: Modifier) {
    val c = Brand.colors
    val i = info(node, status)
    val align = if (node == Node.GRID) TextAlign.End else TextAlign.Start
    // Keine feste Höhe: Bei großer Schrift würden sonst Unterlängen abgeschnitten.
    Column(modifier.clearAndSetSemantics {}) {
        Text(
            i.value, Modifier.fillMaxWidth(), c.text, textAlign = align, maxLines = 1,
            style = MaterialTheme.typography.titleMedium.tabular, fontWeight = FontWeight.SemiBold,
        )
        Text(
            i.caption, Modifier.fillMaxWidth(), c.text2, textAlign = align, maxLines = 1,
            style = MaterialTheme.typography.bodySmall,
        )
    }
}

private fun DrawScope.drawEdge(
    e: FlowEdge, from: Offset, hub: Offset, radius: Float, c: Palette, phase: Double?,
) {
    val full = hub - from
    val unit = full / max(1f, full.getDistance())
    val gap = 5.dp.toPx()
    val a = from + unit * (radius + gap)
    val b = hub - unit * (radius * 0.64f + gap)
    val color = c.of(e.node)
    if (!e.active) {
        val dash = PathEffect.dashPathEffect(floatArrayOf(2.dp.toPx(), 5.dp.toPx()))
        drawLine(c.dim.copy(alpha = 0.5f), a, b, 1.dp.toPx(), StrokeCap.Round, dash)
        return
    }
    drawLine(color.copy(alpha = if (c.isDark) 0.1f else 0.08f), a, b, 9.dp.toPx(), StrokeCap.Round)
    drawLine(color.copy(alpha = 0.35f), a, b, 1.2.dp.toPx(), StrokeCap.Round)
    if (phase == null) arrows(e, a, b, color) else particles(e, a, b, c, phase)
}

private fun DrawScope.arrows(e: FlowEdge, a: Offset, b: Offset, color: Color) {
    val d = b - a
    val angle = atan2(d.y, d.x) + if (e.towardHub) 0f else PI.toFloat()
    val arm = 7.dp.toPx()
    for (f in listOf(0.3f, 0.5f, 0.7f)) {
        val tip = a + d * f
        for (side in listOf(-0.75f, 0.75f)) {
            val back = angle + PI.toFloat() + side
            drawLine(color, tip, tip + Offset(cos(back) * arm, sin(back) * arm), 2.2.dp.toPx(), StrokeCap.Round)
        }
    }
}

private fun DrawScope.particles(e: FlowEdge, a: Offset, b: Offset, c: Palette, phase: Double) {
    val d = b - a
    val length = max(1f, hypot(d.x, d.y))
    val normal = Offset(-d.y / length, d.x / length)
    val px = 1.dp.toPx()
    val blend = if (c.isDark) BlendMode.Plus else BlendMode.SrcOver
    val core = if (c.isDark) Color.White else c.text
    // Auf kurzen Strecken weniger Partikel, sonst verklumpt der Strom.
    val count = max(4, (e.particleCount * min(1f, length / (120 * px))).toInt())
    val step = 0.008 + e.speed * 0.035
    val first = e.node.ordinal * FlowEdge.MAX_PARTICLES

    for (i in 0 until min(count, FlowEdge.MAX_PARTICLES)) {
        val p = dust[first + i]
        val along = (phase + p.offset) % 1.0
        // An den Enden weich ein- und ausblenden.
        val envelope = sin(PI * along).toFloat()
        val color = c.of(e.source(p.rank))
        val size = p.size * (0.6f + envelope * 0.6f) * px

        fun at(t: Double): Offset {
            val f = (if (e.towardHub) t else 1 - t).toFloat()
            return a + d * f + normal * (sin(t * PI * 8 + p.wobble).toFloat() * p.sway * length)
        }
        val head = at(along)
        drawCircle(color.copy(alpha = 0.06f), size * 2.6f, head, blendMode = blend)
        for (k in 1..4) {
            val back = along - k * step
            if (back <= 0) break
            val alpha = envelope * 0.9f * 0.62f.pow(k)
            drawCircle(color.copy(alpha = alpha), size * (1 - 0.12f * k), at(back), blendMode = blend)
        }
        drawCircle(color.copy(alpha = envelope * 0.9f), size, head, blendMode = blend)
        drawCircle(core.copy(alpha = envelope * if (c.isDark) 0.55f else 0.3f), size * 0.4f, head, blendMode = blend)
    }
}
