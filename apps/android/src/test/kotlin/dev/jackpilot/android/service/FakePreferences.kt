package dev.jackpilot.android.service

import android.content.SharedPreferences
import android.content.SharedPreferences.OnSharedPreferenceChangeListener

/** What Android would write to a file. */
class FakePreferences : SharedPreferences {
    val values = mutableMapOf<String, Any?>()

    /** Nothing gets on the disk. */
    var isFull = false

    @Synchronized
    override fun getAll(): Map<String, *> = values.toMap()
    override fun contains(key: String) = key in all
    override fun edit(): SharedPreferences.Editor = Editor()

    override fun getString(key: String, default: String?) = unused()
    override fun getStringSet(key: String, default: Set<String>?) = unused()
    override fun getInt(key: String, default: Int) = unused()
    override fun getLong(key: String, default: Long) = unused()
    override fun getFloat(key: String, default: Float) = unused()
    override fun getBoolean(key: String, default: Boolean) = unused()
    override fun registerOnSharedPreferenceChangeListener(l: OnSharedPreferenceChangeListener) =
        unused()

    override fun unregisterOnSharedPreferenceChangeListener(l: OnSharedPreferenceChangeListener) =
        unused()

    private fun unused(): Nothing = throw UnsupportedOperationException()

    private inner class Editor : SharedPreferences.Editor {
        private val changes = mutableMapOf<String, Any?>()
        private var clears = false

        private fun put(key: String, value: Any?) = apply { changes[key] = value }

        override fun putString(key: String, value: String?) = put(key, value)
        override fun putStringSet(key: String, value: Set<String>?) = put(key, value)
        override fun putInt(key: String, value: Int) = put(key, value)
        override fun putLong(key: String, value: Long) = put(key, value)
        override fun putFloat(key: String, value: Float) = put(key, value)
        override fun putBoolean(key: String, value: Boolean) = put(key, value)
        override fun remove(key: String) = put(key, null)

        // Android clears first too, whatever the order of the calls was.
        override fun clear() = apply { clears = true }

        override fun apply() {
            commit()
        }

        override fun commit(): Boolean = synchronized(this@FakePreferences) {
            if (isFull) return false
            if (clears) values.clear()
            for ((key, value) in changes) if (value == null) values -= key else values[key] = value
            true
        }
    }
}
