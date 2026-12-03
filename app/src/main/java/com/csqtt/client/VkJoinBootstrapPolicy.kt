package com.csqtt.client

import org.json.JSONArray
import org.json.JSONObject
import java.util.Base64

/**
 * Кодирование stdin-команды `VK_JOIN_BOOTSTRAP` — единственного канала, которым
 * `auto_api` передаёт Rust-клиенту токен и живые звонки.
 *
 * Контракт с Rust-крейтом:
 * `VK_JOIN_BOOTSTRAP:<base64(JSON{"v":1,"token":"vk1...","generation_id":<number>,
 * "calls":[{"hash":"...","call_id":"...","join_link":"https://vk.ru/call/join/..."}]})>`,
 * не больше 32 КиБ. Токен никогда не попадает в argv, env или журнал: строка
 * команды живёт только в stdin, а [redact] вычищает её, если она случайно
 * окажется в потоке логов.
 */
internal object VkJoinBootstrapPolicy {
    const val COMMAND = "VK_JOIN_BOOTSTRAP"
    const val JS_COMMAND = "VK_JS_BOOTSTRAP"
    const val SCHEMA_VERSION = 1
    const val MAX_PAYLOAD_BYTES = 32 * 1024
    const val MAX_CALLS = CsqttConstants.Tunnel.MAX_VK_HASHES
    const val REDACTED = "<redacted>"

    /** Зеркало проверок Rust-крейта, чтобы битые данные падали до спавна процесса. */
    private const val MAX_TOKEN_BYTES = 4096
    private const val MIN_HASH_BYTES = 16
    private val JOIN_LINK_HOSTS = setOf("vk.ru", "vk.com", "m.vk.ru", "m.vk.com")

    private val BOOTSTRAP_LINE = Regex("(VK_(?:JOIN|JS)_BOOTSTRAP):[^\\s]*")
    private val JSON_TOKEN = Regex("\"token\"\\s*:\\s*\"[^\"]*\"")

    /**
     * Полная строка команды без завершающего `\n`; `null` — данные не проходят
     * валидацию, и старт обязан упасть до `calls.start`/спавна процесса.
     */
    fun encode(token: String, generationId: Long, calls: List<VkCallEntry>): String? {
        if (validate(token, generationId, calls) != null) return null
        val payload = json(token, generationId, calls).toByteArray(Charsets.UTF_8)
        val encoded = Base64.getEncoder().encodeToString(payload)
        if (encoded.toByteArray(Charsets.UTF_8).size > MAX_PAYLOAD_BYTES) return null
        return "$COMMAND:$encoded"
    }

    /** `null` — данные годны; иначе короткая причина для `failStartLocked`. */
    fun validate(token: String, generationId: Long, calls: List<VkCallEntry>): String? {
        if (token.isEmpty()) return "пустой VK access token"
        if (token.toByteArray(Charsets.UTF_8).size > MAX_TOKEN_BYTES) {
            return "VK access token длиннее $MAX_TOKEN_BYTES байт"
        }
        if (token.any { it.isWhitespace() }) return "VK access token содержит пробелы"
        if (generationId < 0) return "некорректный generation_id"
        if (calls.isEmpty()) return "нет живых звонков VK"
        if (calls.size > MAX_CALLS) return "слишком много звонков VK: ${calls.size} > $MAX_CALLS"
        val hashes = HashSet<String>(calls.size)
        val callIds = HashSet<String>(calls.size)
        calls.forEach { call ->
            if (!validHash(call.hash)) return "некорректный hash звонка VK"
            if (call.callId.isBlank()) return "пустой call_id звонка VK"
            if (!hashes.add(call.hash)) return "повторяющийся hash звонка VK"
            if (!callIds.add(call.callId)) return "повторяющийся call_id звонка VK"
            if (!validJoinLink(call.joinLink, call.hash)) return "некорректная join_link звонка VK"
        }
        return null
    }

    private fun validHash(hash: String): Boolean =
        hash.length >= MIN_HASH_BYTES && hash.all { char ->
            char in 'a'..'z' || char in 'A'..'Z' || char in '0'..'9' || char == '-' || char == '_'
        }

    private fun validJoinLink(link: String, hash: String): Boolean {
        val uri = runCatching { java.net.URI(link) }.getOrNull() ?: return false
        if (!uri.scheme.equals("https", ignoreCase = true)) return false
        if (uri.rawUserInfo != null) return false
        if (uri.rawQuery != null || uri.rawFragment != null) return false
        if (uri.port != -1 && uri.port != 443) return false
        val host = uri.host?.lowercase() ?: return false
        if (host !in JOIN_LINK_HOSTS) return false
        return uri.path.orEmpty().trimEnd('/') == "/call/join/$hash"
    }

    fun json(token: String, generationId: Long, calls: List<VkCallEntry>): String {
        val array = JSONArray()
        calls.forEach { call ->
            array.put(
                JSONObject()
                    .put("hash", call.hash)
                    .put("call_id", call.callId)
                    .put("join_link", call.joinLink),
            )
        }
        return JSONObject()
            .put("v", SCHEMA_VERSION)
            .put("token", token)
            .put("generation_id", generationId)
            .put("calls", array)
            .toString()
    }

    /**
     * Вычищает тело stdin-команды из любой строки, которая собирается попасть в
     * журнал или logcat. Обычный текст не трогает: ключ команды оставляем, чтобы
     * по журналу было видно сам факт передачи.
     */
    fun redact(line: String): String {
        val withoutCommand = BOOTSTRAP_LINE.replace(line) { match ->
            "${match.groupValues[1]}:$REDACTED"
        }
        return JSON_TOKEN.replace(withoutCommand) { "\"token\":\"$REDACTED\"" }
    }
}
