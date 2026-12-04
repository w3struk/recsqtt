package com.csqtt.client.ui

import android.content.Intent
import android.net.VpnService
import android.widget.Toast
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.outlined.Schedule
import androidx.compose.material.icons.rounded.PowerSettingsNew
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.csqtt.client.ConnectionSource
import com.csqtt.client.ConnectionStartBlocker
import com.csqtt.client.ConnectionStartPolicy
import com.csqtt.client.CsqttConstants
import com.csqtt.client.PhysicalNetworkPauseReason
import com.csqtt.client.ProfileSettingsStore
import com.csqtt.client.ProfileSummary
import com.csqtt.client.SettingsStore
import com.csqtt.client.TunnelAuthSnapshot
import com.csqtt.client.TunnelConnectionStatus
import com.csqtt.client.TunnelManager
import com.csqtt.client.TunnelService
import com.csqtt.client.newTunnelSessionId
import com.csqtt.client.resolveConnectionSource
import com.csqtt.client.showRaisedToast
import com.csqtt.client.showsSessionTimer
import com.csqtt.client.tunnelConnectionShortStatusText
import com.csqtt.client.tunnelConnectionStatus
import com.csqtt.client.tunnelConnectionStatusText
import com.csqtt.client.ui.components.CsqttScreen
import com.csqtt.client.ui.design.CsqttTheme
import com.csqtt.client.ui.utils.parseCsqttLink
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import java.util.Locale

