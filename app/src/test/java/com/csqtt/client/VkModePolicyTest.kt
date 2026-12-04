package com.csqtt.client

import org.junit.Assert.assertEquals
import org.junit.Test

class VkModePolicyTest {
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
}
