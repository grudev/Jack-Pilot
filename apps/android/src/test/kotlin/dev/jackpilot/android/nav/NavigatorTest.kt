package dev.jackpilot.android.nav

import dev.jackpilot.android.notify.Target
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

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
        navigator.open(Screen.Push)
        navigator.open(Screen.Devices)
        val all = listOf(Screen.Home, chat, Screen.Audit, Screen.Push, Screen.Devices)
        assertEquals(all, navigator.stack)
        assertEquals(all, Navigator.restore(navigator.save()).stack)

        navigator.back()
        assertEquals(Screen.Push, navigator.current)
        navigator.reset()
        assertEquals(listOf<Screen>(Screen.Home), navigator.stack)
    }

    @Test
    fun `a tap on a notification leads to one chat of the session`() {
        val navigator = Navigator()
        navigator.open(Screen.Audit)
        navigator.go(Target.Session("s1", "login-fix", 41))
        val chat = Screen.Chat("s1", "login-fix")
        assertEquals(listOf(Screen.Home, chat), navigator.stack)
        assertEquals("s1" to 41L, navigator.goal?.let { it.session to it.seq })
        navigator.arrived()
        assertNull(navigator.goal)

        // The chat that is open stays, whatever the session is called by now.
        navigator.open(Screen.Devices)
        navigator.go(Target.Session("s1", "another name", 58))
        assertEquals(listOf(Screen.Home, chat), navigator.stack)
        assertEquals(58L, navigator.goal?.seq)

        navigator.go(Target.Session("s2", "docs", 3))
        assertEquals(listOf(Screen.Home, Screen.Chat("s2", "docs")), navigator.stack)
        navigator.go(Target.Devices)
        navigator.go(Target.App)
        assertEquals(Screen.Devices, navigator.current)
        navigator.reset()
        assertNull(navigator.goal)
    }

    @Test
    fun `only a screen that was left loses its place`() {
        val chat = Screen.Chat("s1", "login-fix")
        val under = listOf(Screen.Home, chat)

        assertEquals(emptyList(), left(listOf(Screen.Home), under))
        assertEquals(emptyList(), left(under, under + Screen.Audit))
        assertEquals(listOf(chat.toString()), left(under, listOf(Screen.Home)))
    }
}