@Composable
internal fun ConnectionTab(
    settingsStore: SettingsStore,
    tunnelAuthSettings: TunnelAuthSnapshot,
    activeProfile: Int,
    profiles: List<ProfileSummary>,
    onSelectProfile: (Int) -> Unit,
    onEditProfile: (Int) -> Unit,
    onDeleteProfile: (Int) -> Unit,
    onAddProfile: () -> Unit,
    onInvalidConfiguration: () -> Unit,
    modifier: Modifier = Modifier,
    effectiveActiveWorkers: Int? = null,
    liveSessionProfileId: () -> Int? = { null },
) {
    val context = androidx.compose.ui.platform.LocalContext.current.applicationContext
    val scope = rememberCoroutineScope()
    val tunnelRunning by TunnelManager.running.collectAsStateWithLifecycle()
    val tunnelStarting by TunnelManager.starting.collectAsStateWithLifecycle()
    val tunnelStopping by TunnelManager.stopping.collectAsStateWithLifecycle()
    val autoPausedForWifi by TunnelManager.autoPausedForWifi.collectAsStateWithLifecycle()
    val networkPauseReason by TunnelManager.networkPauseReason.collectAsStateWithLifecycle()
    val tunnelConnected by TunnelManager.connected.collectAsStateWithLifecycle()
    val tunnelStalled by TunnelManager.connectionStalled.collectAsStateWithLifecycle()

    val hasActiveProfile = activeProfile >= 0 && profiles.any { it.id == activeProfile }
    val emptyProfiles = profiles.isEmpty() || !hasActiveProfile

    val csqttLink = tunnelAuthSettings.csqttLink
    val workersPerHash by settingsStore.profile.workersPerHash.collectAsStateWithLifecycle(initialValue = 18)
    val sni by settingsStore.profile.sni.collectAsStateWithLifecycle(initialValue = "")
    val turnTransport by settingsStore.profile.turnTransport.collectAsStateWithLifecycle(initialValue = CsqttConstants.Tunnel.DEFAULT_TURN_TRANSPORT)
    val customTurnIps by settingsStore.profile.customTurnIps.collectAsStateWithLifecycle(initialValue = "")
    val vkAuthMode by settingsStore.profile.vkAuthMode.collectAsStateWithLifecycle(initialValue = CsqttConstants.VkAuth.MODE_CALLS)
    val captchaMode by settingsStore.profile.captchaMode.collectAsStateWithLifecycle(initialValue = "auto")
    val captchaSolveMethod by settingsStore.profile.captchaSolveMethod.collectAsStateWithLifecycle(initialValue = "auto")
    val activeFingerprint by settingsStore.profile.selectedFingerprint.collectAsStateWithLifecycle(initialValue = CsqttConstants.Tunnel.DEFAULT_FINGERPRINT)
    val activeClientIds by settingsStore.profile.activeClientIds.collectAsStateWithLifecycle(initialValue = CsqttConstants.Tunnel.DEFAULT_CLIENT_IDS)
    val savedVkAccessToken by settingsStore.profile.vkAccessToken.collectAsStateWithLifecycle(initialValue = ProfileSettingsStore.cachedVkAccessToken)

    var pendingStartAfterVpnPermission by remember { mutableStateOf(false) }

    val parsedLink = remember(csqttLink) { parseCsqttLink(csqttLink) }
    val credentialsLoaded = savedVkAccessToken != null
    val vkTokenActive = savedVkAccessToken?.isNotBlank() == true
    val credentialsReady = credentialsLoaded &&
        ConnectionStartPolicy.hasReadyVkCredentials(storedTokenPresent = vkTokenActive)
    val startBlocker = ConnectionStartPolicy.blocker(
        linkValid = parsedLink != null,
        credentialsReady = credentialsReady,
    )
    val isValid = !emptyProfiles && startBlocker == null

    fun startIntent(source: ConnectionSource, generationId: Long, salt: String): Intent =
        Intent(context, TunnelService::class.java).apply {
            action = "START"
            putExtra("peer", source.peer)
            putExtra("workers_per_hash", workersPerHash)
            putExtra("port", 0)
            putExtra("sni", sni)
            putExtra("connection_password", source.password)
            putExtra("vk_auth_mode", vkAuthMode)
            putExtra("captcha_mode", captchaMode)
            putExtra("captcha_solve_method", captchaSolveMethod)
            putExtra("fingerprint", activeFingerprint)
            putExtra("client_ids", activeClientIds)
            putExtra("obfs_mode", CsqttConstants.Tunnel.DEFAULT_OBFS_MODE)
            putExtra("turn_transport", turnTransport)
            putExtra("custom_turn_ips", customTurnIps)
            putExtra("generation_id", generationId)
            putExtra("session_salt", salt)
        }

    fun startTunnelService() {
        scope.launch {
            val source = resolveConnectionSource(settingsStore) ?: run {
                context.showRaisedToast("Заполните настройки подключения", Toast.LENGTH_SHORT)
                return@launch
            }
            TunnelManager.isLoggingEnabled = settingsStore.participantShowLogs.first()
            val nextGen = System.currentTimeMillis() / 1000L
            val salt = newTunnelSessionId()
            val intent = startIntent(source, nextGen, salt)
            runCatching { context.startForegroundService(intent) }
                .onFailure { error ->
                    TunnelManager.updateLog(
                        "foreground_request_error",
                        "Android заблокировал запуск VPN: ${error.message ?: error.javaClass.simpleName}",
                        99,
                        true,
                    )
                    Toast.makeText(
                        context,
                        "Android заблокировал запуск VPN. Проверьте ограничения батареи приложения.",
                        Toast.LENGTH_LONG,
                    ).show()
                }
        }
    }

    val vpnPermissionLauncher = rememberLauncherForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) {
        if (pendingStartAfterVpnPermission) {
            pendingStartAfterVpnPermission = false
            if (VpnService.prepare(context) == null) {
                startTunnelService()
            } else {
                context.showRaisedToast("VPN-разрешение не выдано", Toast.LENGTH_SHORT)
            }
        }
    }

    fun toggleTunnel() {
        if (emptyProfiles) return
        if (TunnelManager.stopping.value) return
        if (com.csqtt.client.tunnelPowerIsOn(TunnelManager.running.value, TunnelManager.starting.value, TunnelManager.autoPausedForWifi.value)) {
            pendingStartAfterVpnPermission = false
            context.startService(Intent(context, TunnelService::class.java).apply { action = "STOP" })
            return
        }
        // Защёлка после остановки: окно, в которое повторный тап не поднимает
        // сессию заново. Это защита от двойного тапа, а не состояние интерфейса —
        // статус и вид логотипа в это время уже «Отключено», без «Ожидания».
        // Стоит после ветки остановки: «стоп» в этом окне обязан срабатывать.
        if (TunnelManager.startCooldownActive()) return
        if (!isValid) {
            val blocker = requireNotNull(startBlocker)
            TunnelManager.updateLog(
                "connection_configuration_${blocker.name}",
                "[ПОДКЛЮЧЕНИЕ] Запуск не начат: ${blocker.message}",
                99,
                true,
            )
            onInvalidConfiguration()
            return
        }
        val vpnIntent = VpnService.prepare(context)
        if (vpnIntent != null) {
            pendingStartAfterVpnPermission = true
            vpnPermissionLauncher.launch(vpnIntent)
        } else {
            startTunnelService()
        }
    }

    CsqttScreen {
        Column(
            modifier = modifier
                .fillMaxWidth()
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(bottom = 16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            TunnelConnectionPanel(
                tunnelRunning = tunnelRunning,
                tunnelStarting = tunnelStarting,
                tunnelStopping = tunnelStopping,
                autoPausedForWifi = autoPausedForWifi,
                networkPauseReason = networkPauseReason,
                tunnelConnected = tunnelConnected,
                tunnelStalled = tunnelStalled,
                linkMissing = csqttLink.isBlank(),
                emptyProfiles = emptyProfiles,
                onToggleTunnel = { toggleTunnel() },
            )

            ProfileListSection(
                profiles = profiles,
                activeId = activeProfile,
                onSelect = onSelectProfile,
                onEdit = onEditProfile,
                onDelete = onDeleteProfile,
                onAdd = onAddProfile,
                effectiveActiveWorkers = effectiveActiveWorkers,
                liveSessionProfileId = liveSessionProfileId,
            )
        }
    }
}

