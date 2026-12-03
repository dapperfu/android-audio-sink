package dev.audiosink

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager

/**
 * Foreground service that keeps playback running with the screen off or the
 * app in the background, until the user disconnects.
 */
class PlayerService : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var player: StreamPlayer? = null
    private var generation = 0
    private val locks = mutableListOf<Lock>()

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val channel = NotificationChannel(
            CHANNEL_ID,
            getString(R.string.notification_channel),
            NotificationManager.IMPORTANCE_LOW,
        )
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val host = intent?.getStringExtra(EXTRA_HOST)
        val port = intent?.getIntExtra(EXTRA_PORT, 0) ?: 0
        if (intent?.action != ACTION_START || host == null || port !in 1..65535) {
            stopSelf()
            return START_NOT_STICKY
        }

        val status = getString(R.string.status_connecting, host, port)
        goForeground(status)
        acquireLocks()

        player?.stop()
        val thisGeneration = ++generation
        player = StreamPlayer(host, port) { text ->
            mainHandler.post { if (thisGeneration == generation) publish(text) }
        }.also { it.start() }

        isActive = true
        publish(status)
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        generation++
        player?.stop()
        player = null
        releaseLocks()
        isActive = false
        currentStatus = ""
        listener?.invoke()
        super.onDestroy()
    }

    private fun publish(status: String) {
        currentStatus = status
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, notification(status))
        listener?.invoke()
    }

    private fun goForeground(status: String) {
        val notification = notification(status)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun notification(status: String): Notification {
        val openApp = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val disconnect = PendingIntent.getService(
            this,
            1,
            Intent(this, PlayerService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(status)
            .setContentIntent(openApp)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
            .addAction(
                Notification.Action.Builder(
                    Icon.createWithResource(this, R.drawable.ic_notification),
                    getString(R.string.disconnect),
                    disconnect,
                ).build(),
            )
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
        }
        return builder.build()
    }

    /** Keeps the CPU and Wi-Fi radio awake so audio doesn't stutter with the screen off. */
    private fun acquireLocks() {
        if (locks.isNotEmpty()) return
        val power = getSystemService(PowerManager::class.java)
        val wakeLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "AudioSink:playback")
        locks += Lock(wakeLock::acquire, wakeLock::release)

        val wifi = applicationContext.getSystemService(WifiManager::class.java)
        @Suppress("DEPRECATION")
        val modes = buildList {
            add(WifiManager.WIFI_MODE_FULL_HIGH_PERF)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) add(WifiManager.WIFI_MODE_FULL_LOW_LATENCY)
        }
        for (mode in modes) {
            val wifiLock = wifi.createWifiLock(mode, "AudioSink:playback")
            locks += Lock(wifiLock::acquire, wifiLock::release)
        }
        locks.forEach { it.acquire() }
    }

    private fun releaseLocks() {
        locks.forEach { runCatching { it.release() } }
        locks.clear()
    }

    private class Lock(val acquire: () -> Unit, val release: () -> Unit)

    companion object {
        private const val ACTION_START = "dev.audiosink.action.START"
        private const val ACTION_STOP = "dev.audiosink.action.STOP"
        private const val EXTRA_HOST = "host"
        private const val EXTRA_PORT = "port"
        private const val CHANNEL_ID = "playback"
        private const val NOTIFICATION_ID = 1

        // Read and written on the main thread only.
        var isActive = false
            private set
        var currentStatus = ""
            private set

        /** Called on the main thread whenever [isActive] or [currentStatus] changes. */
        var listener: (() -> Unit)? = null

        fun start(context: Context, host: String, port: Int) {
            val intent = Intent(context, PlayerService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_HOST, host)
                .putExtra(EXTRA_PORT, port)
            context.startForegroundService(intent)
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, PlayerService::class.java))
        }
    }
}
