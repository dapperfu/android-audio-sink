package dev.audiosink

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.view.View
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.EditText
import android.widget.Spinner
import android.widget.Switch
import android.widget.TextView
import dev.audiosink.StreamPlayer.State

class MainActivity : Activity() {
    private lateinit var hostInput: EditText
    private lateinit var portInput: EditText
    private lateinit var connectButton: Button
    private lateinit var statusText: TextView
    private lateinit var retryLimit: Spinner
    private lateinit var retryStatus: TextView
    private lateinit var retryNowButton: Button
    private lateinit var micSwitch: Switch
    private lateinit var micStatus: TextView
    private val prefs by lazy { getSharedPreferences("connection", MODE_PRIVATE) }
    private val handler = Handler(Looper.getMainLooper())
    private val tick = Runnable { render() }

    /** Sends the microphone; exists only while this screen has focus. See [updateMic]. */
    private var mic: MicStreamer? = null
    private var micState: MicStreamer.State? = null
    /** Discards late reports from a streamer that was already stopped. */
    private var micGeneration = 0
    private var hasFocus = false
    /** The user turned the microphone permission down. */
    private var micDenied = false

    @SuppressLint("SetTextI18n") // A port number is not locale-formatted.
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        hostInput = findViewById(R.id.host)
        portInput = findViewById(R.id.port)
        connectButton = findViewById(R.id.connect)
        statusText = findViewById(R.id.status)
        retryLimit = findViewById(R.id.retry_limit)
        retryStatus = findViewById(R.id.retry_status)
        retryNowButton = findViewById(R.id.retry_now)
        micSwitch = findViewById(R.id.mic_switch)
        micStatus = findViewById(R.id.mic_status)

