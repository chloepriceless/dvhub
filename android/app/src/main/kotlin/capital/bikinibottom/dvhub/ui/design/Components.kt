// Components.kt: Bausteine des Aurora-Designs (wie Theme.swift).

package capital.bikinibottom.dvhub.ui.design

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Card
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import capital.bikinibottom.dvhub.shared.Format

/** Karte mit farbigem Lichtschein. Mit `onClick` ist sie als Ganzes antippbar. */
@Composable
fun GlassCard(
    modifier: Modifier = Modifier,
    tint: Color? = null,
    onClick: (() -> Unit)? = null,
    onClickLabel: String? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    val c = Brand.colors
    val colors = CardDefaults.cardColors(containerColor = c.card, contentColor = c.text)
    val border = BorderStroke(1.dp, tint?.copy(alpha = 0.35f) ?: c.border)
    val shape = RoundedCornerShape(22.dp)
    val glow = if (c.isDark) 0.16f else 0.08f
    val click = if (onClick == null) Modifier else Modifier.clickable(onClickLabel = onClickLabel, onClick = onClick)
    Card(modifier.fillMaxWidth(), shape, colors, border = border) {
        Column(
            click
                .fillMaxWidth()
                .drawBehind { if (tint != null) glow(tint.copy(alpha = glow), Offset.Zero, 180.dp.toPx()) }
                .padding(16.dp),
            content = content,
        )
    }
}

private fun DrawScope.glow(color: Color, center: Offset, radius: Float) {
    drawCircle(Brush.radialGradient(listOf(color, Color.Transparent), center, radius), radius, center)
}

/** Ruhiger Hintergrund mit weichen Lichtflecken. */
@Composable
fun AuroraBackground(modifier: Modifier = Modifier) {
    val c = Brand.colors
    val a = if (c.isDark) 1f else 0.6f
    Canvas(modifier.fillMaxSize()) {
        drawRect(Brush.verticalGradient(listOf(c.bg1, c.bg0)))
        val s = maxOf(size.width, size.height)
        glow(Color(0xFF34DBFF).copy(alpha = 0.14f * a), Offset(size.width * 0.15f, 0f), s * 0.5f)
        glow(Color(0xFFA78BFF).copy(alpha = 0.12f * a), Offset(size.width * 0.95f, size.height * 0.15f), s * 0.45f)
        glow(Color(0xFF1F8DFF).copy(alpha = 0.09f * a), Offset(size.width * 0.5f, size.height), s * 0.5f)
    }
}

/** Überzeile: Monospace, Versalien. TalkBack liest den normalen Text. */
@Composable
fun Eyebrow(
    text: String,
    modifier: Modifier = Modifier,
    icon: ImageVector? = null,
    tint: Color = Brand.colors.dim,
) {
    Row(modifier, Arrangement.spacedBy(6.dp), Alignment.CenterVertically) {
        if (icon != null) Icon(icon, null, Modifier.size(16.dp), tint)
        Text(
            text.uppercase(Format.locale),
            Modifier.semantics { contentDescription = text },
            color = tint,
            style = MaterialTheme.typography.labelSmall,
            fontFamily = FontFamily.Monospace,
            fontWeight = FontWeight.SemiBold,
            letterSpacing = 1.2.sp,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

/** Ziffern gleicher Breite, damit laufende Werte nicht springen. */
val TextStyle.tabular: TextStyle get() = copy(fontFeatureSettings = "tnum")

@Composable
fun MetricValue(
    value: String,
    modifier: Modifier = Modifier,
    style: TextStyle = MaterialTheme.typography.headlineMedium,
    color: Color = Brand.colors.text,
) {
    Text(value, modifier, color = color, style = style.tabular, fontWeight = FontWeight.SemiBold)
}

@Composable
fun Pill(text: String, modifier: Modifier = Modifier, icon: ImageVector? = null, tint: Color = Brand.colors.cyan) {
    val shape = RoundedCornerShape(50)
    Row(
        modifier
            .background(tint.copy(alpha = 0.14f), shape)
            .border(1.dp, tint.copy(alpha = 0.35f), shape)
            .padding(horizontal = 10.dp, vertical = 5.dp),
        Arrangement.spacedBy(5.dp),
        Alignment.CenterVertically,
    ) {
        if (icon != null) Icon(icon, null, Modifier.size(14.dp), tint)
        Text(text, color = tint, style = MaterialTheme.typography.labelMedium, fontWeight = FontWeight.SemiBold)
    }
}

/** Zeile „Bezeichnung … Wert“, für TalkBack ein Element. Bei großer Schrift untereinander. */
@Composable
fun ValueRow(label: String, value: String, modifier: Modifier = Modifier, tint: Color? = null, hint: String? = null) {
    val c = Brand.colors
    val labels: @Composable () -> Unit = {
        Text(label, color = c.text2, style = MaterialTheme.typography.bodyMedium)
        if (hint != null) Text(hint, color = c.dim, style = MaterialTheme.typography.bodySmall)
    }
    val row = modifier.fillMaxWidth().semantics(mergeDescendants = true) {}.padding(vertical = 7.dp)
    if (isLargeText()) {
        Column(row) {
            labels()
            MetricValue(value, style = MaterialTheme.typography.bodyLarge, color = tint ?: c.text)
        }
    } else {
        Row(row, Arrangement.spacedBy(12.dp), Alignment.CenterVertically) {
            Column(Modifier.weight(1f)) { labels() }
            Text(
                value,
                color = tint ?: c.text,
                style = MaterialTheme.typography.bodyLarge.tabular,
                fontWeight = FontWeight.SemiBold,
                textAlign = TextAlign.End,
            )
        }
    }
}

@Composable
fun Hairline() = HorizontalDivider(color = Brand.colors.hairline)

@Composable
fun SectionTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier.fillMaxWidth().padding(top = 6.dp).semantics { heading() },
        color = Brand.colors.text,
        style = MaterialTheme.typography.titleLarge,
        fontWeight = FontWeight.Bold,
    )
}

/** Hinweisband: Symbol, Text und höchstens ein Knopf. */
@Composable
fun NoticeBanner(
    text: String,
    modifier: Modifier = Modifier,
    icon: ImageVector = Symbols.Info,
    tint: Color = Brand.colors.orange,
    action: (@Composable () -> Unit)? = null,
) {
    val shape = RoundedCornerShape(14.dp)
    Column(
        modifier
            .fillMaxWidth()
            .background(tint.copy(alpha = 0.14f), shape)
            .border(1.dp, tint.copy(alpha = 0.4f), shape)
            .padding(12.dp),
        Arrangement.spacedBy(8.dp),
    ) {
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            Icon(icon, null, Modifier.size(20.dp), tint)
            Text(text, color = Brand.colors.text, style = MaterialTheme.typography.bodyMedium)
        }
        action?.invoke()
    }
}

