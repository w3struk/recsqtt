package com.csqtt.client

import com.csqtt.client.ui.utils.formatCsqttLink
import com.csqtt.client.ui.utils.parseCsqttLink

/**
 * Решение о судьбе ссылки `csqtt://` при импорте.
 *
 * Ссылка из панели — транспорт кредов, а не место их хранения: всё, что пришло
 * в `token=`/`user_id=`, уходит в хранилище, а сама ссылка переписывается без
 * этих параметров. Тогда «Забыть токен» окончателен, а второго источника истины
 * не остаётся. Tokenless-ссылка сохраняется как есть и не отзывает доступ:
 * панель такие ссылки больше не выпускает, а без токена туннель не стартует.
 */
internal object VkLinkImportPolicy {

    data class Decision(
        val token: String,
        val userId: String,
        val sanitizedLink: String,
    )

    /**
     * Невалидная ссылка — `null`. Tokenless-ссылка остаётся разбираемой (так хранится
     * санитизированная ссылка профиля), но импорт больше не стирает сохранённый токен:
     * без токена туннель всё равно не стартует, а старая ссылка не должна отзывать доступ.
     */
    fun decide(raw: String): Decision? {
        val link = parseCsqttLink(raw) ?: return null
        if (link.vkAccessToken.isEmpty()) {
            return Decision(
                token = "",
                userId = "",
                sanitizedLink = raw.trim(),
            )
        }
        return Decision(
            token = link.vkAccessToken,
            userId = link.userId,
            sanitizedLink = formatCsqttLink(
                host = link.host,
                peer = link.port,
                password = link.password,
                token = "",
                userId = "",
            ),
        )
    }

    /**
     * Миграция уже сохранённой ссылки: срабатывает только пока в ней есть `token=`,
     * поэтому повторный прогон — no-op. Битая ссылка не трогается.
     */
    fun migration(storedLink: String): Decision? =
        decide(storedLink)?.takeIf { it.token.isNotEmpty() }
}
