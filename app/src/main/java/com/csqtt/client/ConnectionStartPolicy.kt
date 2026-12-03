package com.csqtt.client

internal enum class ConnectionStartBlocker(val message: String) {
    Link("нужна корректная ссылка reCSQTT"),
    Credentials("нужен VK-токен: импортируйте свежую ссылку из панели"),
}

internal object ConnectionStartPolicy {
    fun hasReadyVkCredentials(storedTokenPresent: Boolean): Boolean = storedTokenPresent

    fun blocker(
        linkValid: Boolean,
        credentialsReady: Boolean,
    ): ConnectionStartBlocker? {
        if (!linkValid) return ConnectionStartBlocker.Link
        return if (credentialsReady) null else ConnectionStartBlocker.Credentials
    }
}
