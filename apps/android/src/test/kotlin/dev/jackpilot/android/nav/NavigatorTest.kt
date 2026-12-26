package dev.jackpilot.android.nav

import kotlin.test.Test
import kotlin.test.assertEquals

class NavigatorTest {
    @Test
    fun `the open screens go back one by one and can be saved`() {
        val navigator = Navigator()
        navigator.back()
        assertEquals(listOf<Screen>(Screen.Home), navigator.stack)

        val chat = Screen.Chat("s1", "devices")
        navigator.open(chat)
        navigator.open(chat)
        navigator.open(Screen.Audit)
        navigator.open(Screen.Devices)
        val all = listOf(Screen.Home, chat, Screen.Audit, Screen.Devices)
        assertEquals(all, navigator.stack)
        assertEquals(all, Navigator.restore(navigator.save()).stack)

        navigator.back()
        assertEquals(Screen.Audit, navigator.current)
        navigator.reset()
        assertEquals(listOf<Screen>(Screen.Home), navigator.stack)
    }
}