@Composable
private fun TunnelConnectionPanel(
    tunnelRunning: Boolean,
    tunnelStarting: Boolean,
    tunnelStopping: Boolean,
    autoPausedForWifi: Boolean,
    networkPauseReason: PhysicalNetworkPauseReason?,
    tunnelConnected: Boolean,
    tunnelStalled: Boolean,
    linkMissing: Boolean,
    emptyProfiles: Boolean,
    onToggleTunnel: () -> Unit,
) {
    val isStarting = tunnelStarting && !tunnelRunning && !tunnelStopping
    // Кликабельность — только «есть профиль» и «не идёт остановка». Защёлка после
    // остановки сюда не входит: она гасит только повторный старт внутри 300 мс
    // в `toggleTunnel`, иначе кнопка становилась бы недоступной в «Отключено».
    val canToggle = !emptyProfiles && !tunnelStopping
    val uptimeSeconds by TunnelManager.uptimeSeconds.collectAsStateWithLifecycle()
    val status = tunnelConnectionStatus(
        emptyProfiles = emptyProfiles,
        stopping = tunnelStopping,
        wifiPaused = autoPausedForWifi,
        networkPauseReason = networkPauseReason,
        connected = tunnelConnected,
        stalled = tunnelStalled,
        starting = isStarting,
        running = tunnelRunning,
    )
    val waiting = status == TunnelConnectionStatus.WAITING_WIFI ||
        status == TunnelConnectionStatus.WAITING_NETWORK
    // Цвета статуса совпадают с палитрой темы: синий `primary` — выключено,
    // янтарный `tertiary` — переход/ожидание, зелёный — живое соединение.
    val statusColor = when (status) {
        TunnelConnectionStatus.OFF -> MaterialTheme.colorScheme.primary
        TunnelConnectionStatus.STOPPING,
        TunnelConnectionStatus.WAITING_WIFI,
        TunnelConnectionStatus.WAITING_NETWORK,
        -> MaterialTheme.colorScheme.tertiary
        TunnelConnectionStatus.CONNECTED -> CsqttTheme.extendedColors.terminalSuccess
        TunnelConnectionStatus.NO_CONNECTION -> CsqttTheme.extendedColors.terminalError
        TunnelConnectionStatus.CONNECTING -> MaterialTheme.colorScheme.tertiary
    }
    // Внутри круга полные формулировки ожиданий не помещаются — там короткий текст.
    val statusText = when (status) {
        TunnelConnectionStatus.WAITING_WIFI,
        TunnelConnectionStatus.WAITING_NETWORK,
        -> tunnelConnectionShortStatusText(status)
        else -> tunnelConnectionStatusText(status, networkPauseReason)
    }
    // Таймер — длительность соединения: до первого READY его нет, а в ожидании
    // и на остановке остаётся замороженное значение, если сессия успела начаться.
    val showUptime = !emptyProfiles && showsSessionTimer(status, uptimeSeconds)
    // Фиксированная высота слота: появление таймера не сдвигает кнопку вниз.
    val timerSlotHeight = with(LocalDensity.current) {
        maxOf(MaterialTheme.typography.labelLarge.lineHeight.toDp(), TimerIconSize)
    }

    AppSectionCard(
        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 20.dp),
        verticalArrangement = Arrangement.spacedBy(16.dp),
    ) {
        Column(
            modifier = Modifier.fillMaxWidth(),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Box(
                modifier = Modifier
                    .fillMaxWidth()
                    .height(timerSlotHeight),
                contentAlignment = Alignment.Center,
            ) {
                if (showUptime) {
                    TunnelUptimeRow(active = status == TunnelConnectionStatus.CONNECTED)
                }
            }

            TunnelPowerButton(
                statusColor = statusColor,
                statusText = statusText,
                dimmed = emptyProfiles,
                pulsing = status == TunnelConnectionStatus.CONNECTING,
                enabled = canToggle,
                contentDescription = when {
                    emptyProfiles -> "VPN отключён: нет профиля"
                    tunnelStopping -> "Ожидание отключения VPN"
                    tunnelRunning || waiting -> "Остановить VPN"
                    else -> "Включить VPN"
                },
                onClick = onToggleTunnel,
            )

            if (emptyProfiles) {
                Text(
                    text = "Добавьте профиль, чтобы подключиться",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            } else if (linkMissing) {
                Text(
                    text = "Вставьте ссылку csqtt:// из панели",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            } else if (status == TunnelConnectionStatus.NO_CONNECTION) {
                Text(
                    text = "Проверьте подключение к сети",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    textAlign = TextAlign.Center,
                )
            }
        }
    }
}

private val TimerIconSize = 16.dp
private val TimerIconGap = 6.dp

@Composable
private fun TunnelUptimeRow(
    active: Boolean,
    modifier: Modifier = Modifier,
) {
    val uptimeSeconds by TunnelManager.uptimeSeconds.collectAsStateWithLifecycle()
    val timerColor = if (active) {
        CsqttTheme.extendedColors.terminalSuccess
    } else {
        MaterialTheme.colorScheme.onSurfaceVariant.copy(alpha = 0.70f)
    }

    Row(
        modifier = modifier,
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(TimerIconGap),
    ) {
        Icon(
            imageVector = Icons.Outlined.Schedule,
            contentDescription = null,
            modifier = Modifier.size(TimerIconSize),
            tint = timerColor,
        )
        Text(
            text = formatTunnelUptime(uptimeSeconds),
            style = MaterialTheme.typography.labelLarge,
            fontWeight = FontWeight.SemiBold,
            color = timerColor,
        )
    }
}

private val PowerButtonSize = 272.dp
private val PowerRingSize = 220.dp
private val PowerRingStroke = 2.5.dp
private val PowerIconSize = 52.dp

/**
 * Кнопка питания как на макете: кольцо и мягкий ореол цвета статуса, внутри —
 * иконка, подпись и таймер сессии. Кликается всё кольцо, а не только иконка.
 */
@Composable
private fun TunnelPowerButton(
    statusColor: Color,
    statusText: String,
    dimmed: Boolean,
    pulsing: Boolean,
    enabled: Boolean,
    contentDescription: String,
    onClick: () -> Unit,
) {
    // Бесконечная анимация живёт только в состоянии «Подключение»: в остальных
    // состояниях незачем перерисовывать кадр каждые 16 мс.
    val haloAlpha = if (pulsing) {
        val transition = rememberInfiniteTransition(label = "power-halo")
        val pulse by transition.animateFloat(
            initialValue = 0f,
            targetValue = 1f,
            animationSpec = infiniteRepeatable(
                animation = tween(durationMillis = 1400, easing = LinearEasing),
                repeatMode = RepeatMode.Reverse,
            ),
            label = "power-halo-pulse",
        )
        0.10f + 0.10f * pulse
    } else {
        0.16f
    }

    Box(
        modifier = Modifier
            .size(PowerButtonSize)
            .alpha(if (dimmed) 0.45f else 1f)
            .clip(CircleShape)
            .semantics { this.contentDescription = contentDescription }
            .clickable(
                enabled = enabled,
                role = Role.Button,
                onClick = onClick,
            ),
        contentAlignment = Alignment.Center,
    ) {
        // Ореол — радиальный градиент с провалом в центре: светится только полоса
        // вокруг кольца, внутренность остаётся фоном карточки. Blur не нужен (minSdk 26).
        Canvas(modifier = Modifier.matchParentSize()) {
            val outerRadius = size.minDimension / 2f
            drawCircle(
                brush = Brush.radialGradient(
                    colorStops = arrayOf(
                        0f to statusColor.copy(alpha = 0f),
                        0.66f to statusColor.copy(alpha = 0f),
                        0.74f to statusColor.copy(alpha = haloAlpha),
                        0.88f to statusColor.copy(alpha = haloAlpha * 0.45f),
                        0.98f to statusColor.copy(alpha = 0f),
                        1f to statusColor.copy(alpha = 0f),
                    ),
                    center = center,
                    radius = outerRadius,
                ),
                radius = outerRadius,
            )
        }
        Canvas(modifier = Modifier.size(PowerRingSize)) {
            val stroke = PowerRingStroke.toPx()
            drawCircle(
                color = statusColor,
                radius = (size.minDimension - stroke) / 2f,
                style = Stroke(width = stroke),
            )
        }
        Column(
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(6.dp),
        ) {
            Icon(
                imageVector = Icons.Rounded.PowerSettingsNew,
                contentDescription = null,
                modifier = Modifier.size(PowerIconSize),
                tint = statusColor,
            )
            Text(
                text = statusText,
                modifier = Modifier.padding(horizontal = 24.dp),
                style = MaterialTheme.typography.bodyLarge,
                fontWeight = FontWeight.Medium,
                color = statusColor,
                textAlign = TextAlign.Center,
            )
        }
    }
}

private fun formatTunnelUptime(seconds: Long?): String {
    val totalSeconds = seconds?.coerceAtLeast(0L) ?: 0L
    val hours = totalSeconds / 3600
    val minutes = (totalSeconds % 3600) / 60
    val sec = totalSeconds % 60
    return if (hours > 0) {
        String.format(Locale.US, "%d:%02d:%02d", hours, minutes, sec)
    } else {
        String.format(Locale.US, "%02d:%02d", minutes, sec)
    }
}
