package com.csqtt.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VkAutoFallbackPolicyTest {
    @Test
    fun onlyVkRejectionOrNoCallsFallsBack() {
        assertEquals(
            VkFallbackDecision.FALLBACK,
            VkAutoFallbackPolicy.onStartFailure(
                failure = VkAutoCallsFailure.VK_REJECTED,
                hasToken = true,
                tokenInvalid = false,
            ),
        )
        assertEquals(
            VkFallbackDecision.FALLBACK,
            VkAutoFallbackPolicy.onStartFailure(
                failure = VkAutoCallsFailure.NO_CALLS,
                hasToken = true,
                tokenInvalid = false,
            ),
        )
    }

    @Test
    fun transportAndRateLimitKeepTheCurrentMode() {
        listOf(VkAutoCallsFailure.TRANSPORT, VkAutoCallsFailure.RATE_LIMIT).forEach { failure ->
            assertEquals(
                VkFallbackDecision.STOP_TRANSIENT,
                VkAutoFallbackPolicy.onStartFailure(
                    failure = failure,
                    hasToken = true,
                    tokenInvalid = false,
                ),
            )
        }
    }

    @Test
    fun noTokenAndInvalidTokenNeverFallBack() {
        assertEquals(
            VkFallbackDecision.STOP_NO_TOKEN,
            VkAutoFallbackPolicy.onStartFailure(
                failure = VkAutoCallsFailure.NO_TOKEN,
                hasToken = false,
                tokenInvalid = false,
            ),
        )
        assertEquals(
            VkFallbackDecision.STOP_TOKEN_INVALID,
            VkAutoFallbackPolicy.onStartFailure(
                failure = VkAutoCallsFailure.TOKEN_INVALID,
                hasToken = true,
                tokenInvalid = true,
            ),
        )
    }

    @Test
    fun runtimeUsesTheSameFailureClassification() {
        assertEquals(
            VkFallbackDecision.FALLBACK,
            VkAutoFallbackPolicy.onRuntimeExhausted(
                failure = VkAutoCallsFailure.NO_CALLS,
                hasToken = true,
                tokenInvalid = false,
            ),
        )
        assertEquals(
            VkFallbackDecision.STOP_TRANSIENT,
            VkAutoFallbackPolicy.onRuntimeExhausted(
                failure = VkAutoCallsFailure.RATE_LIMIT,
                hasToken = true,
                tokenInvalid = false,
            ),
        )
        assertEquals(
            VkFallbackDecision.STOP_TOKEN_INVALID,
            VkAutoFallbackPolicy.onRuntimeExhausted(
                failure = VkAutoCallsFailure.TOKEN_INVALID,
                hasToken = true,
                tokenInvalid = true,
            ),
        )
    }

    @Test
    fun fallbackableMatchesTheVkSideOnly() {
        assertTrue(VkAutoFallbackPolicy.isFallbackable(VkAutoCallsFailure.VK_REJECTED))
        assertTrue(VkAutoFallbackPolicy.isFallbackable(VkAutoCallsFailure.NO_CALLS))
        assertFalse(VkAutoFallbackPolicy.isFallbackable(VkAutoCallsFailure.TRANSPORT))
        assertFalse(VkAutoFallbackPolicy.isFallbackable(VkAutoCallsFailure.RATE_LIMIT))
        assertFalse(VkAutoFallbackPolicy.isFallbackable(VkAutoCallsFailure.TOKEN_INVALID))
    }

    @Test
    fun resumeOnlyForTheSameProfileAlreadyInAutoJs() {
        assertTrue(
            shouldResumeAutoJs(
                resumeAutoJs = true,
                currentProfile = 7,
                currentHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                profile = 7,
            ),
        )
        assertFalse(
            shouldResumeAutoJs(
                resumeAutoJs = false,
                currentProfile = 7,
                currentHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                profile = 7,
            ),
        )
        assertFalse(
            shouldResumeAutoJs(
                resumeAutoJs = true,
                currentProfile = 8,
                currentHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                profile = 7,
            ),
        )
        assertFalse(
            shouldResumeAutoJs(
                resumeAutoJs = true,
                currentProfile = 7,
                currentHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_API,
                profile = 7,
            ),
        )
    }

    @Test
    fun transientFallbackParamsCarryEmptyHashesAndBothAutoJsModes() {
        val previous = TunnelParams(
            peer = "peer",
            vkHashes = "hash-a,hash-b",
            workersPerHash = 10,
            port = 0,
            profile = 7,
            vkAuthMode = CsqttConstants.VkAuth.MODE_AUTO_API,
            vkHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_API,
            vkAccessToken = "old-token",
        )
        val fallback = previous.withAutoJsFallback(
            token = "token",
            generationId = 42,
            sessionSalt = "salt",
        )
        assertEquals("", fallback.vkHashes)
        assertEquals(CsqttConstants.VkAutoHash.MODE_AUTO_JS, fallback.vkHashMode)
        assertEquals(CsqttConstants.VkAuth.MODE_AUTO_JS, fallback.vkAuthMode)
        assertEquals("token", fallback.vkAccessToken)
        assertTrue(fallback.vkJoinCalls.isEmpty())
        assertTrue(fallback.allowHashRedistribution)
        assertEquals(42, fallback.generationId)
        assertEquals("salt", fallback.sessionSalt)
        assertEquals("peer", fallback.peer)
    }

    @Test
    fun mixedFailuresKeepTransportRateAndTokenInvalidAheadOfVkRejection() {
        assertEquals(
            VkAutoCallsFailure.TRANSPORT,
            mergeVkCallFailures(VkAutoCallsFailure.VK_REJECTED, VkAutoCallsFailure.TRANSPORT),
        )
        assertEquals(
            VkAutoCallsFailure.RATE_LIMIT,
            mergeVkCallFailures(VkAutoCallsFailure.VK_REJECTED, VkAutoCallsFailure.RATE_LIMIT),
        )
        assertEquals(
            VkAutoCallsFailure.TOKEN_INVALID,
            mergeVkCallFailures(VkAutoCallsFailure.TRANSPORT, VkAutoCallsFailure.TOKEN_INVALID),
        )
        assertEquals(
            VkAutoCallsFailure.VK_REJECTED,
            mergeVkCallFailures(VkAutoCallsFailure.VK_REJECTED, VkAutoCallsFailure.NO_CALLS),
        )
        assertEquals(
            VkAutoCallsFailure.NO_CALLS,
            mergeVkCallFailures(null, VkAutoCallsFailure.NO_CALLS),
        )
    }

    @Test
    fun classifyVkCallFailureSeparatesTransportRateTokenAndVkRejection() {
        assertEquals(null, classifyVkCallFailure(VkApiResult.Ok("call")))
        assertEquals(
            VkAutoCallsFailure.TRANSPORT,
            classifyVkCallFailure(VkApiResult.Failed("timeout")),
        )
        assertEquals(
            VkAutoCallsFailure.TOKEN_INVALID,
            classifyVkCallFailure(VkApiResult.ApiError(5, "invalid session")),
        )
        assertEquals(
            VkAutoCallsFailure.TOKEN_INVALID,
            classifyVkCallFailure(VkApiResult.ApiError(27, "group auth")),
        )
        assertEquals(
            VkAutoCallsFailure.RATE_LIMIT,
            classifyVkCallFailure(VkApiResult.ApiError(6, "too many")),
        )
        assertEquals(
            VkAutoCallsFailure.RATE_LIMIT,
            classifyVkCallFailure(VkApiResult.ApiError(9, "flood control")),
        )
        assertEquals(
            VkAutoCallsFailure.RATE_LIMIT,
            classifyVkCallFailure(VkApiResult.ApiError(29, "rate limit")),
        )
        assertEquals(
            VkAutoCallsFailure.VK_REJECTED,
            classifyVkCallFailure(VkApiResult.ApiError(37, "invalid parameter")),
        )
    }

    @Test
    fun logMessagesNameBothModesAndCarryOnlyTheReason() {
        val start = VkAutoFallbackPolicy.startLog("VK отклонил создание звонка")
        assertTrue(start.contains("Авто API"))
        assertTrue(start.contains("Авто ВК"))
        assertTrue(start.contains("VK отклонил создание звонка"))

        val runtime = VkAutoFallbackPolicy.runtimeLog("исчерпан лимит замен")
        assertTrue(runtime.contains("Авто API"))
        assertTrue(runtime.contains("Авто ВК"))

        val unavailable = VkAutoFallbackPolicy.unavailableLog("токен недействителен")
        assertTrue(unavailable.contains("Авто ВК"))
        assertFalse(unavailable.contains("vk1."))

        val transient = VkAutoFallbackPolicy.transientLog("сеть/лимит VK: режим не меняем")
        assertTrue(transient.contains("Авто API"))
        assertTrue(transient.contains("переключение не выполняем"))

        val failed = VkAutoFallbackPolicy.autoJsFailedLog("нет звонка")
        assertTrue(failed.contains("остановка"))
    }
}