@Composable
fun EmptyState(title: String, icon: ImageVector, modifier: Modifier = Modifier, text: String? = null) {
    val c = Brand.colors
    Column(
        modifier.fillMaxWidth().heightIn(min = 180.dp).padding(16.dp),
        Arrangement.spacedBy(10.dp, Alignment.CenterVertically),
        Alignment.CenterHorizontally,
    ) {
        Icon(icon, null, Modifier.size(40.dp), c.cyan)
        Text(title, color = c.text, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.Center)
        if (text != null) {
            Text(text, color = c.text2, style = MaterialTheme.typography.bodyMedium, textAlign = TextAlign.Center)
        }
    }
}

// ── Seite ───────────────────────────────────────────────────────────────────

object Layout {
    /** Ab dieser Inhaltsbreite stehen zwei Spalten nebeneinander (wie iOS). */
    val twoColumns = 540.dp
    const val LARGE_TEXT = 1.5f
}

/** Große Schrift braucht mehr Breite: Dann stehen Karten einspaltig und Werte untereinander. */
@Composable
fun isLargeText(): Boolean = LocalDensity.current.fontScale >= Layout.LARGE_TEXT

/** Rollbare Seite auf dem Aurora-Hintergrund. `wide`: Platz für zwei Spalten. */
@Composable
fun AuroraPage(
    padding: PaddingValues,
    modifier: Modifier = Modifier,
    spacing: Dp = 14.dp,
    content: @Composable ColumnScope.(wide: Boolean) -> Unit,
) {
    Box(modifier.fillMaxSize()) {
        AuroraBackground()
        BoxWithConstraints(
            Modifier.fillMaxSize().padding(padding), Alignment.TopCenter,
        ) {
            val wide = maxWidth - 32.dp >= Layout.twoColumns && !isLargeText()
            Column(
                Modifier
                    .fillMaxSize()
                    .verticalScroll(rememberScrollState()),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Column(
                    Modifier.widthIn(max = 1100.dp).fillMaxWidth().padding(horizontal = 16.dp, vertical = 12.dp),
                    Arrangement.spacedBy(spacing),
                ) { content(wide) }
            }
        }
    }
}

/** Karten in einer oder zwei Spalten. */
@Composable
fun CardGrid(wide: Boolean, cards: List<@Composable (Modifier) -> Unit>, spacing: Dp = 14.dp) {
    for (row in cards.chunked(if (wide) 2 else 1)) {
        Row(Modifier.fillMaxWidth(), Arrangement.spacedBy(spacing)) {
            for (card in row) card(Modifier.weight(1f))
            if (wide && row.size == 1) Box(Modifier.weight(1f))
        }
    }
}
