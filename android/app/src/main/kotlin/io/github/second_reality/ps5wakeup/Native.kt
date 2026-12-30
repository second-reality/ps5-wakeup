package io.github.second_reality.ps5wakeup

/** Library written in Rust, see android/rust. It does everything but showing the window. */
object Native {
    init {
        System.loadLibrary("ps5_wakeup_android")
    }

    /** Start looking for consoles, the first time only. Settings are saved in [folder]. */
    external fun start(folder: String)

    /** Wait until there is something new, and return the state to show, in JSON. */
    external fun nextState(): String

    /** Add an address typed by the user. Return an error to show, or an empty string. */
    external fun add(address: String): String

    /** Forget an address added by the user. */
    external fun remove(ip: String)

    /** Wake up a console. */
    external fun wake(key: String)

    /** Stop looking for consoles while the application is not visible. */
    external fun pause(paused: Boolean)
}
