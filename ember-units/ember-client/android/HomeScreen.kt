// The shortcuts of installed web-screen apps (SPEC FR-L41.6 (5) to (7), #1243): the calls that Rust
// (`drivers/ember-platform/src/home_screen/android.rs`) makes, and what the system tells it back.
// What is pinned, and when, is decided in Rust (`src/app/home_apps.rs`).
//
// scripts/build-android.sh puts this file into the generated project.
package dev.darkpyonix.ember

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.BitmapFactory
import android.graphics.drawable.Icon
import android.net.Uri
import android.os.Build
import androidx.core.content.ContextCompat

object HomeScreen {
    private const val TAKEN = "dev.darkpyonix.ember.SHORTCUT_TAKEN"

    private lateinit var app: Context

    /** Called once the library is loaded, by each Activity of the process. */
    fun start(context: Context) {
        if (::app.isInitialized) return
        app = context.applicationContext
        // The launcher reports a shortcut the user took, and nothing when the user refuses.
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = taken()
        }
        ContextCompat.registerReceiver(app, receiver, IntentFilter(TAKEN), ContextCompat.RECEIVER_NOT_EXPORTED)
        attach()
    }

    /** Hands the address of a tapped shortcut to Rust. */
    fun handle(intent: Intent?) {
        val address = intent?.data ?: return
        if (intent.action == Intent.ACTION_VIEW && address.scheme == "ember-app") tapped(address.toString())
    }

    @JvmStatic private external fun attach()
    @JvmStatic private external fun taken()
    @JvmStatic private external fun tapped(address: String)

    // Pinned shortcuts came with Android 8.
    private fun manager(): ShortcutManager? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) app.getSystemService(ShortcutManager::class.java) else null

    @JvmStatic fun canPin(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && manager()?.isRequestPinShortcutSupported == true

    /** The ids the launcher holds, with a space between them. */
    @JvmStatic fun held(): String =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            manager()?.pinnedShortcuts.orEmpty().joinToString(" ") { it.id }
        } else {
            ""
        }

    @JvmStatic fun pin(id: String, label: String, action: String, pkg: String, cls: String, data: String, icon: String?) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val open = Intent(action, Uri.parse(data)).setClassName(pkg, cls)
        val shortcut = ShortcutInfo.Builder(app, id).setShortLabel(label).setIntent(open)
        icon?.let(BitmapFactory::decodeFile)?.let { shortcut.setIcon(Icon.createWithBitmap(it)) }
        val report = PendingIntent.getBroadcast(app, 0, Intent(TAKEN).setPackage(app.packageName), PendingIntent.FLAG_IMMUTABLE)
        manager()?.requestPinShortcut(shortcut.build(), report.intentSender)
    }

    @JvmStatic fun disable(id: String, message: String) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) manager()?.disableShortcuts(listOf(id), message)
    }
}
