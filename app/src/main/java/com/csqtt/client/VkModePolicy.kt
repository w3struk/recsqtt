package com.csqtt.client

/**
 * `-vk-auth-mode` для argv. Авторизация выводится из хеш-режима: `auto_api`-хеши
 * требуют `auto_api`-авторизации, `auto_js`-хеши — `auto_js` (transient fallback);
 * всё остальное оставляет запрошенное значение как есть.
 */
internal fun effectiveVkAuthMode(hashMode: String, requestedAuthMode: String): String =
    when (hashMode) {
        CsqttConstants.VkAutoHash.MODE_AUTO_JS -> CsqttConstants.VkAuth.MODE_AUTO_JS
        CsqttConstants.VkAutoHash.MODE_AUTO_API -> CsqttConstants.VkAuth.MODE_AUTO_API
        else -> requestedAuthMode
    }
