package com.csqtt.client

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

class VkJoinBootstrapPolicyTest {
    private fun call(
        hash: String = "abcdef0123456789",
        callId: String = "call-1",
        joinLink: String = "https://vk.ru/call/join/$hash",
    ) = VkCallEntry(
        callId = callId,
        hash = hash,
        joinLink = joinLink,
        createdAtMs = 1_000L,
        tokenFp = "fp-1",
    )

    private fun decodePayload(command: String): JSONObject {
        val prefix = "${VkJoinBootstrapPolicy.COMMAND}:"
        assertTrue("command must start with the contract prefix: $command", command.startsWith(prefix))
        assertFalse("payload must not contain line breaks", command.contains('\n'))
        val payload = command.removePrefix(prefix)
        val json = String(Base64.getDecoder().decode(payload), Charsets.UTF_8)
        return JSONObject(json)
    }

    @Test
    fun encodesTheRustContractShape() {
        val command = VkJoinBootstrapPolicy.encode(
            token = "vk1.a.token",
            generationId = 42L,
            calls = listOf(
                call(hash = "hashaa0123456789", callId = "call-a"),
                call(hash = "hashbb0123456789", callId = "call-b"),
            ),
        )

        val json = decodePayload(requireNotNull(command))
        assertEquals(1, json.getInt("v"))
        assertEquals("vk1.a.token", json.getString("token"))
        assertEquals(42L, json.getLong("generation_id"))
        val calls = json.getJSONArray("calls")
        assertEquals(2, calls.length())
        val first = calls.getJSONObject(0)
        assertEquals("hashaa0123456789", first.getString("hash"))
        assertEquals("call-a", first.getString("call_id"))
        assertEquals("https://vk.ru/call/join/hashaa0123456789", first.getString("join_link"))
        // Журнальный ключ — только факт команды, тело в строку не попадает.
        assertEquals("VK_JOIN_BOOTSTRAP:<redacted>", VkJoinBootstrapPolicy.redact(command))
    }

    @Test
    fun keepsTheDeclaredCallOrder() {
        val command = VkJoinBootstrapPolicy.encode(
            token = "vk1",
            generationId = 0L,
            calls = listOf(
                call(hash = "first00123456789", callId = "call-first"),
                call(hash = "second0123456789", callId = "call-second"),
            ),
        )

        val hashes = decodePayload(requireNotNull(command)).getJSONArray("calls")
        assertEquals("first00123456789", hashes.getJSONObject(0).getString("hash"))
        assertEquals("second0123456789", hashes.getJSONObject(1).getString("hash"))
    }

    @Test
    fun rejectsMissingOrNegativeInputs() {
        assertNull(VkJoinBootstrapPolicy.encode("", 1L, listOf(call())))
        assertNull(VkJoinBootstrapPolicy.encode("   ", 1L, listOf(call())))
        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, emptyList()))
        assertNull(VkJoinBootstrapPolicy.encode("vk1", -1L, listOf(call())))
    }

    @Test
    fun rejectsMalformedCalls() {
        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, listOf(call(hash = ""))))
        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, listOf(call(callId = " "))))
        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, listOf(call(joinLink = "http://vk.ru/call/join/x"))))
        assertNull(
            VkJoinBootstrapPolicy.encode(
                "vk1",
                1L,
                listOf(
                    call(hash = "duphash000000001", callId = "a"),
                    call(hash = "duphash000000001", callId = "b"),
                ),
            ),
        )
    }

    @Test
    fun rejectsDuplicateCallIdsAndForeignJoinLinks() {
        assertNull(
            VkJoinBootstrapPolicy.encode(
                "vk1",
                1L,
                listOf(
                    call(hash = "duphash000000001", callId = "same"),
                    call(hash = "duphash000000002", callId = "same"),
                ),
            ),
        )
        assertNull(
            VkJoinBootstrapPolicy.encode(
                "vk1",
                1L,
                listOf(call(joinLink = "https://example.com/call/join/abcdef0123456789")),
            ),
        )
        assertNull(
            VkJoinBootstrapPolicy.encode(
                "vk1",
                1L,
                listOf(call(joinLink = "https://vk.ru/call/join/other0123456789")),
            ),
        )
    }

    @Test
    fun rejectsTokenWithSpacesOrAboveTheContractLimit() {
        assertNull(VkJoinBootstrapPolicy.encode("vk1 token", 1L, listOf(call())))
        assertNull(VkJoinBootstrapPolicy.encode("v".repeat(4_097), 1L, listOf(call())))
        assertNull(VkJoinBootstrapPolicy.encode("vk1\n", 1L, listOf(call())))
    }

    @Test
    fun rejectsTooManyCalls() {
        val calls = (0..VkJoinBootstrapPolicy.MAX_CALLS).map { index ->
            call(hash = "hash" + "%013d".format(index), callId = "call-$index")
        }

        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, calls))
    }

    @Test
    fun rejectsPayloadsAboveTheContractLimit() {
        val calls = (0 until VkJoinBootstrapPolicy.MAX_CALLS).map { index ->
            val hugeHash = "h".repeat(8_000) + index
            call(
                hash = hugeHash,
                callId = "call-$index",
                joinLink = "https://vk.ru/call/join/$hugeHash",
            )
        }

        // Размер проверяет только `encode`: `validate` отвечает за поля, а не за длину
        // закодированного payload'а.
        assertNull(VkJoinBootstrapPolicy.validate("vk1", 1L, calls))
        assertNull(VkJoinBootstrapPolicy.encode("vk1", 1L, calls))
    }

    @Test
    fun validationAcceptsAWellFormedBootstrap() {
        assertNull(
            VkJoinBootstrapPolicy.validate(
                token = "vk1",
                generationId = 7L,
                calls = listOf(call()),
            ),
        )
    }

    @Test
    fun redactsBothBootstrapCommandsWithoutTouchingOrdinaryLines() {
        val line = "stdin VK_JOIN_BOOTSTRAP:eyJ2IjoxfQ== tail"

        assertEquals(
            "stdin VK_JOIN_BOOTSTRAP:<redacted> tail",
            VkJoinBootstrapPolicy.redact(line),
        )
        assertEquals(
            "VK_JS_BOOTSTRAP:<redacted>",
            VkJoinBootstrapPolicy.redact("VK_JS_BOOTSTRAP:eyJ0b2tlbiI6InZrMSJ9"),
        )
        assertEquals(
            "[OK] Обычная строка журнала",
            VkJoinBootstrapPolicy.redact("[OK] Обычная строка журнала"),
        )
    }

    @Test
    fun redactsJsonTokenEvenWhenItLeaksIntoALogLine() {
        val redacted = VkJoinBootstrapPolicy.redact("""{"token":"vk1.secret","v":1}""")

        assertFalse(redacted.contains("vk1.secret"))
        assertTrue(redacted.contains("""
            "token":"<redacted>"
        """.trimIndent()))
    }
}
