// Ember's Android host (FR-L36, #770).
//
// compose-rust generates an Activity like this one for an application that has none. Ember
// keeps its own because two things are the platform's to say and the toolkit has no way to
// say them yet: where the data directory is, and the launch settings of a debug run. Back is
// the toolkit's: the renderer turns the system back into `BackRequested` on the shell's root
// (ember-units/ember-client/src/app/ui/back.rs). Everything else is the generated Activity's text for compose-rust v0.0.6: Kotlin owns the process and the frame
// loop, the interpreter draws the Host's tree in a ComposeView, and Rust runs as a cdylib in
// the same process. When the toolkit changes its generated Activity, this file follows it.
//
// Nothing here decides how a control looks or behaves (INTENT D25).
//
// The package and the library name are the packager's, not Ember's: dx puts the Activity in
// `dev.dioxus.main` and names the cdylib `libmain.so` whatever the application id is
// (`dev.darkpyonix.ember`, from Dioxus.toml).
package dev.dioxus.main

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ApplicationInfo
import android.os.Bundle
import android.os.PowerManager
import android.system.Os
import androidx.activity.ComponentActivity
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.ComposeView
import dev.darkpyonix.composerust.runtime.ComposeRustContent
import dev.darkpyonix.composerust.ui.platform.AndroidNotifications
import dev.darkpyonix.composerust.ui.platform.ComposeRustRuntime
import dev.darkpyonix.composerust.ui.platform.installSystemChrome
import dev.darkpyonix.composerust.ui.platform.installZoomLevelStore

class MainActivity : ComponentActivity() {
    // Registered before the Activity starts, which is the only time the platform allows.
    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) {
            AndroidNotifications.permissionAnswered()
        }

    // Android's battery saver, on or off (ember-units/ember-client/src/core/client.rs, #229):
    // while it is on, the transport sends no keepalives.
    private external fun emberPowerSave(on: Boolean)

    private val powerSaveReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            reportPowerSave()
        }
    }

    private fun reportPowerSave() {
        val power = getSystemService(Context.POWER_SERVICE) as PowerManager
        emberPowerSave(power.isPowerSaveMode)
    }

    // The app went to the background (onStop) or came back (onStart), with the battery saver
    // as it is then (ember-units/ember-client/src/app/android.rs): push pauses while the app
    // is in the background and resumes, catching up, when it returns.
    private external fun emberLifecycle(background: Boolean, powerSave: Boolean)

    private fun reportLifecycle(background: Boolean) {
        val power = getSystemService(Context.POWER_SERVICE) as PowerManager
        emberLifecycle(background, power.isPowerSaveMode)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        installSystemChrome(this)
        installZoomLevelStore(this)
        super.onCreate(savedInstanceState)
        // The Host starts inside the library load below and lives as long as the process, so
        // its settings are in the environment before the first load and are not read again.
        if (!ComposeRustRuntime.isStarted) {
            exportSettings()
        }
        ComposeRustRuntime.load("main")
        AndroidNotifications.install(this) {
            notificationPermission.launch("android.permission.POST_NOTIFICATIONS")
        }
        AndroidNotifications.handle(intent)
        val host = ComposeRustRuntime.host()
        ComposeRustRuntime.attached()
        val view = ComposeView(this)
        view.setContent {
            // The whole window: the renderer keeps the page off the system bars itself.
            ComposeRustContent(host, Modifier.fillMaxSize())
        }
        setContentView(view)
        // The battery saver now, and every change while this Activity lives.
        registerReceiver(powerSaveReceiver, IntentFilter(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED))
        reportPowerSave()
    }

    // The settings the desktop reads from its environment, under the same names.
    private fun exportSettings() {
        // Cache, prefs and exports live in the application's own files directory.
        Os.setenv("EMBER_DATA_DIR", filesDir.absolutePath, true)
        // Launch settings come from the intent in a debuggable build only, so that another
        // application cannot point a released Ember at a server of its choosing.
        val debuggable = (applicationInfo.flags and ApplicationInfo.FLAG_DEBUGGABLE) != 0
        if (!debuggable) return
        for (name in arrayOf("EMBER_DEMO_DATA", "EMBER_SERVER_URL", "EMBER_CR_SHELL", "EMBER_CR_ROUTE")) {
            intent.getStringExtra(name)?.let { Os.setenv(name, it, true) }
        }
    }

    override fun onStart() {
        super.onStart()
        ComposeRustRuntime.start()
        reportLifecycle(false)
    }

    override fun onStop() {
        reportLifecycle(true)
        ComposeRustRuntime.stop()
        super.onStop()
    }

    // A press on a notification while this Activity is already running.
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        AndroidNotifications.handle(intent)
    }

    override fun onDestroy() {
        // The process may stay without an Activity, and a worker's notification still has to
        // go out from it.
        unregisterReceiver(powerSaveReceiver)
        ComposeRustRuntime.detached()
        super.onDestroy()
    }
}
