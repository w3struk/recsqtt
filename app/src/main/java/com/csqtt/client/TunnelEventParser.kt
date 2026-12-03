package com.csqtt.client

import org.json.JSONObject

object TunnelEventParser {
    private const val PREFIX = CsqttConstants.General.CSQTT_EVENT_PREFIX
    const val CALL_NOT_FOUND_CODE = 951
    const val MIN_SERVER_WORKERS = 3

    sealed class Event {
        data class Stopped(val message: String = "") : Event()
        data class Process(val pid: Int) : Event()
        data class Ready(val worker: Int, val message: String = "") : Event()
        data class ActiveZero(val message: String = "") : Event()
        data class CallUnavailable(val hash: String, val code: Int) : Event()
        /** Rust: токен VK отвергнут, но живые звонки продолжают работать. */
        data class TokenInvalid(val code: Int, val message: String) : Event()
        data object NetworkSuspect : Event()
        data object ServerRestart : Event()
        data class Config(val config: String) : Event()
        data class Stats(
            val active: Int,
            val bytesUp: Long,
            val bytesDown: Long,
            val droppedProtocol: Long = 0
        ) : Event()

        data class Error(
            val code: String,
            val message: String,
            val fatal: Boolean
        ) : Event()

        data class Progress(val kind: String) : Event()
        data class Dtls(val worker: Int, val message: String = "") : Event()
        data class Routing(val routing: String) : Event()
        data object RoutingAbsent : Event()
        data class Workers(val workers: Int) : Event()
        data object TunLost : Event()
    }

    fun parse(line: String): Event? {
        if (!line.startsWith(PREFIX)) return null
        val withoutPrefix = line.substring(PREFIX.length)
        val typeEnd = withoutPrefix.indexOf('|')
        if (typeEnd == -1) return null

        val type = withoutPrefix.substring(0, typeEnd)
        val payload = try {
            JSONObject(withoutPrefix.substring(typeEnd + 1))
        } catch (_: Exception) {
            return null
        }

        return when (type) {
            "STOPPED" -> Event.Stopped(payload.optString("message", ""))
            "PROCESS" -> payload.optInt("pid", 0)
                .takeIf { it > 0 }
                ?.let { Event.Process(it) }
            "READY" -> Event.Ready(
                worker = payload.optInt("worker", 0).coerceIn(0, CsqttConstants.Tunnel.MAX_WORKERS),
                message = payload.optString("message", ""),
            )
            "DTLS" -> Event.Dtls(
                worker = payload.optInt("worker", 0).coerceIn(0, CsqttConstants.Tunnel.MAX_WORKERS),
                message = payload.optString("message", ""),
            )
            "ACTIVE_ZERO" -> Event.ActiveZero(payload.optString("message", ""))
            "CALL_UNAVAILABLE" -> {
                val hash = payload.optString("hash", "").trim()
                if (hash.isBlank()) null else Event.CallUnavailable(
                    hash = hash,
                    code = payload.optInt("code", CALL_NOT_FOUND_CODE).coerceAtLeast(0),
                )
            }
            "NETWORK_SUSPECT" -> Event.NetworkSuspect
            "VK_TOKEN_INVALID" -> Event.TokenInvalid(
                code = payload.optInt("code", 0).coerceAtLeast(0),
                message = payload.optString("message", ""),
            )
            "SERVER_RESTART" -> if (payload.optString("source", "") == "panel") {
                Event.ServerRestart
            } else {
                null
            }
            "CONFIG" -> Event.Config(payload.optString("config", ""))
            "ROUTING" -> Event.Routing(payload.optString("routing", ""))
            "ROUTING_ABSENT" -> Event.RoutingAbsent
            "TUN_LOST" -> Event.TunLost
            "WORKERS" -> payload.optInt("workers", -1)
                .takeIf { it == 0 || it in MIN_SERVER_WORKERS..CsqttConstants.Tunnel.MAX_WORKERS }
                ?.let { Event.Workers(it) }
            "STATS" -> Event.Stats(
                active = payload.optInt("active", 0).coerceAtLeast(0),
                bytesUp = payload.optLong("bytes_up", 0L).coerceAtLeast(0L),
                bytesDown = payload.optLong("bytes_down", 0L).coerceAtLeast(0L),
                droppedProtocol = payload.optLong("dropped_protocol", 0L).coerceAtLeast(0L)
            )
            "ERROR" -> Event.Error(
                code = payload.optString("code", ""),
                message = payload.optString("message", ""),
                fatal = payload.optBoolean("fatal", false)
            )
            "PROGRESS" -> {
                val kind = payload.strictString("kind") ?: return null
                if (kind != "credentials") return null
                Event.Progress(kind)
            }
            else -> null
        }
    }

    private fun JSONObject.strictString(key: String): String? {
        if (!has(key) || isNull(key)) return null
        return get(key) as? String
    }

}
