package com.csqtt.client

internal enum class VkFallbackDecision {
    FALLBACK,
    STOP_TOKEN_INVALID,
    STOP_NO_TOKEN,
    STOP_TRANSIENT,
}

/**
 * Решения о переходе `auto_api → auto_js`. Чистая логика, чтобы тестировать
 * причины отказа, запрет fallback при мёртвом токене и на транспорте/лимите
 * без Android-сервиса.
 */
internal object VkAutoFallbackPolicy {
    fun onStartFailure(
        failure: VkAutoCallsFailure,
        hasToken: Boolean,
        tokenInvalid: Boolean,
    ): VkFallbackDecision = decide(failure, hasToken, tokenInvalid)

    fun onRuntimeExhausted(
        failure: VkAutoCallsFailure,
        hasToken: Boolean,
        tokenInvalid: Boolean,
    ): VkFallbackDecision = decide(failure, hasToken, tokenInvalid)

    fun isFallbackable(failure: VkAutoCallsFailure?): Boolean =
        failure == VkAutoCallsFailure.VK_REJECTED || failure == VkAutoCallsFailure.NO_CALLS

    private fun decide(
        failure: VkAutoCallsFailure,
        hasToken: Boolean,
        tokenInvalid: Boolean,
    ): VkFallbackDecision = when {
        !hasToken || failure == VkAutoCallsFailure.NO_TOKEN ->
            VkFallbackDecision.STOP_NO_TOKEN
        tokenInvalid || failure == VkAutoCallsFailure.TOKEN_INVALID ->
            VkFallbackDecision.STOP_TOKEN_INVALID
        isFallbackable(failure) -> VkFallbackDecision.FALLBACK
        // TRANSPORT / RATE_LIMIT: не меняем режим, повторяем текущий.
        else -> VkFallbackDecision.STOP_TRANSIENT
    }

    fun failureReason(failure: VkAutoCallsFailure): String = when (failure) {
        VkAutoCallsFailure.NO_TOKEN -> "нет токена"
        VkAutoCallsFailure.TRANSPORT -> "сетевая ошибка VK"
        VkAutoCallsFailure.RATE_LIMIT -> "лимит запросов VK"
        VkAutoCallsFailure.TOKEN_INVALID -> "токен недействителен"
        VkAutoCallsFailure.VK_REJECTED -> "VK отклонил создание звонка"
        VkAutoCallsFailure.NO_CALLS -> "VK не вернул живых звонков"
    }

    fun startLog(reason: String): String =
        "[VK] Авто API не дал живых звонков · переключаемся на Авто ВК · причина: $reason"

    fun runtimeLog(reason: String): String =
        "[VK] Живые звонки Авто API исчерпаны · переключаемся на Авто ВК · причина: $reason"

    fun transientLog(reason: String): String =
        "[VK] Авто API: сеть/лимит VK · переключение не выполняем · причина: $reason"

    fun unavailableLog(reason: String): String =
        "[VK] Авто ВК недоступен · причина: $reason"

    fun autoJsFailedLog(reason: String): String =
        "[VK] Авто ВК не поднялся · остановка · причина: $reason"

    fun stopReason(decision: VkFallbackDecision): String = when (decision) {
        VkFallbackDecision.STOP_TOKEN_INVALID -> "токен недействителен"
        VkFallbackDecision.STOP_NO_TOKEN -> "нет токена"
        VkFallbackDecision.STOP_TRANSIENT -> "сеть/лимит VK: режим не меняем"
        VkFallbackDecision.FALLBACK -> "переход на Авто ВК"
    }
}

/**
 * Restore/reconnect того же профиля продолжает уже активный `auto_js`; явный
 * новый старт (`resumeAutoJs=false`) снова начинает с `auto_api`.
 */
internal fun shouldResumeAutoJs(
    resumeAutoJs: Boolean,
    currentProfile: Int?,
    currentHashMode: String?,
    profile: Int,
): Boolean = resumeAutoJs &&
    currentProfile == profile &&
    currentHashMode == CsqttConstants.VkAutoHash.MODE_AUTO_JS

/** Transient-параметры процесса для fallback; в профиль не сохраняются. */
internal fun TunnelParams.withAutoJsFallback(
    token: String,
    generationId: Long,
    sessionSalt: String,
): TunnelParams = copy(
    vkHashes = "",
    vkHashMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
    vkAuthMode = CsqttConstants.VkAuth.MODE_AUTO_JS,
    vkAccessToken = token,
    vkJoinCalls = emptyList(),
    allowHashRedistribution = true,
    generationId = generationId,
    sessionSalt = sessionSalt,
)
