// DashboardScreen.kt: Überblick. Auf einem Bildschirm, was die Anlage tut, warum, und was als
// Nächstes kommt (wie DashboardView.swift). Verläufe und Details stehen eine Ebene tiefer.
//
// Der Energiefluss bekommt die Höhe, die die übrigen Karten lassen.

package capital.bikinibottom.dvhub.ui.dashboard

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.Connection
import capital.bikinibottom.dvhub.core.MarketState
import capital.bikinibottom.dvhub.core.MarketStore
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.core.SystemController
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.DayCourse
import capital.bikinibottom.dvhub.plant.DayEnergy
import capital.bikinibottom.dvhub.plant.EVState
import capital.bikinibottom.dvhub.plant.FlowEdge.Node
import capital.bikinibottom.dvhub.plant.MarketTime
import capital.bikinibottom.dvhub.plant.PlantSentence
import capital.bikinibottom.dvhub.plant.PlantSentence.Level
import capital.bikinibottom.dvhub.plant.PowerSample
import capital.bikinibottom.dvhub.plant.PriceGlance
import capital.bikinibottom.dvhub.plant.glance
import capital.bikinibottom.dvhub.plant.isPresent
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.Area
import capital.bikinibottom.dvhub.ui.KeepExtras
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.Chevron
import capital.bikinibottom.dvhub.ui.design.Dot
import capital.bikinibottom.dvhub.ui.design.EmptyState
import capital.bikinibottom.dvhub.ui.design.EqualGrid
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.Hairline
import capital.bikinibottom.dvhub.ui.design.LocalViewportHeight
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.figureColumns
import capital.bikinibottom.dvhub.ui.design.tabular
import capital.bikinibottom.dvhub.ui.plan.PlanStepsCard
import capital.bikinibottom.dvhub.ui.rememberNow
import java.time.Instant
import java.time.ZoneId

private val GAP = 10.dp

@Composable
fun DashboardScreen(
    controller: SystemController,
    state: PlantUiState,
    store: MarketStore,
    market: MarketState,
    padding: PaddingValues,
    open: (Area) -> Unit,
    onRepair: () -> Unit,
) {
    KeepExtras(controller, state.isOnline)
    val now by rememberNow()
    // Börsenpreise als Ersatz, wenn die Anlage keinen eigenen Tarif kennt.
    LaunchedEffect(market.source, MarketTime.key(now)) { store.refresh() }
    val zone = ZoneId.systemDefault()
    AuroraPage(padding, spacing = GAP) { wide ->
        val connection = state.connection
        if (connection is Connection.Offline && connection.repair) {
            // Hier hilft kein Warten: erklären und genau einen Weg anbieten.
            NoticeBanner(connection.message, icon = Symbols.Lock, tint = Brand.colors.red) {
                TextButton(onRepair, Modifier.testTag("repair")) { Text(tr("Neu koppeln")) }
            }
        }
        val status = state.displayStatus
        val viewport = LocalViewportHeight.current
        when {
            status == null -> {
                StatusCard(state, now, zone) { open(Area.STATE) }
                GlassCard {
                    EmptyState(
                        tr("Noch keine Werte"), Symbols.Dashboard,
                        text = tr("Sobald die Anlage antwortet, erscheinen hier die Live-Werte."),
                    )
                }
            }
            wide -> {
                StatusCard(state, now, zone) { open(Area.STATE) }
                Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(14.dp)) {
                    Column(Modifier.weight(1f), Arrangement.spacedBy(GAP)) {
                        FlowCard(status, Modifier.height((viewport * 0.42f).coerceIn(260.dp, 420.dp)), open)
                        CourseCard(state, now, zone, height = (viewport * 0.28f).coerceIn(150.dp, 300.dp))
                    }
                    Column(Modifier.weight(1f), Arrangement.spacedBy(GAP)) {
                        TodayCard(state, now, zone, open)
                        LinksCard(state, market, now, zone, open)
                        PlanStepsCard(state, now, zone, limit = 4, openPlan = { open(Area.PLAN) })
                    }
                }
            }
            else -> FillLayout(
                viewport, GAP,
                // Darunter stießen die Beschriftungen von Akku und Netz zusammen; dann rollt die Seite lieber.
                middle = (if (LocalDensity.current.fontScale > 1.15f) 290.dp else 270.dp)..360.dp,
                top = { StatusCard(state, now, zone) { open(Area.STATE) } },
                flow = { FlowCard(status, Modifier.fillMaxHeight(), open) },
                bottom = {
                    Column(verticalArrangement = Arrangement.spacedBy(GAP)) {
                        TodayCard(state, now, zone, open)
                        LinksCard(state, market, now, zone, open)
                    }
                },
            )
        }
    }
}

