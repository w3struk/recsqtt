package com.csqtt.client

import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers

/**
 * Диспетчер, на котором применяется серверное правило маршрутизации.
 *
 * Применение — это разбор и запись дисковых кешей, GZIP+Base64 списка адресов
 * и блокирующая запись команды в stdin Rust-клиента: на main такую работу
 * отправлять нельзя, у неё нет точек приостановки, и она держит поток столько,
 * сколько читает диск и принимает pipe.
 *
 * Один поток сохраняет порядок кадров `Config`/`Routing`/`RoutingAbsent`: они
 * приходят из одного читателя stdout, и именно порядок не даёт запоздавшему
 * правилу пережить `ROUTING_ABSENT`.
 */
internal object RoutingApplyDispatch {
    val dispatcher: CoroutineDispatcher = Dispatchers.IO.limitedParallelism(1)
}
