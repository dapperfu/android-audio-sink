package dev.audiosink

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.TextView

class MainActivity : Activity() {
    private lateinit var hostInput: EditText
    private lateinit var portInput: EditText
    private lateinit var connectButton: Button
    private lateinit var statusText: TextView
    private val prefs by lazy { getSharedPreferences("connection", MODE_PRIVATE) }

    @SuppressLint("SetTextI18n") // A port number is not locale-formatted.
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(R.layout.activity_main)
        hostInput = findViewById(R.id.host)
        portInput = findViewById(R.id.port)
        connectButton = findViewById(R.id.connect)
        statusText = findViewById(R.id.status)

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
        requestNotificationPermission()
    }

    override fun onStart() {
        super.onStart()
        PlayerService.listener = ::render
        render()
    }

    override fun onStop() {
        PlayerService.listener = null
        super.onStop()
    }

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
        PlayerService.start(this, host, port)
    }

    private fun render() {
        val active = PlayerService.isActive
        connectButton.setText(if (active) R.string.disconnect else R.string.connect)
        hostInput.isEnabled = !active
        portInput.isEnabled = !active
        statusText.text = PlayerService.currentStatus.ifEmpty { getString(R.string.status_idle) }
    }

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
        const val DEFAULT_PORT = 4010
    }
}
