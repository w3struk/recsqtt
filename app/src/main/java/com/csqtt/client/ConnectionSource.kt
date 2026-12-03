package com.csqtt.client

import com.csqtt.client.ui.utils.parseCsqttLink
import com.csqtt.client.ui.utils.peerAddress
import kotlinx.coroutines.flow.first

data class ConnectionSource(
    val peer: String,
    val password: String,
)

/**
 * Единственный источник подключения — ссылка `csqtt://`. Выходного профиля больше нет:
 * адрес, порт и пароль приходят только из ссылки.
 *
 * VK-кредов здесь нет: токен приходит из ссылки один раз при импорте и дальше живёт
 * только в `ProfileSettingsStore`, поэтому стартовый путь не может «включить» авто-режим
 * ссылкой. Функция чистая, поэтому её можно проверить на JVM.
 */
internal fun resolveConnectionSourceFrom(link: String?): ConnectionSource? {
    val parsed = link?.let(::parseCsqttLink) ?: return null
    return ConnectionSource(
        peer = parsed.peerAddress(),
        password = parsed.password,
    )
}

suspend fun resolveConnectionSource(store: SettingsStore): ConnectionSource? =
    resolveConnectionSourceFrom(link = store.profile.csqttLink.first())

/**
 * Источник подключения **явного** профиля сессии: сервис передаёт ID, который
 * прочитал один раз, и не разрешает активный профиль повторно.
 */
suspend fun resolveConnectionSource(store: SettingsStore, profile: Int): ConnectionSource? {
    val snapshot = store.profile.connectionSnapshot(profile) ?: return null
    return resolveConnectionSourceFrom(link = snapshot.link)
}
