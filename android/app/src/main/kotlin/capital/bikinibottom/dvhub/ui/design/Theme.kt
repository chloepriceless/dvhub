// Theme.kt: DVhub-Aurora-Farben (dvhub/public/dvhub-app.css, wie Brand.swift) als Material-3-Thema.

package capital.bikinibottom.dvhub.ui.design

import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.ReadOnlyComposable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.compositeOver
import androidx.core.view.WindowCompat

@Immutable
data class Palette(
    val isDark: Boolean,
    val bg0: Color, val bg1: Color, val bg2: Color,
    /** Deckende Kartenfläche. */
    val card: Color, val border: Color, val hairline: Color,
    val text: Color, val text2: Color, val dim: Color,
    val cyan: Color, val blue: Color, val violet: Color, val yellow: Color,
    val green: Color, val red: Color, val orange: Color, val pink: Color,
) {
    // Bedeutungen wie im Leitstand
    val pv get() = yellow
    val battery get() = green
    val grid get() = blue
    val home get() = orange
    val money get() = green
    val now get() = yellow
}

private val Dark = Palette(
    isDark = true,
    bg0 = Color(0xFF030610), bg1 = Color(0xFF0A1226), bg2 = Color(0xFF101A36),
    card = Color(0xFF0E1830), border = Color(0x2E78B4FF), hairline = Color(0x1478B4FF),
    // `dim` ist heller als auf iOS (0x6b7c9b): mindestens 4,5:1 auf der Karte.
    text = Color(0xFFEAF2FF), text2 = Color(0xFFB4C4E0), dim = Color(0xFF8C9DBD),
    cyan = Color(0xFF34DBFF), blue = Color(0xFF4DA3FF), violet = Color(0xFFA78BFF), yellow = Color(0xFFFFD421),
    green = Color(0xFF3EE0A0), red = Color(0xFFFF6B6B), orange = Color(0xFFFF9F43), pink = Color(0xFFFF7AC6),
)

private val Light = Palette(
    isDark = false,
    bg0 = Color(0xFFF5F7FB), bg1 = Color(0xFFEEF2F8), bg2 = Color(0xFFE2E8F3),
    card = Color(0xFFFFFFFF), border = Color(0x1F0F285A), hairline = Color(0x140F285A),
    // Akzente stehen auch als Text da, deshalb etwas dunkler als auf iOS (4,5:1 auf Weiß).
    text = Color(0xFF0D1933), text2 = Color(0xFF3A4866), dim = Color(0xFF5C6880),
    cyan = Color(0xFF087A96), blue = Color(0xFF1561C2), violet = Color(0xFF6D4ED9), yellow = Color(0xFF8A6400),
    green = Color(0xFF187A4F), red = Color(0xFFC43A3A), orange = Color(0xFFA85A00), pink = Color(0xFFB0387C),
)

private val LocalPalette = staticCompositionLocalOf { Dark }

object Brand {
    val colors: Palette
        @Composable @ReadOnlyComposable get() = LocalPalette.current

    val aurora = Brush.linearGradient(
        listOf(Color(0xFF34DBFF), Color(0xFF1F8DFF), Color(0xFFA78BFF), Color(0xFFFFD421)),
    )
}

/** Helligkeit der App; `SYSTEM` folgt dem Gerät. */
enum class Appearance { SYSTEM, LIGHT, DARK }

@Composable
fun DvhubTheme(appearance: Appearance = Appearance.SYSTEM, content: @Composable () -> Unit) {
    val dark = when (appearance) {
        Appearance.SYSTEM -> isSystemInDarkTheme()
        Appearance.LIGHT -> false
        Appearance.DARK -> true
    }
    val p = if (dark) Dark else Light
    val base = if (dark) darkColorScheme() else lightColorScheme()
    val scheme = base.copy(
        primary = p.blue, onPrimary = if (dark) p.bg0 else Color.White,
        primaryContainer = p.bg2, onPrimaryContainer = p.text,
        secondary = p.cyan, onSecondary = if (dark) p.bg0 else Color.White,
        secondaryContainer = p.blue.copy(alpha = 0.28f).compositeOver(p.bg1), onSecondaryContainer = p.text,
        tertiary = p.violet, error = p.red, onError = if (dark) p.bg0 else Color.White,
        background = p.bg0, onBackground = p.text,
        surface = p.bg1, onSurface = p.text, surfaceVariant = p.bg2, onSurfaceVariant = p.text2,
        surfaceContainerLowest = p.bg0, surfaceContainerLow = p.bg1, surfaceContainer = p.bg1,
        surfaceContainerHigh = p.card, surfaceContainerHighest = p.bg2,
        outline = p.dim, outlineVariant = p.border,
    )
    // Uhr und Symbole des Systems richten sich nach der App, nicht nach dem Gerät.
    val activity = LocalActivity.current
    if (activity != null) {
        SideEffect {
            WindowCompat.getInsetsController(activity.window, activity.window.decorView).apply {
                isAppearanceLightStatusBars = !dark
                isAppearanceLightNavigationBars = !dark
            }
        }
    }
    CompositionLocalProvider(LocalPalette provides p) {
        MaterialTheme(colorScheme = scheme, content = content)
    }
}