/** Drei Teile untereinander; der mittlere füllt, was von `viewport` übrig bleibt, in den Grenzen `middle`. */
@Composable
private fun FillLayout(
    viewport: Dp,
    gap: Dp,
    middle: ClosedRange<Dp>,
    top: @Composable () -> Unit,
    flow: @Composable () -> Unit,
    bottom: @Composable () -> Unit,
) {
    Layout(listOf({ Box { top() } }, { Box { flow() } }, { Box { bottom() } })) { (first, second, third), constraints ->
        val free = Constraints(constraints.maxWidth, constraints.maxWidth)
        val space = gap.roundToPx()
        val above = first.single().measure(free)
        val below = third.single().measure(free)
        val rest = viewport.roundToPx() - above.height - below.height - 2 * space
        val height = rest.coerceIn(middle.start.roundToPx(), middle.endInclusive.roundToPx())
        val between = second.single().measure(Constraints.fixed(constraints.maxWidth, height))
        layout(constraints.maxWidth, above.height + height + below.height + 2 * space) {
            above.place(0, 0)
            between.place(0, above.height + space)
            below.place(0, above.height + height + 2 * space)
        }
    }
}

// ── Statussatz ──────────────────────────────────────────────────────────────

fun plantSentence(state: PlantUiState, now: Instant, zone: ZoneId): PlantSentence {
    // Ein alter voller Status nennt womöglich den Grund einer Vorgabe, die nicht mehr gilt.
    val fresh = state.detailIsFresh(now)
    return PlantSentence.make(
        PlantSentence.Input(
            status = state.displayStatus,
            statusAt = state.displayAt,
            online = state.isOnline,
            connecting = state.connection == Connection.Connecting || state.connection == Connection.Idle,
            detail = state.detail.takeIf { fresh },
            schedule = if (fresh && state.extras.planAnswered) state.schedule(now) else null,
            plan = state.extras.plan,
        ),
        now, zone,
    )
}

