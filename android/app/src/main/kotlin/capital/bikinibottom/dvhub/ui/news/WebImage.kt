// WebImage.kt: Bilder der Meldungen, nur über https (`NewsItem.imageUrl`), verkleinert und im
// Arbeitsspeicher gehalten. Auf dem Gerät bleibt nichts liegen.

package capital.bikinibottom.dvhub.ui.news

import android.graphics.ImageDecoder
import android.util.LruCache
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.produceState
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import capital.bikinibottom.dvhub.core.OnlineException
import capital.bikinibottom.dvhub.core.download
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Semaphore
import kotlinx.coroutines.sync.withPermit
import kotlinx.coroutines.withContext
import java.io.IOException
import java.nio.ByteBuffer

private const val MAX_BYTES = 8 * 1024 * 1024
private const val MAX_EDGE = 1080
private val images = LruCache<String, ImageBitmap>(24)
private val loads = Semaphore(4)

/** Das Bild, sobald es da ist. Schlägt das Laden fehl, bleibt der Platzhalter. */
@Composable
fun rememberWebImage(url: String): ImageBitmap? {
    val image by produceState(images.get(url), url) {
        if (value == null) value = load(url)?.also { images.put(url, it) }
    }
    return image
}

private suspend fun load(url: String): ImageBitmap? = try {
    val bytes = loads.withPermit { download(url, MAX_BYTES, "image/*") }
    withContext(Dispatchers.Default) {
        ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(bytes))) { decoder, info, _ ->
            decoder.setTargetSampleSize((maxOf(info.size.width, info.size.height) / MAX_EDGE).coerceAtLeast(1))
        }.asImageBitmap()
    }
} catch (_: IOException) {
    null
} catch (_: OnlineException) {
    null
}
