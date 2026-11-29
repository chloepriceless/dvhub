// DashboardScreen.kt: Leitstand. Der Energiefluss zeigt, was jetzt fließt.

package capital.bikinibottom.dvhub.ui.dashboard

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import capital.bikinibottom.dvhub.core.Connection
import capital.bikinibottom.dvhub.core.PlantUiState
import capital.bikinibottom.dvhub.link.LinkRoute
import capital.bikinibottom.dvhub.link.LiveStatus
import capital.bikinibottom.dvhub.link.MailboxEvent
import capital.bikinibottom.dvhub.link.tr
import capital.bikinibottom.dvhub.plant.StatusDetail.DayCosts
import capital.bikinibottom.dvhub.shared.Format
import capital.bikinibottom.dvhub.ui.design.AuroraPage
import capital.bikinibottom.dvhub.ui.design.Brand
import capital.bikinibottom.dvhub.ui.design.CardGrid
import capital.bikinibottom.dvhub.ui.design.EmptyState
import capital.bikinibottom.dvhub.ui.design.Eyebrow
import capital.bikinibottom.dvhub.ui.design.GlassCard
import capital.bikinibottom.dvhub.ui.design.MetricValue
import capital.bikinibottom.dvhub.ui.design.NoticeBanner
import capital.bikinibottom.dvhub.ui.design.Symbols
import capital.bikinibottom.dvhub.ui.design.ValueRow
import java.time.Instant
import kotlin.math.abs

@Composable
fun DashboardScreen(
    state: PlantUiState,
    padding: PaddingValues,
    onRepair: () -> Unit,
    now: Instant = Instant.now(),
) {
    AuroraPage(padding) { wide ->
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            ConnectionBadge(state.connection)
            state.displayAt?.let {
                Text(
                    tr("Stand %@", Format.dateTime(it)),
                    Modifier.padding(vertical = 7.dp),
                    color = Brand.colors.dim,
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
        StaleNotice(state, onRepair)
        val status = state.displayStatus
        if (status == null) {
            GlassCard {
                if (state.isOnline) {
                    Row(
                        Modifier.fillMaxWidth().padding(vertical = 48.dp),
                        Arrangement.spacedBy(14.dp, Alignment.CenterHorizontally),
                        Alignment.CenterVertically,
                    ) {
                        CircularProgressIndicator(Modifier.size(24.dp))
                        Text(tr("Werte werden geladen …"), style = MaterialTheme.typography.titleMedium)
                    }
                } else {
                    EmptyState(
                        tr("Noch keine Werte"), Symbols.Dashboard,
                        text = tr("Sobald die Anlage antwortet, erscheinen hier die Live-Werte."),
                    )
                }
            }
        } else {
            CardGrid(
                wide,
                buildList {
                    add { m -> FlowCard(status, m) }
                    add { m ->
                        Column(m, Arrangement.spacedBy(14.dp)) {
                            MoneyCard(state.detail?.today(now), loading = state.isOnline && state.detail == null)
                            StateCard(status)
                        }
                    }
                    if (state.mailbox.events.isNotEmpty()) add { m -> EventsCard(state.mailbox.events.take(4), m) }
                },
            )
        }
    }
}

@Composable
private fun StaleNotice(state: PlantUiState, onRepair: () -> Unit) {
    val connection = state.connection
    if (connection is Connection.Offline && connection.repair) {
        // Hier hilft kein Warten: erklären und genau einen Weg anbieten.
        NoticeBanner(connection.message, icon = Symbols.Lock, tint = Brand.colors.red) {
            TextButton(onRepair, Modifier.testTag("repair")) { Text(tr("Neu koppeln")) }
        }
    } else if (connection is Connection.Offline || connection is Connection.BoxOffline) {
        val at = state.displayAt
        NoticeBanner(
            if (at == null) tr("Anlage gerade nicht erreichbar.")
            else tr("Anlage gerade nicht erreichbar – letzter Stand von %@.", Format.dateTime(at)),
            icon = Symbols.Clock,
        )
    }
}

@Composable
fun ConnectionBadge(connection: Connection) {
    val c = Brand.colors
    val (text, tint) = when (connection) {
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
    Row(
        Modifier
            .background(tint.copy(alpha = 0.12f), CircleShape)
            .border(1.dp, tint.copy(alpha = 0.35f), CircleShape)
            .padding(horizontal = 12.dp, vertical = 7.dp)
            .semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }
            .testTag("connectionState"),
        Arrangement.spacedBy(7.dp),
        Alignment.CenterVertically,
    ) {
        Canvas(Modifier.size(8.dp)) { drawCircle(tint) }
        Text(text, color = c.text, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
    }
}

@Composable
private fun FlowCard(s: LiveStatus, modifier: Modifier) {
    GlassCard(modifier, tint = Brand.colors.cyan) {
        FlowRow(Modifier.fillMaxWidth(), Arrangement.SpaceBetween) {
            Eyebrow(tr("Energiefluss"), tint = Brand.colors.cyan)
            s.gridSetpointW?.takeIf { it != 0.0 }?.let {
                Text(
                    tr("Sollwert %@", Format.signedPower(it)),
                    color = Brand.colors.dim,
                    style = MaterialTheme.typography.bodySmall,
                )
            }
        }
        EnergyFlow(s, Modifier.height(330.dp))
    }
}

@Composable
private fun MoneyCard(today: DayCosts?, loading: Boolean) {
    val c = Brand.colors
    val net = today?.netEur
    val tint = if (net == null || net >= 0) c.money else c.red
    GlassCard(Modifier.testTag("moneyCard"), tint = tint) {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Eyebrow(tr("Erlös und Kosten heute"), icon = Symbols.Euro, tint = tint)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                MetricValue(
                    Format.signedEuro(net), style = MaterialTheme.typography.headlineLarge,
                    color = if (net == null) c.text else tint,
                )
                if (net != null) {
                    Text(
                        if (net >= 0) tr("verdient") else tr("gekostet"),
                        Modifier.padding(top = 12.dp), c.text2, style = MaterialTheme.typography.bodyMedium,
                    )
                }
            }
            // „–“ heißt: kein Wert von heute. Solange die erste Abfrage läuft, steht das noch nicht fest.
            if (loading) Text(tr("wird geladen …"), color = c.text2, style = MaterialTheme.typography.bodyMedium)
            val revenue = today?.revenueEur
            val cost = today?.costEur
            if (revenue != null && cost != null && abs(revenue) + abs(cost) > 0) MoneyBar(revenue, cost)
            ValueRow(tr("Erlös"), Format.euro(revenue), tint = c.money)
            ValueRow(tr("Kosten"), Format.euro(cost), tint = c.red)
        }
    }
}

/** Erlös gegen Kosten. Dieselben Werte stehen darunter als Text. */
@Composable
private fun MoneyBar(revenue: Double, cost: Double) {
    val c = Brand.colors
    val share = (abs(revenue) / (abs(revenue) + abs(cost))).toFloat()
    Canvas(Modifier.fillMaxWidth().height(6.dp)) {
        val round = CornerRadius(size.height / 2)
        // Ist eine Seite 0 (oder unter einem halben Cent), gehört der Balken ganz der anderen.
        if (abs(cost) < 0.005 || abs(revenue) < 0.005) {
            drawRoundRect(if (abs(cost) < 0.005) c.money else c.red, cornerRadius = round)
            return@Canvas
        }
        val split = (size.width * share).coerceIn(3f, size.width - 3f)
        val gap = 1.dp.toPx()
        drawRoundRect(c.money, Offset.Zero, Size(split - gap, size.height), round)
        drawRoundRect(c.red, Offset(split + gap, 0f), Size(size.width - split - gap, size.height), round)
    }
}

@Composable
private fun StateLine(text: String, icon: ImageVector, tint: Color) {
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
        Icon(icon, null, Modifier.size(18.dp), tint)
        Text(text, color = Brand.colors.text, style = MaterialTheme.typography.bodyMedium)
    }
}