@Composable
private fun StatusCard(state: PlantUiState, now: Instant, zone: ZoneId, open: () -> Unit) {
    val c = Brand.colors
    val s = plantSentence(state, now, zone)
    val (icon, tint) = when (s.level) {
        Level.EMERGENCY_STOP -> Symbols.Stop to c.red
        Level.ALARM -> Symbols.Bell to c.red
        Level.NO_CONNECTION -> Symbols.NoLink to c.orange
        Level.FROZEN -> Symbols.Frozen to c.orange
        Level.LIMITED -> Symbols.ArrowDown to c.orange
        Level.NORMAL -> Symbols.Check to c.green
    }
    GlassCard(
        Modifier.testTag("statusSentence"), tint = tint, padding = 12.dp,
        onClick = open, onClickLabel = tr("Zustand und Meldungen zeigen"),
    ) {
        Row(
            Modifier.clearAndSetSemantics { contentDescription = s.spoken },
            Arrangement.spacedBy(10.dp),
        ) {
            Icon(icon, null, Modifier.size(22.dp), tint)
            Column(Modifier.weight(1f), Arrangement.spacedBy(2.dp)) {
                Text(s.headline, color = c.text, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
                val line = listOfNotNull(s.reason, s.next).joinToString(" · ")
                if (line.isNotEmpty()) Text(line, color = c.text2, style = MaterialTheme.typography.bodySmall)
            }
            Chevron(Modifier.padding(top = 4.dp))
        }
    }
}

@Composable
private fun FlowCard(s: LiveStatus, modifier: Modifier, open: (Area) -> Unit) {
    GlassCard(modifier, tint = Brand.colors.cyan, padding = 10.dp) {
        EnergyFlow(s, Modifier.fillMaxSize()) { node ->
            open(
                when (node) {
                    Node.PV -> Area.PV
                    Node.BATTERY -> Area.BATTERY
                    Node.GRID -> Area.GRID
                    Node.HOME -> Area.HOME
                },
            )
        }
    }
}

@Composable
private fun CourseCard(state: PlantUiState, now: Instant, zone: ZoneId, height: Dp) {
    PowerCourseCard(
        tr("Tagesverlauf"), state.extras, now, zone, height = height, modifier = Modifier.testTag("dayCourse"),
        tint = Brand.colors.pv,
        series = listOf(
            Course(tr("PV"), DayCourse.PV, Brand.colors.pv, area = true),
            Course(tr("Haus"), state.extras.loadKey(now.atZone(zone).toLocalDate()), Brand.colors.home),
            Course(tr("Bezug"), DayCourse.IMPORT, Brand.colors.red),
            Course(tr("Einspeisung"), DayCourse.EXPORT, Brand.colors.cyan),
        ),
    )
}

// ── Heute ───────────────────────────────────────────────────────────────────

private class Amount(val area: Area, val title: String, val tint: Color, val kwh: Double?, val tag: String)

@Composable
private fun TodayCard(state: PlantUiState, now: Instant, zone: ZoneId, open: (Area) -> Unit) {
    val c = Brand.colors
    val money = state.detail?.today(now)
    val net = money?.netEur
    val tint = if (net == null || net >= 0) c.money else c.red
    val today = now.atZone(zone).toLocalDate()
    // Dieselbe Zahl wie in der Historie. Solange sie fehlt, aus dem Verlauf (5-Minuten-Mittel).
    fun energy(counted: Double?, key: String): Double? = counted
        ?: DayEnergy.from(state.extras.course(key, today).map { PowerSample(it.at, it.value) })?.kwh

    GlassCard(tint = tint, padding = 0.dp) {
        val spoken = tr(
            "Heute %@ netto, Einnahmen %@, Netzbezug %@",
            Format.euro(net), Format.euro(money?.revenueEur), Format.euro(money?.costEur),
        )
        Column(
            Modifier
                .fillMaxWidth()
                .clickable(onClickLabel = tr("Erlöse und Kosten zeigen"), role = Role.Button) { open(Area.MONEY) }
                .padding(start = 12.dp, end = 12.dp, top = 12.dp, bottom = 6.dp)
                .clearAndSetSemantics { contentDescription = spoken }
                .testTag("moneyCard"),
        ) {
            Row(Modifier.fillMaxWidth(), Arrangement.SpaceBetween, Alignment.CenterVertically) {
                Eyebrow(tr("Heute"), icon = Symbols.Euro, tint = tint)
                Chevron()
            }
            FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
                MetricValue(
                    Format.signedEuro(net), style = MaterialTheme.typography.headlineSmall,
                    color = if (net == null) c.text else tint,
                )
                Text(
                    if (net == null && money?.revenueEur == null) tr("kein Zählerwert")
                    else tr("ein %@ · aus %@", Format.euro(money.revenueEur), Format.euro(money.costEur)),
                    Modifier.padding(top = 8.dp), c.text2, style = MaterialTheme.typography.bodyMedium.tabular,
                )
            }
        }
        Column(Modifier.padding(horizontal = 12.dp)) { Hairline() }
        val amounts = listOf(
            Amount(Area.PV, tr("Erzeugt"), c.pv, energy(state.extras.pvKwh(now), DayCourse.PV), "pvToday"),
            Amount(Area.HOME, tr("Verbraucht"), c.home, energy(state.extras.loadKwh(now), state.extras.loadKey(today)), "loadToday"),
            Amount(Area.GRID, tr("Bezug"), c.red, money?.importKwh, "importToday"),
            Amount(Area.GRID, tr("Eingespeist"), c.grid, money?.exportKwh, "exportToday"),
        )
        // Schmale Ränder: Auch bei 320 dp Kartenbreite passt „Eingespeist“ ganz hin.
        Column(Modifier.padding(horizontal = 8.dp, vertical = 4.dp)) {
            EqualGrid(amounts, figureColumns(), spacing = 0.dp) { a, modifier ->
                Column(
                    modifier
                        .clickable(onClickLabel = tr("Detailwerte zeigen"), role = Role.Button) { open(a.area) }
                        .semantics(mergeDescendants = true) {}
                        .heightIn(min = 48.dp)
                        .padding(start = 4.dp, top = 6.dp, bottom = 6.dp)
                        .testTag(a.tag),
                    Arrangement.Center,
                ) {
                    LegendText(a.title, a.tint)
                    MetricValue(Format.energy(a.kwh), style = MaterialTheme.typography.bodyMedium)
                }
            }
        }
    }
}

