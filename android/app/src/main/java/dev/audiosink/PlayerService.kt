package dev.audiosink

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.drawable.Icon
import android.net.ConnectivityManager
import android.net.Network
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import dev.audiosink.StreamPlayer.State

/**
 * Foreground service that keeps playback running with the screen off or the
 * app in the background, and keeps trying to reach the server while it is
 * away, until the user disconnects.
 */
class PlayerService : Service() {
    private val mainHandler = Handler(Looper.getMainLooper())
    private var player: StreamPlayer? = null
    private var generation = 0
    private var wakeLock: PowerManager.WakeLock? = null
    private val wifiLocks = mutableListOf<WifiManager.WifiLock>()

    private val connectivity by lazy { getSystemService(ConnectivityManager::class.java) }
    private var watchingNetwork = false
    private var defaultNetwork: Network? = null
    private val networkCallback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            mainHandler.post { onDefaultNetwork(network) }
        }

        override fun onLost(network: Network) {
            mainHandler.post { if (network == defaultNetwork) defaultNetwork = null }
        }
    }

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
        when (intent?.action) {
            ACTION_START -> start(intent)
            ACTION_RETRY_NOW -> player?.retryNow() ?: stopSelf()
            ACTION_SET_MAX_RETRY_DELAY ->
                player?.setMaxRetryDelay(intent.getLongExtra(EXTRA_MAX_RETRY_DELAY_MS, StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS))
                    ?: stopSelf()
            else -> stopSelf() // ACTION_STOP from the notification
        }
        return START_NOT_STICKY
    }

    private fun start(intent: Intent) {
        val newHost = intent.getStringExtra(EXTRA_HOST).orEmpty()
        val newPort = intent.getIntExtra(EXTRA_PORT, 0)
        val maxRetryDelayMs = intent.getLongExtra(EXTRA_MAX_RETRY_DELAY_MS, StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS)
        host = newHost
        port = newPort
        val connecting = State.Connecting(1)
        // Required promptly after startForegroundService(), even for bad input.
        goForeground(connecting)
        if (newHost.isEmpty() || newPort !in 1..65535) {
            stopSelf()
            return
        }

        acquireWakeLock()
        watchNetwork()
        player?.stop()
        val thisGeneration = ++generation
        player = StreamPlayer(newHost, newPort, maxRetryDelayMs) { state ->
            mainHandler.post { if (thisGeneration == generation) publish(state) }
        }.also { it.start() }

        isActive = true
        publish(connecting)
    }

    override fun onDestroy() {
        generation++
        player?.stop()
        player = null
        if (watchingNetwork) connectivity.unregisterNetworkCallback(networkCallback)
        watchingNetwork = false
        setWifiLocks(held = false)
        wakeLock?.release()
        wakeLock = null
        isActive = false
        currentState = null
        listener?.invoke()
        super.onDestroy()
    }

    private fun publish(state: State) {
        currentState = state
        setWifiLocks(held = state is State.Playing)
        getSystemService(NotificationManager::class.java).notify(NOTIFICATION_ID, notification(state))
        listener?.invoke()
    }

    /**
     * Joining a network (back on home Wi-Fi, say) is a good moment to look
     * for the server, so skip the rest of the current wait.
     */
    private fun onDefaultNetwork(network: Network) {
        if (network == defaultNetwork) return
        defaultNetwork = network
        player?.retryNow()
    }

    private fun watchNetwork() {
        if (watchingNetwork) return
        // Registering reports the current network straight away; remember it
        // so that report doesn't count as a change.
        defaultNetwork = connectivity.activeNetwork
        connectivity.registerDefaultNetworkCallback(networkCallback)
        watchingNetwork = true
    }

    private fun goForeground(state: State) {
        val notification = notification(state)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK)
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    private fun notification(state: State): Notification {
        val text = statusText(this, state)
        val openApp = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
            PendingIntent.FLAG_IMMUTABLE,
        )
        val builder = Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setContentIntent(openApp)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setCategory(Notification.CATEGORY_SERVICE)
        if (state is State.Waiting) {
            // The system counts down to the next try; no per-second updates needed.
            val retryAtWallClock = System.currentTimeMillis() + (state.retryAt - SystemClock.elapsedRealtime())
            builder.setWhen(retryAtWallClock)
                .setShowWhen(true)
                .setUsesChronometer(true)
                .setChronometerCountDown(true)
                .addAction(action(R.string.retry_now, ACTION_RETRY_NOW, requestCode = 2))
        } else {
            builder.setShowWhen(false)
        }
        builder.addAction(action(R.string.disconnect, ACTION_STOP, requestCode = 1))
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
        }
        return builder.build()
    }

    private fun action(title: Int, action: String, requestCode: Int): Notification.Action {
        val intent = PendingIntent.getService(
            this,
            requestCode,
            Intent(this, PlayerService::class.java).setAction(action),
            PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Action.Builder(
            Icon.createWithResource(this, R.drawable.ic_notification),
            getString(title),
            intent,
        ).build()
    }

    /**
     * Keeps the CPU running, so tries happen on time with the screen off.
     * Held until Disconnect, which on a docked phone can be days, so it has
     * no timeout.
     */
    @SuppressLint("WakelockTimeout")
    private fun acquireWakeLock() {
        if (wakeLock != null) return
        wakeLock = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "AudioSink:service")
            .apply { acquire() }
    }

    /**
     * Wi-Fi power saving causes stutter, so it is held off while audio plays,
     * but allowed while just waiting for the server.
     */
    private fun setWifiLocks(held: Boolean) {
        if (held == wifiLocks.isNotEmpty()) return
        if (!held) {
            wifiLocks.forEach { runCatching { it.release() } }
            wifiLocks.clear()
            return
        }
        val wifi = applicationContext.getSystemService(WifiManager::class.java)
        @Suppress("DEPRECATION")
        val modes = buildList {
            add(WifiManager.WIFI_MODE_FULL_HIGH_PERF)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) add(WifiManager.WIFI_MODE_FULL_LOW_LATENCY)
        }
        for (mode in modes) {
            wifiLocks += wifi.createWifiLock(mode, "AudioSink:playback").apply { acquire() }
        }
    }

    companion object {
        private const val ACTION_START = "dev.audiosink.action.START"
        private const val ACTION_STOP = "dev.audiosink.action.STOP"
        private const val ACTION_RETRY_NOW = "dev.audiosink.action.RETRY_NOW"
        private const val ACTION_SET_MAX_RETRY_DELAY = "dev.audiosink.action.SET_MAX_RETRY_DELAY"
        private const val EXTRA_HOST = "host"
        private const val EXTRA_PORT = "port"
        private const val EXTRA_MAX_RETRY_DELAY_MS = "max_retry_delay_ms"
        private const val CHANNEL_ID = "playback"
        private const val NOTIFICATION_ID = 1

        // Read and written on the main thread only.
        var isActive = false
            private set
        var currentState: State? = null
            private set
        var host = ""
            private set
        var port = 0
            private set

        /** Called on the main thread whenever [isActive] or [currentState] changes. */
        var listener: (() -> Unit)? = null

        fun start(context: Context, host: String, port: Int, maxRetryDelayMs: Long) {
            val intent = Intent(context, PlayerService::class.java)
                .setAction(ACTION_START)
                .putExtra(EXTRA_HOST, host)
                .putExtra(EXTRA_PORT, port)
                .putExtra(EXTRA_MAX_RETRY_DELAY_MS, maxRetryDelayMs)
            context.startForegroundService(intent)
        }

        fun stop(context: Context) {
            context.stopService(Intent(context, PlayerService::class.java))
        }

        fun retryNow(context: Context) {
            context.startService(Intent(context, PlayerService::class.java).setAction(ACTION_RETRY_NOW))
        }

        fun setMaxRetryDelay(context: Context, ms: Long) {
            val intent = Intent(context, PlayerService::class.java)
                .setAction(ACTION_SET_MAX_RETRY_DELAY)
                .putExtra(EXTRA_MAX_RETRY_DELAY_MS, ms)
            context.startService(intent)
        }

        /** One line describing [state], for the screen and the notification. */
        fun statusText(context: Context, state: State? = currentState): String = when (state) {
            null -> context.getString(R.string.status_idle)
            is State.Connecting -> context.getString(R.string.status_connecting, host, port)
            is State.Playing -> context.getString(
                R.string.status_playing,
                host,
                port,
                state.codec,
                state.rate,
                context.getString(if (state.channels == 1) R.string.mono else R.string.stereo),
            )
            is State.Waiting -> context.getString(R.string.status_waiting, host, port, state.reason)
        }
    }
}
