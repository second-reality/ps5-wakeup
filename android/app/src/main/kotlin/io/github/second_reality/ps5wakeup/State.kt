package io.github.second_reality.ps5wakeup

import org.json.JSONArray
import org.json.JSONObject

/** What the window shows, given by [Native.nextState]. */
data class State(
    /** Whether a first search ended. */
    val searched: Boolean = false,
    val searchError: String? = null,
    val configError: String? = null,
    val consoles: List<Console> = emptyList(),
    /** Addresses added by the user where no console was found yet. */
    val addresses: List<Address> = emptyList(),
    val messages: String = "",
)

data class Console(
    val key: String,
    val name: String,
    val ip: String,
    val status: String,
    val on: Boolean,
    val restMode: Boolean,
    val canWake: Boolean,
    /** Whether its address was added by the user. */
    val manual: Boolean,
    val canRemove: Boolean,
    /** Current step of the wake-up. */
    val step: String?,
    val error: String?,
    /** What to do about the error. */
    val help: String?,
)

data class Address(val ip: String, val asked: Boolean)

fun parseState(json: String): State = JSONObject(json).run {
    State(
        searched = getBoolean("searched"),
        searchError = text("searchError"),
        configError = text("configError"),
        consoles = getJSONArray("consoles").map {
            Console(
                key = getString("key"),
                name = getString("name"),
                ip = getString("ip"),
                status = getString("status"),
                on = getBoolean("on"),
                restMode = getBoolean("restMode"),
                canWake = getBoolean("canWake"),
                manual = getBoolean("manual"),
                canRemove = getBoolean("canRemove"),
                step = text("step"),
                error = text("error"),
                help = text("help"),
            )
        },
        addresses = getJSONArray("addresses").map {
            Address(ip = getString("ip"), asked = getBoolean("asked"))
        },
        messages = getString("messages"),
    )
}

private fun JSONObject.text(key: String): String? = if (isNull(key)) null else getString(key)

private fun <T> JSONArray.map(convert: JSONObject.() -> T): List<T> =
    List(length()) { getJSONObject(it).convert() }