@Composable
fun LegendText(text: String, tint: Color) {
    Row(horizontalArrangement = Arrangement.spacedBy(4.dp), verticalAlignment = Alignment.CenterVertically) {
        Dot(tint)
        Text(text, color = Brand.colors.text2, style = MaterialTheme.typography.labelSmall, maxLines = 1)
    }
}

// ── Preis, E-Auto, Not-Halt ─────────────────────────────────────────────────

@Composable
private fun LinksCard(state: PlantUiState, market: MarketState, now: Instant, zone: ZoneId, open: (Area) -> Unit) {
    val c = Brand.colors
    val glance = PriceGlance.make(state.detail?.prices.orEmpty(), market.upcoming(now), now)
    val ev = state.extras.ev(now)?.takeIf(EVState::isPresent)
    val stop: @Composable (Modifier) -> Unit = { modifier ->
        LinkRow(
            tr("Not-Halt"), tr("aktiv").takeIf { state.displayStatus?.emergencyStop == true }, Symbols.Stop, c.red,
            modifier.testTag("controlRow"),
        ) { open(Area.CONTROL) }
    }
    GlassCard(padding = 0.dp) {
        LinkRow(
            when {
                glance == null -> tr("Strompreis –")
                glance.isImport -> tr("Strompreis %@", Format.ct(glance.nowCt))
                else -> tr("Börsenpreis %@", Format.ct(glance.nowCt))
            },
            glance?.let { cheapText(it, now, zone) }, Symbols.Bolt, c.blue, Modifier.testTag("priceRow"),
        ) { open(Area.MARKET) }
        if (ev != null || state.canControl) Column(Modifier.padding(horizontal = 12.dp)) { Hairline() }
        // E-Auto und Not-Halt teilen sich eine Zeile; bei großer Schrift stehen sie untereinander.
        if (figureColumns() < 4) {
            if (ev != null) EvRow(ev, Modifier) { open(Area.EV) }
            if (state.canControl) stop(Modifier)
        } else {
            Row(Modifier.fillMaxWidth().height(IntrinsicSize.Min), verticalAlignment = Alignment.CenterVertically) {
                if (ev != null) EvRow(ev, Modifier.weight(1f)) { open(Area.EV) }
                if (ev != null && state.canControl) {
                    Box(Modifier.padding(vertical = 8.dp).width(1.dp).fillMaxHeight().background(c.hairline))
                }
                if (state.canControl) stop(if (ev == null) Modifier.weight(1f) else Modifier.width(IntrinsicSize.Max))
            }
        }
    }
}