@Composable
private fun StateCard(s: LiveStatus) {
    val c = Brand.colors
    val alarms = s.alarmsActive
    val tint = when {
        s.emergencyStop == true || (alarms ?: 0) > 0 -> c.red
        s.telemetryFrozen == true || s.alarmsStale == true || alarms == null -> c.orange
        else -> c.green
    }
    GlassCard(Modifier.testTag("stateCard"), tint = tint) {
        Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Eyebrow(tr("Zustand"), icon = Symbols.Info, tint = tint)
            if (s.emergencyStop == true) StateLine(tr("Not-Halt aktiv"), Symbols.Stop, c.red)
            when {
                // Ohne Angabe nie „Keine Alarme“ behaupten.
                alarms == null -> StateLine(tr("Alarme: keine Angabe"), Symbols.Info, c.orange)
                alarms == 0 -> StateLine(tr("Keine Alarme"), Symbols.Check, c.green)
                else -> StateLine(MailboxEvent.text(alarms, false), Symbols.Warning, c.red)
            }
            if (s.alarmsStale == true) StateLine(tr("Alarm-Überwachung veraltet"), Symbols.Clock, c.orange)
            if (s.telemetryFrozen == true) StateLine(tr("Messwerte eingefroren"), Symbols.Clock, c.orange)
            s.controls?.dv?.takeIf { it.curtailed == true }?.let { dv ->
                val limit = dv.limitPct?.let { " (${Format.percent(it)})" }.orEmpty()
                StateLine(tr("Abregelung durch Direktvermarkter%@", limit), Symbols.ArrowDown, c.orange)
            }
            if (s.controls?.negativePrice?.active == true) {
                StateLine(tr("Negativpreis-Schutz aktiv"), Symbols.Euro, c.orange)
            }
            if (s.controls?.p14a?.active == true) StateLine(tr("§14a-Begrenzung aktiv"), Symbols.Plug, c.orange)
            if (s.controls?.feedInLimit?.blocked == true) StateLine(tr("Einspeisung gesperrt"), Symbols.Lock, c.orange)
        }
    }
}

@Composable
private fun EventsCard(events: List<MailboxEvent>, modifier: Modifier) {
    GlassCard(modifier.testTag("eventsList"), tint = Brand.colors.violet) {
        Eyebrow(tr("Meldungen"), icon = Symbols.News, tint = Brand.colors.violet)
        for (e in events) ValueRow(e.text, Format.dateTime(e.at))
    }
}
