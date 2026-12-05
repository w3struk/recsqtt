package com.csqtt.client

import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Test

/**
 * Применение серверного правила — это разбор и запись дисковых кешей, GZIP+Base64
 * списка адресов и блокирующая запись команды в stdin Rust-клиента, поэтому оно
 * не имеет права идти на main: там ему нечем приостановиться.
 *
 * Порядок кадров при этом обязателен: `Config`, `Routing` и `RoutingAbsent`
 * приходят из одного читателя stdout, и запоздавшее правило не должно пережить
 * `ROUTING_ABSENT` или раньше пришедшее правило.
 */
class RoutingApplyDispatchTest {

    private class Frames(val count: Int) {
        private val lock = Any()
        private val order = mutableListOf<Int>()
        private var active = 0
        private var maxActive = 0

        fun record(frame: Int, body: () -> Unit) {
            synchronized(lock) {
                active += 1
                if (active > maxActive) maxActive = active
            }
            body()
            synchronized(lock) {
                order += frame
                active -= 1
            }
        }

        fun observedOrder(): List<Int> = synchronized(lock) { order.toList() }

        fun observedMaxConcurrency(): Int = synchronized(lock) { maxActive }
    }

    private fun applyAllFrames(dispatcher: CoroutineDispatcher): Frames {
        val frames = Frames(FRAME_COUNT)
        runBlocking {
            for (frame in 0 until FRAME_COUNT) {
                launch(dispatcher) {
                    frames.record(frame) {
                        // Работа кадра не мгновенная: без сериализации следующий
                        // кадр успевает войти и переставить порядок.
                        Thread.sleep(1)
                    }
                }
            }
        }
        return frames
    }

    @Test
    fun `frames apply one at a time in arrival order`() {
        val frames = applyAllFrames(RoutingApplyDispatch.dispatcher)
        assertEquals((0 until FRAME_COUNT).toList(), frames.observedOrder())
        assertEquals(1, frames.observedMaxConcurrency())
    }

    private companion object {
        const val FRAME_COUNT = 64
    }
}
