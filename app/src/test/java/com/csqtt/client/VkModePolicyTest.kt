package com.csqtt.client

import org.junit.Assert.assertEquals
import org.junit.Test

class VkModePolicyTest {
    @Test
    fun autoVkHashSelectsAutoVkWorkMode() {
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_JS,
            vkAuthModeForHashMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                CsqttConstants.VkAuth.MODE_CALLS,
            ),
        )
    }

    @Test
    fun autoVkWorkModeSelectsAutoVkHashes() {
        assertEquals(
            CsqttConstants.VkAutoHash.MODE_AUTO_JS,
            vkHashModeForAuthMode(
                CsqttConstants.VkAuth.MODE_AUTO_JS,
                CsqttConstants.VkAutoHash.MODE_AUTO_API,
            ),
        )
    }

    @Test
    fun autoApiHashKeepsAutoApiAuth() {
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_API,
            vkAuthModeForHashMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_API,
                CsqttConstants.VkAuth.MODE_AUTO_JS,
            ),
        )
    }

    @Test
    fun autoWorkModeMovesAutoVkHashesToAutoApi() {
        assertEquals(
            CsqttConstants.VkAutoHash.MODE_AUTO_API,
            vkHashModeForAuthMode(
                CsqttConstants.VkAuth.MODE_CALLS,
                CsqttConstants.VkAutoHash.MODE_AUTO_JS,
            ),
        )
    }

    @Test
    fun unknownHashModesNormalizeToAutoApi() {
        assertEquals(
            CsqttConstants.VkAutoHash.MODE_AUTO_API,
            normalizeVkModeSelection(
                requestedAuthMode = CsqttConstants.VkAuth.MODE_CALLS,
                requestedHashMode = "obsolete_mode",
            ).hashMode,
        )
        assertEquals(
            CsqttConstants.VkAutoHash.MODE_AUTO_API,
            normalizeVkModeSelection(
                requestedAuthMode = CsqttConstants.VkAuth.MODE_CALLS,
                requestedHashMode = null,
            ).hashMode,
        )
    }

    @Test
    fun autoApiHashForcesAutoApiAuthForTheProcess() {
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_API,
            effectiveVkAuthMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_API,
                CsqttConstants.VkAuth.MODE_CALLS,
            ),
        )
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_API,
            effectiveVkAuthMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_API,
                CsqttConstants.VkAuth.MODE_AUTO_API,
            ),
        )
    }

    @Test
    fun autoJsHashForcesAutoJsAuthForTheProcess() {
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_JS,
            effectiveVkAuthMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                CsqttConstants.VkAuth.MODE_AUTO_JS,
            ),
        )
        assertEquals(
            CsqttConstants.VkAuth.MODE_AUTO_JS,
            effectiveVkAuthMode(
                CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                CsqttConstants.VkAuth.MODE_CALLS,
            ),
        )
    }

    @Test
    fun normalizeAcceptsCanonicalAutoApiAuth() {
        val selection = normalizeVkModeSelection(
            requestedAuthMode = CsqttConstants.VkAuth.MODE_AUTO_API,
            requestedHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_API,
        )

        assertEquals(CsqttConstants.VkAuth.MODE_AUTO_API, selection.authMode)
        assertEquals(CsqttConstants.VkAutoHash.MODE_AUTO_API, selection.hashMode)
    }

    @Test
    fun normalizeRewritesLegacyAuthForAutoApiHashes() {
        listOf(
            CsqttConstants.VkAuth.MODE_CALLS,
            CsqttConstants.VkAuth.MODE_CAPTCHA,
            null,
        ).forEach { requested ->
            val selection = normalizeVkModeSelection(
                requestedAuthMode = requested,
                requestedHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_API,
            )

            assertEquals(CsqttConstants.VkAuth.MODE_AUTO_API, selection.authMode)
            assertEquals(CsqttConstants.VkAutoHash.MODE_AUTO_API, selection.hashMode)
        }
    }

    @Test
    fun normalizeKeepsAutoJsCoupling() {
        val selection = normalizeVkModeSelection(
            requestedAuthMode = CsqttConstants.VkAuth.MODE_AUTO_API,
            requestedHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
        )

        assertEquals(CsqttConstants.VkAuth.MODE_AUTO_JS, selection.authMode)
        assertEquals(CsqttConstants.VkAutoHash.MODE_AUTO_JS, selection.hashMode)
    }

    @Test
    fun autoApiAuthSelectsAutoApiHashes() {
        assertEquals(
            CsqttConstants.VkAutoHash.MODE_AUTO_API,
            vkHashModeForAuthMode(
                CsqttConstants.VkAuth.MODE_AUTO_API,
                CsqttConstants.VkAutoHash.MODE_AUTO_JS,
            ),
        )
    }

    @Test
    fun autoVkWarningAppearsOnlyWhenEnteringTheModeWithoutAcknowledgement() {
        assertEquals(
            true,
            shouldConfirmAutoJsMode(
                currentMode = CsqttConstants.VkAuth.MODE_CALLS,
                requestedMode = CsqttConstants.VkAuth.MODE_AUTO_JS,
                warningAcknowledged = false,
            ),
        )
        assertEquals(
            false,
            shouldConfirmAutoJsMode(
                currentMode = CsqttConstants.VkAuth.MODE_AUTO_JS,
                requestedMode = CsqttConstants.VkAuth.MODE_AUTO_JS,
                warningAcknowledged = false,
            ),
        )
        assertEquals(
            false,
            shouldConfirmAutoJsMode(
                currentMode = CsqttConstants.VkAuth.MODE_CALLS,
                requestedMode = CsqttConstants.VkAuth.MODE_AUTO_JS,
                warningAcknowledged = true,
            ),
        )
    }
}
