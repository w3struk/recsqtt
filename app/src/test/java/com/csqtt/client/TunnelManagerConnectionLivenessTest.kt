package com.csqtt.client

import java.io.ByteArrayOutputStream
import java.io.OutputStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.mockito.Mockito

/**
 * «Подключено» — это живость, а не исторический факт. `READY` поднимает статус,
 * но после потери сети последний поток пропадает (`ACTIVE_ZERO` или пустой
 * `STATS`), и статус обязан погаснуть до следующего `READY`. Раньше признак
 * снимался только при перезапуске процесса, поэтому панель, шторка, плитка и
 * виджет продолжали обещать соединение без единого активного потока.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class TunnelManagerConnectionLivenessTest {
    private val originalFields = linkedMapOf<String, Any?>()
    private lateinit var originalScope: CoroutineScope
    private val mainDispatcher = StandardTestDispatcher()

    private fun field(name: String) = TunnelManager::class.java.getDeclaredField(name).apply {
        isAccessible = true
    }

    private fun invoke(name: String, vararg args: Any?): Any? = TunnelManager::class.java
        .declaredMethods.single { it.name == name && it.parameterCount == args.size }
        .apply { isAccessible = true }
        .invoke(TunnelManager, *args)

    private fun pending() = field("pendingRoutingReload").get(null) as RoutingDeferredReload

    private fun identity(): Any = requireNotNull(field("processIdentity").get(null))

    private fun send(event: TunnelEventParser.Event) = invoke("handleTunnelEvent", event, identity())

    private fun attachProcess(output: OutputStream = ByteArrayOutputStream()) {
        val lifecycle = field("lifecycleState").get(null) as TunnelLifecycleState
        val process = Mockito.mock(Process::class.java)
        Mockito.`when`(process.isAlive).thenReturn(true)
        Mockito.`when`(process.outputStream).thenReturn(output)
        synchronized(pending()) {
            val epoch = lifecycle.requestStart()
            val ticket = requireNotNull(lifecycle.reserveProcess(epoch, processIsNull = true))
            // Тот же путь публикации, что у startProcessLocked, а не его копия.
            requireNotNull(invoke("attachProcessIdentity", process, ticket, 100))
        }
    }

    @Before fun setUp() {
        Dispatchers.setMain(mainDispatcher)
        for (name in listOf(
            "process",
            "processIdentity",
            "processGeneration",
            "nativeProcessPid",
            "strongAppContext",
            "lastContext",
            "routingTerminal",
            "isLoggingEnabled",
            "workerRecoveryJob",
        )) {
            originalFields[name] = field(name).get(null)
        }
        originalScope = TunnelManager.activeScope
        TunnelManager.activeScope = CoroutineScope(Job().apply { cancel() })
        field("isLoggingEnabled").setBoolean(null, false)
        field("strongAppContext").set(null, null)
        field("lastContext").set(null, null)
        field("workerRecoveryJob").set(null, null)
        (field("workerRecoveryPolicy").get(null) as WorkerRecoveryPolicy).reset()
        TunnelManager.connected.value = false
        TunnelManager.connectionStalled.value = false
        TunnelManager.activeWorkers.value = 0
        pending().clear()
    }

    @After fun tearDown() {
        pending().clear()
        // Отложенный флаш журнала (Main = StandardTestDispatcher) — часть
        // состояния TunnelManager: выполняем его до сброса Main.
        mainDispatcher.scheduler.advanceUntilIdle()
        (field("lifecycleState").get(null) as TunnelLifecycleState).requestStop()
        originalFields.forEach { (name, value) -> field(name).set(null, value) }
        TunnelManager.activeScope = originalScope
        TunnelManager.connected.value = false
        TunnelManager.connectionStalled.value = false
        TunnelManager.activeWorkers.value = 0
        Dispatchers.resetMain()
    }

    @Test
    fun `active zero takes the connected latch down`() {
        attachProcess()
        TunnelManager.connected.value = true

        send(TunnelEventParser.Event.ActiveZero())

        assertFalse(
            "последний поток пропал — «Подключено» больше не правда",
            TunnelManager.connected.value,
        )
        assertEquals(0, TunnelManager.activeWorkers.value)
    }

    @Test
    fun `stats with live workers restores connected after a zero`() {
        attachProcess()
        TunnelManager.connected.value = false

        send(TunnelEventParser.Event.Stats(active = 3, bytesUp = 0, bytesDown = 0))

        assertTrue(TunnelManager.connected.value)
        assertEquals(3, TunnelManager.activeWorkers.value)
    }

    @Test
    fun `stats with zero workers ends connected state`() {
        attachProcess()
        TunnelManager.connected.value = true

        send(TunnelEventParser.Event.Stats(active = 0, bytesUp = 0, bytesDown = 0))

        assertFalse(TunnelManager.connected.value)
        assertEquals(0, TunnelManager.activeWorkers.value)
    }
}
