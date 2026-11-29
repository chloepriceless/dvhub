// Encoding.kt: base64url (strikt), Feldfolge mit Längenpräfix, Transkript.
// Entspricht b64u/fromB64u/framed/transcript in dvhub/services/mobile-link/crypto.js.

package capital.bikinibottom.dvhub.link

import java.security.MessageDigest
import java.util.Base64

object Base64Url {
    private val encoder = Base64.getUrlEncoder().withoutPadding()
    private val decoder = Base64.getUrlDecoder()

    fun encode(data: ByteArray): String = encoder.encodeToString(data)

    /** Strikt: nur das base64url-Alphabet, keine Füllzeichen, kanonische Form. */
    fun decode(text: String, length: Int? = null): ByteArray {
        val allowed = text.all { it in 'A'..'Z' || it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '_' }
        if (!allowed || text.length % 4 == 1) throw LinkException.BadBase64Url()
        val data = try {
            decoder.decode(text)
        } catch (_: IllegalArgumentException) {
            throw LinkException.BadBase64Url()
        }
        if (encode(data) != text) throw LinkException.BadBase64Url()
        if (length != null && data.size != length) throw LinkException.BadLength()
        return data
    }
}

private fun fieldBytes(part: Any): ByteArray = when (part) {
    is ByteArray -> part
    is String -> part.toByteArray(Charsets.UTF_8)
    is Int -> part.toString().toByteArray(Charsets.US_ASCII)
    is Long -> part.toString().toByteArray(Charsets.US_ASCII)
    else -> throw IllegalArgumentException("Kein Transkript-Feld: ${part::class}")
}

/** Felder sind Bytes, Text (UTF-8) oder ganze Zahlen (Dezimaltext), je mit `u16 BE Länge`. */
fun framed(vararg parts: Any): ByteArray {
    val fields = parts.map(::fieldBytes)
    val out = ByteArray(fields.sumOf { 2 + it.size })
    var at = 0
    for (f in fields) {
        if (f.size > 0xFFFF) throw LinkException.FieldTooLong()
        out[at++] = (f.size ushr 8).toByte()
        out[at++] = f.size.toByte()
        f.copyInto(out, at)
        at += f.size
    }
    return out
}

fun sha256(data: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(data)

fun transcript(vararg parts: Any): ByteArray = sha256(framed(*parts))
