package com.idesk.tunnel

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

// Exercise the real preference and permission checks from adb on debug builds only.
class DebugBootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == "com.idesk.tunnel.DEBUG_BOOT_COMPLETED") {
            BootReceiver().onReceive(context, Intent(Intent.ACTION_BOOT_COMPLETED))
        }
    }
}
