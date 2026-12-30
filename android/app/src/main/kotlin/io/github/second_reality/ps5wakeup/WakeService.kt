package io.github.second_reality.ps5wakeup

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.util.Log

/**
 * Does nothing by itself: while it runs, Android does not freeze the
 * application when it is not visible, so that a wake-up goes on.
 */
class WakeService : Service() {
    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val title = getString(R.string.title)
        getSystemService(NotificationManager::class.java).createNotificationChannel(
            NotificationChannel(CHANNEL, title, NotificationManager.IMPORTANCE_LOW)
        )
        // Show the window already open, if any, instead of another one.
        val open = Intent(this, MainActivity::class.java)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        val notification = Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle(title)
            .setContentText("Waking up a console...")
            .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
            .build()
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SHORT_SERVICE)
            } else {
                startForeground(ID, notification)
            }
        } catch (e: IllegalStateException) {
            notAllowed(e)
            stopSelf()
        }
        return START_NOT_STICKY
    }

    /** Android allows 3 minutes, more than a wake-up takes. */
    override fun onTimeout(startId: Int) = stopSelf()

    companion object {
        private const val CHANNEL = "wake"
        private const val ID = 1
        private var running = false

        /** Run while a console is [waking] up. */
        @Synchronized
        fun update(context: Context, waking: Boolean) {
            if (waking == running) return
            running = waking
            if (waking) start(context) else context.stopService(intent(context))
        }

        /**
         * Show the notification again, if running: Android hid it if it was not
         * allowed yet when the service started.
         */
        @Synchronized
        fun showNotification(context: Context) {
            if (running) start(context)
        }

        private fun intent(context: Context) = Intent(context, WakeService::class.java)

        private fun start(context: Context) {
            // Not startForegroundService(): stopping the service before it had
            // time to start would crash the application.
            try {
                context.startService(intent(context))
            } catch (e: IllegalStateException) {
                notAllowed(e)
            }
        }

        /** The application was left just after asking for the wake-up, which may be frozen. */
        private fun notAllowed(e: IllegalStateException) {
            Log.w("WakeService", "Cannot run in the background", e)
        }
    }
}
