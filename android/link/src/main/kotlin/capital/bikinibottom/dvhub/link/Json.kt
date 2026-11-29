// Json.kt: lesender Zugriff auf beliebiges JSON, verlustfrei für ganze Zahlen (Ticket-`exp`).
// Entspricht JSONValue.swift. Zahlen behalten ihren Text aus der Nachricht.

package capital.bikinibottom.dvhub.link

import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlin.math.abs
import kotlin.math.floor

operator fun JsonElement?.get(key: String): JsonElement? = (this as? JsonObject)?.get(key)

val JsonElement?.string: String?
    get() = (this as? JsonPrimitive)?.takeIf { it.isString }?.content

val JsonElement?.bool: Boolean?
    get() = when ((this as? JsonPrimitive)?.takeIf { !it.isString }?.content) {
        "true" -> true
        "false" -> false
        else -> null
    }

/** Nur JSON-Zahlen: `toDouble` allein nähme auch „NaN“, „1d“ oder „0x1p3“. */
private val jsonNumber = Regex("""-?(0|[1-9]\d*)(\.\d+)?([eE][+-]?\d+)?""")

private val JsonElement?.number: String?
    get() = (this as? JsonPrimitive)?.takeIf { !it.isString && jsonNumber.matches(it.content) }?.content

val JsonElement?.double: Double?
    get() = number?.toDoubleOrNull()?.takeIf { it.isFinite() }

val JsonElement?.long: Long?
    get() = number?.toLongOrNull() ?: double?.takeIf { it == floor(it) && abs(it) < 9e15 }?.toLong()

val JsonElement?.array: List<JsonElement>?
    get() = this as? JsonArray

val JsonElement?.obj: Map<String, JsonElement>?
    get() = this as? JsonObject

/** Ausdrücklich `null`. Ein fehlendes Feld ist Kotlin-`null`, nicht `isNull`. */
val JsonElement?.isNull: Boolean
    get() = this is JsonNull

/** Feld vorhanden und nicht `null`. */
val JsonElement?.present: Boolean
    get() = this != null && this !is JsonNull

/** Baut JSON aus Kotlin-Werten (`null`, Text, Zahl, Wahrheitswert, Liste, Map). */
fun json(value: Any?): JsonElement = when (value) {
    null -> JsonNull
    is JsonElement -> value
    is String -> JsonPrimitive(value)
    is Boolean -> JsonPrimitive(value)
    is Double -> {
        require(value.isFinite()) { "JSON kennt kein NaN/Infinity" }
        // Ganze Werte wie JavaScript und Swift ohne „.0“ schreiben.
        if (value == floor(value) && abs(value) < 9e15) JsonPrimitive(value.toLong()) else JsonPrimitive(value)
    }
    is Float -> json(value.toDouble())
    is Number -> JsonPrimitive(value)
    is Map<*, *> -> JsonObject(value.entries.associate { (k, v) -> k as String to json(v) })
    is Iterable<*> -> JsonArray(value.map(::json))
    else -> throw IllegalArgumentException("Kein JSON-Wert: ${value::class}")
}

fun jsonOf(vararg pairs: Pair<String, Any?>): JsonObject =
    JsonObject(pairs.associate { (k, v) -> k to json(v) })

fun JsonElement.encoded(): String = toString()

fun decodeJson(text: String): JsonElement = try {
    Json.parseToJsonElement(text)
} catch (e: SerializationException) {
    throw LinkException.ProtocolError("json")
}

fun decodeJsonOrNull(text: String): JsonElement? = try {
    Json.parseToJsonElement(text)
} catch (_: SerializationException) {
    null
}