fun cheapText(p: PriceGlance, now: Instant, zone: ZoneId): String? {
    val w = p.cheap ?: return null
    val average = Format.ct(w.averageCt)
    if (p.isCheapNow(now)) return tr("günstig bis %@ · ⌀ %@", Format.time(w.end, zone), average)
    val hours = "${Format.time(w.start, zone)}–${Format.time(w.end, zone)}"
    val tomorrow = w.start.atZone(zone).toLocalDate() == now.atZone(zone).toLocalDate().plusDays(1)
    return if (tomorrow) tr("günstig morgen %@ · ⌀ %@", hours, average) else tr("günstig %@ · ⌀ %@", hours, average)
}

@Composable
private fun EvRow(ev: EVState, modifier: Modifier, onClick: () -> Unit) {
    val name = ev.vehicle.title?.takeIf { it.isNotEmpty() } ?: tr("E-Auto")
    LinkRow("$name ${Format.percent(ev.vehicle.socPct)}", ev.glance, Symbols.Car, Brand.colors.green, modifier.testTag("evRow"), onClick)
}

/** Eine Zeile mit Symbol; mit `onClick` führt sie zu ihrer Seite. */
@Composable
private fun LinkRow(
    title: String,
    detail: String?,
    icon: ImageVector,
    tint: Color,
    modifier: Modifier = Modifier,
    onClick: (() -> Unit)? = null,
) {
    val click = if (onClick == null) Modifier else Modifier.clickable(role = Role.Button, onClick = onClick)
    Row(
        modifier
            .then(click)
            .semantics(mergeDescendants = true) {}
            .heightIn(min = 48.dp)
            .padding(horizontal = 12.dp, vertical = 5.dp),
        Arrangement.spacedBy(10.dp),
        Alignment.CenterVertically,
    ) {
        Icon(icon, null, Modifier.size(20.dp), tint)
        Column {
            Text(title, color = Brand.colors.text, style = MaterialTheme.typography.bodyMedium.tabular, fontWeight = FontWeight.SemiBold)
            if (detail != null) Text(detail, color = Brand.colors.text2, style = MaterialTheme.typography.bodySmall.tabular)
        }
    }
}

// ── Verbindung ──────────────────────────────────────────────────────────────

@Composable
private fun connectionLook(connection: Connection): Pair<String, Color> {
    val c = Brand.colors
    return when (connection) {
        Connection.Idle -> tr("Getrennt") to c.yellow
        Connection.Connecting -> tr("Verbinde …") to c.yellow
        is Connection.Online -> when (connection.route) {
            LinkRoute.Kind.DEMO -> tr("Demo läuft – im Gerät, ohne Netz") to c.violet
            LinkRoute.Kind.LAN -> tr("Verbunden im Heimnetz") to c.green
            LinkRoute.Kind.RELAY -> tr("Verbunden über Relay") to c.green
        }
        is Connection.BoxOffline ->
            (if (connection.route == LinkRoute.Kind.LAN) tr("Anlage antwortet nicht (Heimnetz)")
            else tr("Anlage nicht mit dem Relay verbunden")) to c.orange
        is Connection.Offline -> tr("Keine Verbindung") to c.red
    }
}

/** Verbindung als schlichte Zeile, auf dem Überblick mit der Uhrzeit der Werte. */
@Composable
fun ConnectionLine(state: PlantUiState, modifier: Modifier = Modifier) {
    val (text, tint) = connectionLook(state.connection)
    Row(
        modifier.semantics(mergeDescendants = true) {}.testTag("connectionState"),
        Arrangement.spacedBy(6.dp),
        Alignment.CenterVertically,
    ) {
        Dot(tint)
        val at = state.displayAt?.let { at ->
            val zone = ZoneId.systemDefault()
            if (at.atZone(zone).toLocalDate() == Instant.now().atZone(zone).toLocalDate()) Format.time(at) else Format.dateTime(at)
        }
        Text(
            listOfNotNull(text, at).joinToString(" · "), color = Brand.colors.text2,
            style = MaterialTheme.typography.bodySmall.tabular,
        )
    }
}
