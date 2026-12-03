package com.csqtt.client

import com.csqtt.client.ui.utils.encryptCsqttPayload
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Test

/**
 * Единственный источник подключения — ссылка `csqtt://`. Ручной адрес сервера и пароль
 * удалены, поэтому без ссылки источника нет вовсе, а с валидной ссылкой адрес, порт и
 * пароль приходят только из неё.
 */
class ConnectionSourceTest {

    private fun enc(plain: String): String = "csqtt://" + encryptCsqttPayload(plain)

    @Test
    fun `missing link has no connection source`() {
        assertNull(resolveConnectionSourceFrom(link = null))
        assertNull(resolveConnectionSourceFrom(link = ""))
        assertNull(resolveConnectionSourceFrom(link = "не-ссылка"))
    }

    @Test
    fun `valid link produces a source with the password from the link`() {
        val link = enc("connect?v=2&host=203.0.113.7&peer=46000&password=client-pass")
        val source = resolveConnectionSourceFrom(link = link)

        assertNotNull(source)
        assertEquals("203.0.113.7:46000", source!!.peer)
        assertEquals("client-pass", source.password)
    }

    @Test
    fun `a link that still carries manual hashes is rejected`() {
        val link = enc("connect?v=2&host=vps.example&peer=46000&hashes=abcdefghijklmnop1")
        assertNull(resolveConnectionSourceFrom(link = link))
    }

    @Test
    fun `a token in the link does not affect the route source`() {
        val link = enc("connect?v=2&host=vps.example&peer=46000&token=vk1.aBc-_%2B9")
        val source = resolveConnectionSourceFrom(link = link)!!

        assertEquals("vps.example:46000", source.peer)
    }
}
