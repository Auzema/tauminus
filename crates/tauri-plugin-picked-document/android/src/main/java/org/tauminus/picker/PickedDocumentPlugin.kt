// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

package org.tauminus.picker

import android.app.Activity
import android.net.Uri
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin

@InvokeArg
class StageArgs {
    lateinit var uri: String
    var destinationFd: Int = -1
    var limit: Long = 0
}

@TauriPlugin
class PickedDocumentPlugin(private val activity: Activity) : Plugin(activity) {
    private val reads = ProviderReads(30_000)

    @Command
    fun stage(invoke: Invoke) {
        try {
            val args = invoke.parseArgs(StageArgs::class.java)
            reads.start(activity.contentResolver, Uri.parse(args.uri), args.destinationFd, args.limit,
                object : ProviderReads.Reply {
                    override fun complete(name: String) = invoke.resolve(JSObject().apply { put("name", name) })
                    override fun reject(message: String) = invoke.reject(message)
                })
        } catch (_: Exception) {
            invoke.reject("The selected document could not be read.")
        }
    }

    @Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
    override fun onDestroy() = reads.cancel()
}