        if (savedInstanceState == null) {
            hostInput.setText(prefs.getString(KEY_HOST, ""))
            portInput.setText(prefs.getInt(KEY_PORT, DEFAULT_PORT).toString())
        }
        connectButton.setOnClickListener {
            if (PlayerService.isActive) PlayerService.stop(this) else connect()
        }
        portInput.setOnEditorActionListener { _, actionId, _ ->
            (actionId == EditorInfo.IME_ACTION_GO).also { if (it) connect() }
        }
        retryNowButton.setOnClickListener { PlayerService.retryNow(this) }
        setUpRetryLimit()
        setUpMic()
        requestNotificationPermission()
    }

    override fun onStart() {
        super.onStart()
        PlayerService.listener = ::render
        render()
    }

    override fun onResume() {
        super.onResume()
        hasFocus = true
        updateMic()
    }

    override fun onPause() {
        hasFocus = false
        updateMic()
        super.onPause()
    }

    override fun onStop() {
        PlayerService.listener = null
        handler.removeCallbacks(tick)
        super.onStop()
    }

    private fun setUpMic() {
        micSwitch.isChecked = prefs.getBoolean(KEY_MIC, false) && hasMicPermission()
        micSwitch.setOnCheckedChangeListener { _, on ->
            prefs.edit().putBoolean(KEY_MIC, on).apply()
            if (on) {
                micDenied = false
                if (!hasMicPermission()) requestPermissions(arrayOf(Manifest.permission.RECORD_AUDIO), REQUEST_MIC)
            }
            updateMic()
        }
        // Once the user has refused twice, Android stops asking; the setting is in the app's details.
        micStatus.setOnClickListener {
            if (micDenied) {
                startActivity(
                    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)),
                )
            }
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode != REQUEST_MIC || hasMicPermission()) return
        micSwitch.isChecked = false
        micDenied = true
        renderMic()
    }

    private fun hasMicPermission() =
        checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED

    /**
     * Sends the microphone while this screen has focus, the switch is on, the
     * app may record, and the app is connected (or trying to connect) to a
     * server. Android only lets the app record in the foreground, so losing
     * focus stops it.
     */
    private fun updateMic() {
        val wanted = hasFocus && micSwitch.isChecked && hasMicPermission() && PlayerService.isActive
        val current = mic
        if (!wanted) {
            if (current != null) {
                current.stop()
                mic = null
                micState = null
                micGeneration++
            }
        } else if (current == null || current.host != PlayerService.host || current.port != PlayerService.port) {
            current?.stop()
            val generation = ++micGeneration
            micState = MicStreamer.State.Connecting
            mic = MicStreamer(PlayerService.host, PlayerService.port) { state ->
                handler.post {
                    if (generation == micGeneration) {
                        micState = state
                        renderMic()
                    }
                }
            }.also { it.start() }
        }
        renderMic()
    }

    private fun renderMic() {
        micStatus.text = when {
            !micSwitch.isChecked -> getString(if (micDenied) R.string.mic_status_denied else R.string.mic_status_off)
            !PlayerService.isActive -> getString(R.string.mic_status_not_connected)
            else -> when (val state = micState) {
                null, MicStreamer.State.Connecting -> getString(R.string.mic_status_connecting)
                is MicStreamer.State.Sending -> getString(R.string.mic_status_sending, state.codec, state.rate)
                is MicStreamer.State.Waiting -> getString(R.string.mic_status_waiting, state.reason)
            }
        }
    }

    private fun setUpRetryLimit() {
        val choices = StreamPlayer.MAX_RETRY_DELAY_CHOICES_MS
        ArrayAdapter.createFromResource(this, R.array.retry_limit_labels, android.R.layout.simple_spinner_item)
            .also { it.setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item) }
            .let { retryLimit.adapter = it }
        val saved = maxRetryDelayMs()
        retryLimit.setSelection(choices.indexOf(saved).coerceAtLeast(0))
        retryLimit.onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
            override fun onItemSelected(parent: AdapterView<*>?, view: View?, position: Int, id: Long) {
                val ms = choices[position]
                if (ms == maxRetryDelayMs()) return
                prefs.edit().putLong(KEY_MAX_RETRY_DELAY_MS, ms).apply()
                if (PlayerService.isActive) PlayerService.setMaxRetryDelay(this@MainActivity, ms)
            }

            override fun onNothingSelected(parent: AdapterView<*>?) = Unit
        }
    }

    private fun maxRetryDelayMs(): Long =
        prefs.getLong(KEY_MAX_RETRY_DELAY_MS, StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS)
            .takeIf { it in StreamPlayer.MAX_RETRY_DELAY_CHOICES_MS }
            ?: StreamPlayer.DEFAULT_MAX_RETRY_DELAY_MS

    private fun connect() {
        val host = hostInput.text.toString().trim()
        val port = portInput.text.toString().trim().toIntOrNull()
        if (host.isEmpty()) {
            hostInput.error = getString(R.string.error_host)
            return
        }
        if (port == null || port !in 1..65535) {
            portInput.error = getString(R.string.error_port)
            return
        }
        prefs.edit().putString(KEY_HOST, host).putInt(KEY_PORT, port).apply()
        getSystemService(InputMethodManager::class.java)
            .hideSoftInputFromWindow(portInput.windowToken, 0)
        PlayerService.start(this, host, port, maxRetryDelayMs())
    }

    private fun render() {
        handler.removeCallbacks(tick)
        val active = PlayerService.isActive
        val state = PlayerService.currentState
        connectButton.setText(if (active) R.string.disconnect else R.string.connect)
        hostInput.isEnabled = !active
        portInput.isEnabled = !active
        statusText.text = PlayerService.statusText(this)

        retryStatus.text = when (state) {
            null -> getString(R.string.retry_status_idle)
            is State.Playing -> getString(R.string.retry_status_connected)
            is State.Connecting -> getString(R.string.retry_status_trying, state.attempt)
            is State.Waiting -> {
                val remainingMs = (state.retryAt - SystemClock.elapsedRealtime()).coerceAtLeast(0)
                // Redraw on the next whole second so the countdown ticks evenly;
                // at zero, the player is about to report its next try.
                handler.postDelayed(tick, if (remainingMs > 0) remainingMs % 1000 + 1 else 250)
                resources.getQuantityString(
                    R.plurals.retry_status_waiting,
                    state.failures,
                    state.failures,
                    formatSeconds((remainingMs + 999) / 1000),
                )
            }
        }
        retryNowButton.isEnabled = state is State.Waiting
        // Connect and Disconnect start and stop the microphone too.
        updateMic()
    }

    private fun formatSeconds(seconds: Long): String =
        if (seconds < 60) getString(R.string.duration_seconds, seconds)
        else getString(R.string.duration_minutes_seconds, seconds / 60, seconds % 60)

    /** Android 13+ hides the playback notification (with its Disconnect button) without this. */
    private fun requestNotificationPermission() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        }
    }

    private companion object {
        const val KEY_HOST = "host"
        const val KEY_PORT = "port"
        const val KEY_MAX_RETRY_DELAY_MS = "max_retry_delay_ms"
        const val KEY_MIC = "mic"
        const val DEFAULT_PORT = 4010
        const val REQUEST_MIC = 1
    }
}
