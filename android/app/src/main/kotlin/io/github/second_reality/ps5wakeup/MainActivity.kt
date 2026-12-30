package io.github.second_reality.ps5wakeup

import android.content.Context
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlin.concurrent.thread

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        Native.start(filesDir.path)
        follow(applicationContext)
        setContent { AppTheme { MainScreen(state) } }
    }

    override fun onStart() {
        super.onStart()
        started++
        Native.pause(false)
    }

    override fun onStop() {
        super.onStop()
        started--
        // Not when the window is only created again, for example by a rotation,
        // nor when another one is visible: it may start before this one stops.
        if (started == 0 && !isChangingConfigurations) Native.pause(true)
    }

    /** Lives as long as the process, like the native library. */
    companion object {
        private var state by mutableStateOf(State())
        private var following = false

        /** Number of windows started and not stopped. */
        private var started = 0

        /** Follow the state given by the native library, in a thread. */
        private fun follow(context: Context) {
            if (following) return
            following = true
            thread(isDaemon = true, name = "state") {
                while (true) {
                    val new = parseState(Native.nextState())
                    WakeService.update(context, new.consoles.any { it.step != null })
                    state = new
                }
            }
        }
    }
}
