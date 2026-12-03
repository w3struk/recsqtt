package com.csqtt.client

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ConnectionStartPolicyTest {
    @Test
    fun storedTokenIsReadyForAutoModes() {
        // Токен живёт в хранилище: ссылка его больше не несёт, поэтому готовность
        // считается только по сохранённому токену.
        assertEquals(
            true,
            ConnectionStartPolicy.hasReadyVkCredentials(storedTokenPresent = true),
        )
    }

    @Test
    fun missingStoredTokenIsNotReady() {
        assertEquals(
            false,
            ConnectionStartPolicy.hasReadyVkCredentials(storedTokenPresent = false),
        )
    }

    @Test
    fun `valid link with ready credentials has no blocker`() {
        assertNull(
            ConnectionStartPolicy.blocker(
                linkValid = true,
                credentialsReady = true,
            ),
        )
    }

    @Test
    fun `missing credentials are reported after the link`() {
        assertEquals(
            ConnectionStartBlocker.Credentials,
            ConnectionStartPolicy.blocker(
                linkValid = true,
                credentialsReady = false,
            ),
        )
    }

    @Test
    fun `invalid link is the only remaining configuration blocker`() {
        assertEquals(
            ConnectionStartBlocker.Link,
            ConnectionStartPolicy.blocker(
                linkValid = false,
                credentialsReady = true,
            ),
        )
    }

    @Test
    fun `the link is checked before the credentials`() {
        assertEquals(
            ConnectionStartBlocker.Link,
            ConnectionStartPolicy.blocker(
                linkValid = false,
                credentialsReady = false,
            ),
        )
    }
}
