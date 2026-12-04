package com.csqtt.client

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collect
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.URL

private const val TUNNEL_NOTIFICATION_CHANNEL_ID = CsqttConstants.Notifications.TUNNEL_CHANNEL_ID
private const val TUNNEL_NOTIFICATION_ID = CsqttConstants.Notifications.TUNNEL_NOTIFICATION_ID
private const val NOTIFICATION_MIN_REBUILD_INTERVAL_MS = 5_000L
private const val NETWORK_SWAP_SETTLE_MS = 4_000L
private const val NETWORK_LOSS_GRACE_MS = 2_000L
// Автопаузу по Wi-Fi ведут сетевые колбэки, этот опрос — только страховка. Пауза теперь длится
// столько, сколько телефон на Wi-Fi (часы), и опрос раз в секунду будил приложение всё это время.
private const val AUTO_PAUSE_WIFI_RECONCILE_MS = 15_000L
private const val WAKE_LOCK_TIMEOUT_MS = 10 * 60 * 1_000L
private const val WAKE_LOCK_RENEWAL_WINDOW_MS = 60 * 1_000L
private const val VK_PROBE_CONNECT_TIMEOUT_MS = 3_000
private const val VK_PROBE_READ_TIMEOUT_MS = 3_000
private val VK_PROBE_URLS = listOf(
    "https://login.vk.ru/",
    "https://api.vk.com/",
    "https://vk.ru/",
)

private data class ResolvedVkHashes(
    val value: String,
    val allowWorkerRedistribution: Boolean,
    val mode: String = CsqttConstants.VkAutoHash.MODE_AUTO_API,
    val accessToken: String = "",
    val calls: List<VkCallEntry> = emptyList(),
)

private data class VkHashesAttempt(
    val hashes: ResolvedVkHashes?,
    val failure: VkAutoCallsFailure? = null,
)

class TunnelService : Service() {
    private sealed interface PrepareResult {
        data class Ready(val params: TunnelParams) : PrepareResult

        /** Сеть не дождались / автопауза: процесс не трогаем, повтор решит обычный путь. */
        data object Transient : PrepareResult

        /** Ссылка или креды не годятся: туннель останавливается. */
        data object Fatal : PrepareResult

        /** Подготовка устарела (новый старт/переключение): молча выходим, ничего не трогая. */
        data object Stale : PrepareResult
    }

    private val serviceJob = SupervisorJob()
    private val serviceScope = CoroutineScope(serviceJob + Dispatchers.Default)

    private var wakeLock: PowerManager.WakeLock? = null
    private var wakeLockExpiresAtElapsedMs = 0L
    private var wifiLock: WifiManager.WifiLock? = null
    private var updateJob: Job? = null
    private var notificationStateJob: Job? = null
    private var startJob: Job? = null
    @Volatile
    private var startGeneration = 0L
    private var lastNotificationText: String? = null
    private var lastNotificationPostElapsedMs = 0L
    @Volatile
    private var isStopping = false
    @Volatile
    private var resourcesReleased = false
    private var foregroundStarted = false
    private lateinit var connectivityManager: ConnectivityManager
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var airplaneModeReceiver: BroadcastReceiver? = null
    private var packageChangeReceiver: BroadcastReceiver? = null
    private var packageChangeReloadJob: Job? = null
    private var networkSwapJob: Job? = null
    private var networkLossJob: Job? = null
    private val physicalNetworks = PhysicalNetworkTracker<Network>()
    private val physicalCandidates = mutableSetOf<Network>()
    private val vkProbeJobs = mutableMapOf<Network, Job>()
    private val vkProbeLock = Any()
    private var vkRecoveryJob: Job? = null
    @Volatile
    private var callRecoveryJob: Job? = null
    private val vkCallReplacementBudget = VkCallReplacementBudget()
    private val vkCallStallBudget = VkCallReplacementBudget(max = 3)
    private var autoPauseSettingsJob: Job? = null
    private var autoPauseWifiWatchJob: Job? = null
    @Volatile
    private var profileSwitchJob: Job? = null
    private val autoPauseMutex = Mutex()
    private val wifiNetworkLock = Any()
    private val physicalWifiNetworks = mutableSetOf<Network>()
    @Volatile
    private var autoPauseOnWifiEnabled = false
    @Volatile
    private var autoPauseRequested = false
    @Volatile
    private var autoPausedForWifi = false

    override fun onCreate() {
        super.onCreate()
        TunnelManager.activeScope = serviceScope
        createNotificationChannel()

        acquireWakeLock()
        connectivityManager = getSystemService(ConnectivityManager::class.java)
        registerAirplaneModeReceiver()
        registerPackageChangeReceiver()
        registerPhysicalNetworkCallback()
        observeAutoPauseOnWifi()
        observeActiveProfile()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent == null) {
            return if (restoreTunnel()) START_STICKY else START_NOT_STICKY
        }

        when (intent.action) {
            "START" -> {
                // Бюджет замен звонков — на одну попытку старта, а не на всю жизнь сервиса.
                vkCallReplacementBudget.reset()
                vkCallStallBudget.reset()
                if (isStopping) return START_NOT_STICKY
                isStopping = false
                resourcesReleased = false
                startJob?.cancel()
                val requestGeneration = ++startGeneration
                autoPauseRequested = true
                TunnelManager.starting.value = true
                val notification = createNotification("Запуск...")
                if (!tryStartPersistentForeground(notification, "запуск VPN")) {
                    TunnelManager.starting.value = false
                    stopSelf()
                    return START_NOT_STICKY
                }

                val intentGenId = intent.getLongExtra("generation_id", 0L)
                val intentSalt = intent.getStringExtra("session_salt") ?: ""

                startJob = serviceScope.launch {
                    try {
                        val store = SettingsStore(applicationContext)
                        // Старая ссылка могла нести token=; креды живут в хранилище,
                        // поэтому миграция идёт до чтения настроек старта. Идемпотентна.
                        // Миграция обходит весь реестр профилей, а не только активный.
                        store.profile.migrateLinkCredentialsIfNeeded()
                        // Профиль сессии читается один раз — до первой записи. Дальше
                        // все чтения и записи идут по этому ID, даже если активный
                        // профиль сменят в полёте: старт собран из одного профиля.
                        val sessionProfile = store.profile.activeProfile.first()
                        // Явный START при остановленном туннеле — новое подключение:
                        // снова начинаем с auto_api. Повторный START поверх живого
                        // auto_js не должен гасить restore-флаг.
                        if (!TunnelManager.running.value) {
                            setAutoFallbackActive(store, sessionProfile, false)
                        }
                        val sessionSnapshot = store.profile.prepareSnapshot(sessionProfile)
                        if (sessionSnapshot == null) {
                            TunnelManager.starting.value = false
                            TunnelManager.updateLog(
                                "connection_profile_missing",
                                "[ПОДКЛЮЧЕНИЕ] Профиль подключения больше не существует",
                                99,
                                true,
                            )
                            launch(Dispatchers.Main) {
                                if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false)
                            }
                            return@launch
                        }
                        autoPauseOnWifiEnabled = store.autoPauseOnWifi.first()
                        TunnelManager.isLoggingEnabled = store.participantShowLogs.first()
                        if (reconcileWifiAutoPause()) {
                            TunnelManager.starting.value = false
                            return@launch
                        }
                        if (!isCurrentStart(requestGeneration)) return@launch
                        val genId = store.reserveConnectionGeneration(intentGenId)
                        val salt = if (intentSalt.isNotBlank() && genId == intentGenId) {
                            intentSalt
                        } else {
                            newTunnelSessionId()
                        }

                        val requestedWorkers = intent.getIntExtra("workers_per_hash", 18)
                        val vkAuthMode = sanitizeVkAuthMode(intent.getStringExtra("vk_auth_mode"))
                        val configuredHashMode = sessionSnapshot.vkHashMode
                        val maxWorkers = CsqttConstants.Tunnel.MAX_WORKERS
                        val workersPerHash = WorkerCountPolicy.normalize(requestedWorkers, maximum = maxWorkers)
                        TunnelManager.isLoggingEnabled = store.participantShowLogs.first()
                        val credentialBlocker = VkCredentialStartPolicy.blockedReason(
                            hashMode = configuredHashMode,
                            hasToken = store.profile.vkAccessToken(sessionProfile).isNotBlank(),
                        )
                        if (credentialBlocker != null) {
                            TunnelManager.starting.value = false
                            TunnelManager.updateLog(
                                "vk_credentials_blocked",
                                "[ПОДКЛЮЧЕНИЕ] Запуск не начат: $credentialBlocker",
                                99,
                                true,
                            )
                            launch(Dispatchers.Main) {
                                if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false)
                            }
                            return@launch
                        }
                        if (!awaitVkNetwork()) {
                            TunnelManager.starting.value = false
                            return@launch
                        }
                        if (!isCurrentStart(requestGeneration)) return@launch
                        val resolvedHashes = resolveVkWithFallback(
                            store,
                            workersPerHash,
                            profile = sessionProfile,
                            configuredHashMode = configuredHashMode,
                            resumeAutoJs = false,
                        )
                        if (resolvedHashes == null) {
                            TunnelManager.starting.value = false
                            // Причина уже залогирована resolveVkWithFallback
                            // (transient/недоступен/Авто ВК не поднялся).
                            launch(Dispatchers.Main) { if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false) }
                            return@launch
                        }

                        val params = TunnelParams(
                            peer = intent.getStringExtra("peer") ?: "",
                            vkHashes = resolvedHashes.value,
                            workersPerHash = workersPerHash,
                            port = intent.getIntExtra("port", 0),
                            profile = sessionProfile,
                            sni = intent.getStringExtra("sni") ?: "",
                            password = intent.getStringExtra("connection_password") ?: "",
                            protocol = intent.getStringExtra("protocol") ?: "udp",
                            vkAuthMode = if (resolvedHashes.mode == CsqttConstants.VkAutoHash.MODE_AUTO_JS) {
                                CsqttConstants.VkAuth.MODE_AUTO_JS
                            } else {
                                vkAuthMode
                            },
                            captchaMode = sanitizeCaptchaMode(intent.getStringExtra("captcha_mode")),
                            captchaSolveMethod = intent.getStringExtra("captcha_solve_method") ?: "auto",
                            fingerprint = intent.getStringExtra("fingerprint") ?: "firefox",
                            clientIds = intent.getStringExtra("client_ids") ?: CsqttConstants.Tunnel.DEFAULT_CLIENT_IDS,
                            obfsMode = intent.getStringExtra("obfs_mode")
                                ?.takeIf { it == "unified" }
                                ?: CsqttConstants.Tunnel.DEFAULT_OBFS_MODE,
                            turnTransport = intent.getStringExtra("turn_transport")
                                ?.takeIf { it == CsqttConstants.Tunnel.TURN_TRANSPORT_TCP_TLS }
                                ?: CsqttConstants.Tunnel.DEFAULT_TURN_TRANSPORT,
                            customTurnIps = intent.getStringExtra("custom_turn_ips") ?: "",
                            generationId = genId,
                            sessionSalt = salt,
                            allowHashRedistribution = resolvedHashes.allowWorkerRedistribution,
                            vkHashMode = resolvedHashes.mode,
                            vkAccessToken = resolvedHashes.accessToken,
                            vkJoinCalls = resolvedHashes.calls,
                        )
                        launch(Dispatchers.Main) {
                            if (isCurrentStart(requestGeneration)) startTunnel(params)
                        }
                    } catch (e: CancellationException) {
                        throw e
                    } catch (e: Exception) {
                        Log.e("TunnelService", "Unable to prepare tunnel start", e)
                        TunnelManager.updateLog(
                            "service_start_error",
                            "Ошибка подготовки VPN-сервиса: ${e.message ?: e.javaClass.simpleName}",
                            99,
                            true,
                        )
                        TunnelManager.starting.value = false
                        launch(Dispatchers.Main) { if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false) }
                    }
                }
            }
            "STOP", "DISCONNECT" -> {
                stopTunnel(finishVkCalls = false)
            }
            CsqttConstants.General.ACTION_RECONNECT_ACTIVE_PROFILE -> {
                if (isStopping || autoPausedForWifi || !TunnelManager.wantsTunnel()) {
                    return START_STICKY
                }
                serviceScope.launch {
                    val profile = SettingsStore(applicationContext).profile.activeProfile.first()
                    reconnectForProfile(profile)
                }
            }
            CsqttConstants.General.ACTION_RESTART_WHEN_VK_REACHABLE -> verifyVkAndRestart()
            CsqttConstants.General.ACTION_VERIFY_VK_REACHABILITY -> verifyVkAndSuspend()
            CsqttConstants.General.ACTION_RECOVER_VK_CALL -> {
                recoverUnavailableVkCall(
                    intent.getStringExtra(CsqttConstants.General.EXTRA_UNAVAILABLE_VK_HASH).orEmpty(),
                    intent.getIntExtra(
                        CsqttConstants.General.EXTRA_UNAVAILABLE_VK_CODE,
                        TunnelEventParser.CALL_NOT_FOUND_CODE,
                    ),
                )
            }
            "RESTORE_NOTIFICATION" -> {
                if (foregroundStarted && !isStopping) {
                    lastNotificationText = null
                    lastNotificationPostElapsedMs = 0L
                    updateNotification(currentNotificationText())
                }
            }
        }
        return START_STICKY
    }

    private fun restoreTunnel(): Boolean {
        if (isStopping || !serviceJob.isActive) return false
        startJob?.cancel()
        val requestGeneration = ++startGeneration
        isStopping = false
        resourcesReleased = false
        TunnelManager.starting.value = true
        val notification = createNotification("Восстановление соединения...")
        if (!tryStartPersistentForeground(notification, "восстановление VPN")) {
            TunnelManager.starting.value = false
            stopSelf()
            return false
        }

        val appContext = applicationContext
        startJob = serviceScope.launch {
            try {
                val store = SettingsStore(appContext)

                val wasRunning = store.tunnelWasRunning.first()
                if (!wasRunning) {
                    Log.d("TunnelService", "restoreTunnel: tunnelWasRunning=false, автостарт отменён — чужой VPN не нужно убивать")
                    launch(Dispatchers.Main) { stopTunnel() }
                    return@launch
                }
                autoPauseRequested = true
                // Профиль сессии читается один раз; дальше восстановление работает
                // по этому ID и не переразрешает активный профиль.
                val sessionProfile = store.profile.activeProfile.first()
                when (val prepared = prepareTunnelParams(store, sessionProfile) { isCurrentStart(requestGeneration) }) {
                    is PrepareResult.Ready -> {
                        if (!isCurrentStart(requestGeneration)) return@launch
                        launch(Dispatchers.Main) {
                            if (!isCurrentStart(requestGeneration)) return@launch
                            // Флаг журнала профильный: без него автовосстановление
                            // вернулось бы к дефолту `true` и писало поверх выключенного.
                            TunnelManager.isLoggingEnabled = store.participantShowLogs.first()
                            startTunnel(prepared.params)
                        }
                    }
                    PrepareResult.Stale -> return@launch
                    PrepareResult.Transient -> return@launch
                    PrepareResult.Fatal -> launch(Dispatchers.Main) {
                        if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false)
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.e("TunnelService", "Unable to restore tunnel", e)
                TunnelManager.updateLog(
                    "service_restore_error",
                    "Ошибка восстановления VPN: ${e.message ?: e.javaClass.simpleName}",
                    99,
                    true,
                )
                launch(Dispatchers.Main) {
                    if (isCurrentStart(requestGeneration)) stopTunnel(finishVkCalls = false)
                }
            }
        }
        return true
    }

    /**
     * Снимок параметров туннеля для **явного** профиля сессии.
     * Туннель здесь не останавливается: решение принимает вызывающий, у которого есть
     * своя генерация старта и guard `isCurrentStart`.
     */
    private suspend fun prepareTunnelParams(
        store: SettingsStore,
        profile: Int,
        isCurrent: () -> Boolean,
    ): PrepareResult {
        // Ссылка могла сохраниться с token= до разделения кредов: переносим их
        // в хранилище до resolveConnectionSource. Повторный прогон — no-op.
        store.profile.migrateLinkCredentialsIfNeeded()
        if (!isCurrent()) return PrepareResult.Stale

        autoPauseOnWifiEnabled = store.autoPauseOnWifi.first()
        if (reconcileWifiAutoPause()) return PrepareResult.Transient

        val source = resolveConnectionSource(store, profile)
        if (source == null) {
            TunnelManager.updateLog(
                "connection_source_error",
                "[ПОДКЛЮЧЕНИЕ] Не удалось разобрать сохранённую ссылку CSQTT. Откройте настройки подключения.",
                99,
                true,
            )
            return PrepareResult.Fatal
        }
        // Один снимок профиля на весь запуск: если активный профиль сменят в полёте,
        // ссылка, креды и параметры останутся от профиля этой сессии.
        val snapshot = store.profile.prepareSnapshot(profile)
        if (snapshot == null) {
            TunnelManager.updateLog(
                "connection_profile_missing",
                "[ПОДКЛЮЧЕНИЕ] Профиль подключения больше не существует",
                99,
                true,
            )
            return PrepareResult.Fatal
        }
        val genId = store.reserveConnectionGeneration()
        val salt = newTunnelSessionId()
        val requestedVkAuthMode = sanitizeVkAuthMode(snapshot.vkAuthMode)
        val vkAuthMode = requestedVkAuthMode
        val workersPerHash = WorkerCountPolicy.normalize(snapshot.workersPerHash)
        val configuredHashMode = snapshot.vkHashMode
        val credentialBlocker = VkCredentialStartPolicy.blockedReason(
            hashMode = configuredHashMode,
            hasToken = store.profile.vkAccessToken(profile).isNotBlank(),
        )
        if (credentialBlocker != null) {
            TunnelManager.updateLog(
                "vk_credentials_blocked",
                "[ПОДКЛЮЧЕНИЕ] Запуск не начат: $credentialBlocker",
                99,
                true,
            )
            return PrepareResult.Fatal
        }
        if (!awaitVkNetwork()) {
            // 60-секундное ожидание сети не повод убивать живой старый процесс.
            TunnelManager.starting.value = false
            return PrepareResult.Transient
        }
        // Долгое ожидание — ещё и окно, в котором профиль могли сменить или туннель
        // остановить: без этой проверки мы выпустили бы звонки VK и потратили
        // generation для старта, который уже никто не ждёт.
        if (!isCurrent()) return PrepareResult.Stale
        val resolvedHashes = resolveVkWithFallback(
            store,
            workersPerHash,
            profile = profile,
            configuredHashMode = configuredHashMode,
            resumeAutoJs = true,
        )
        val params = TunnelParams(
            peer = source.peer,
            vkHashes = resolvedHashes?.value ?: "",
            workersPerHash = workersPerHash,
            port = 0,
            profile = profile,
            sni = snapshot.sni,
            password = source.password,
            obfsMode = snapshot.obfsMode,
            turnTransport = snapshot.turnTransport,
            customTurnIps = snapshot.customTurnIps,
            vkAuthMode = if (resolvedHashes?.mode == CsqttConstants.VkAutoHash.MODE_AUTO_JS) {
                CsqttConstants.VkAuth.MODE_AUTO_JS
            } else {
                vkAuthMode
            },
            captchaMode = sanitizeCaptchaMode(snapshot.captchaMode),
            captchaSolveMethod = snapshot.captchaSolveMethod,
            fingerprint = snapshot.fingerprint,
            clientIds = snapshot.clientIds,
            generationId = genId,
            sessionSalt = salt,
            allowHashRedistribution = resolvedHashes?.allowWorkerRedistribution == true,
            vkHashMode = resolvedHashes?.mode ?: CsqttConstants.VkAutoHash.MODE_AUTO_API,
            vkAccessToken = resolvedHashes?.accessToken.orEmpty(),
            vkJoinCalls = resolvedHashes?.calls.orEmpty(),
        )
        if (
            params.peer.isNotEmpty() &&
            (
                params.vkHashes.isNotEmpty() ||
                    params.vkHashMode == CsqttConstants.VkAutoHash.MODE_AUTO_JS
            )
        ) {
            return PrepareResult.Ready(params)
        }
        // Причина уже залогирована resolveVkWithFallback; не дублируем.
        return PrepareResult.Fatal
    }

    private suspend fun resolveAutoHashes(
        store: SettingsStore,
        workersPerHash: Int,
        profile: Int,
        configuredHashMode: String,
        forcedMode: String? = null,
    ): VkHashesAttempt {
        return when (val mode = forcedMode ?: configuredHashMode) {
            CsqttConstants.VkAutoHash.MODE_AUTO_API -> {
                // Токен и user_id — только из хранилища: ссылка после импорта их не несёт.
                val token = store.profile.vkAccessToken(profile)
                val userId = store.profile.vkAccessTokenUserId(profile)
                when (
                    val outcome = VkAutoCallsManager.ensureCalls(
                        applicationContext,
                        token,
                        workersPerHash,
                        profile = profile,
                        userId = userId,
                    )
                ) {
                    is VkAutoCallsOutcome.Started -> VkHashesAttempt(
                        ResolvedVkHashes(
                            outcome.result.hashes,
                            outcome.result.needsWorkerRedistribution,
                            mode,
                            token,
                            outcome.result.calls,
                        ),
                    )
                    is VkAutoCallsOutcome.Failed -> VkHashesAttempt(null, outcome.failure)
                }
            }

            CsqttConstants.VkAutoHash.MODE_AUTO_JS -> {
                val token = store.profile.vkAccessToken(profile)
                if (token.isBlank()) {
                    VkHashesAttempt(null, VkAutoCallsFailure.NO_TOKEN)
                } else {
                    VkHashesAttempt(
                        ResolvedVkHashes(
                            "",
                            true,
                            mode,
                            token,
                        ),
                    )
                }
            }

            else -> VkHashesAttempt(null, VkAutoCallsFailure.VK_REJECTED)
        }
    }

    /**
     * Единая точка старта: `auto_api` первичный, `auto_js` — transient fallback.
     * `resumeAutoJs` включается только для restore/reconnect того же профиля:
     * иначе явный START снова начинает с `auto_api`.
     */
    private suspend fun resolveVkWithFallback(
        store: SettingsStore,
        workersPerHash: Int,
        profile: Int,
        configuredHashMode: String,
        resumeAutoJs: Boolean,
    ): ResolvedVkHashes? {
        val previous = TunnelManager.getCurrentParams()
        val persistedFallback = resumeAutoJs &&
            previous == null &&
            isAutoFallbackActive(store, profile)
        val resumeFallback = shouldResumeAutoJs(
            resumeAutoJs = resumeAutoJs,
            currentProfile = previous?.profile,
            currentHashMode = previous?.vkHashMode,
            profile = profile,
        ) || persistedFallback
        if (resumeFallback) {
            val resumed = resolveAutoHashes(
                store,
                workersPerHash,
                profile,
                configuredHashMode,
                forcedMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
            ).hashes
            if (resumed == null) {
                setAutoFallbackActive(store, profile, false)
                logVkFallbackFailure("не удалось продолжить Авто ВК")
            }
            return resumed
        }

        val primary = resolveAutoHashes(store, workersPerHash, profile, configuredHashMode)
        if (primary.hashes != null) {
            if (resumeAutoJs) {
                setAutoFallbackActive(store, profile, false)
            }
            return primary.hashes
        }

        val failure = primary.failure ?: VkAutoCallsFailure.VK_REJECTED
        val token = store.profile.vkAccessToken(profile)
        val decision = VkAutoFallbackPolicy.onStartFailure(
            failure = failure,
            hasToken = token.isNotBlank(),
            tokenInvalid = TunnelManager.isVkTokenInvalid(),
        )
        if (decision != VkFallbackDecision.FALLBACK) {
            logVkFallbackUnavailable(decision)
            return null
        }

        val message = VkAutoFallbackPolicy.startLog(VkAutoFallbackPolicy.failureReason(failure))
        TunnelManager.updateLog("vk_auto_fallback_start", message, 60, false)
        Log.i("CSQTT/VK", message)
        setAutoFallbackActive(store, profile, true)
        val fallback = resolveAutoHashes(
            store,
            workersPerHash,
            profile,
            configuredHashMode,
            forcedMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
        ).hashes
        if (fallback == null) {
            setAutoFallbackActive(store, profile, false)
            logVkFallbackFailure("не удалось создать звонок Авто ВК")
        }
        return fallback
    }

    private fun logVkFallbackUnavailable(decision: VkFallbackDecision) {
        val reason = VkAutoFallbackPolicy.stopReason(decision)
        val (key, message) = if (decision == VkFallbackDecision.STOP_TRANSIENT) {
            "vk_auto_transient" to VkAutoFallbackPolicy.transientLog(reason)
        } else {
            "vk_auto_unavailable" to VkAutoFallbackPolicy.unavailableLog(reason)
        }
        TunnelManager.updateLog(key, message, 90, true)
        Log.w("CSQTT/VK", message)
    }

    private fun logVkFallbackFailure(reason: String) {
        val message = VkAutoFallbackPolicy.autoJsFailedLog(reason)
        TunnelManager.updateLog("vk_auto_js_failed", message, 99, true)
        Log.w("CSQTT/VK", message)
    }

    private suspend fun isAutoFallbackActive(store: SettingsStore, profile: Int): Boolean =
        try {
            store.profile.autoJsFallbackActive(profile)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w("CSQTT/VK", "Не удалось прочитать fallback-флаг профиля $profile", e)
            false
        }

    private suspend fun setAutoFallbackActive(
        store: SettingsStore,
        profile: Int,
        active: Boolean,
    ) {
        try {
            store.profile.saveAutoJsFallbackActive(profile, active)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w("CSQTT/VK", "Не удалось сохранить fallback-флаг профиля $profile", e)
        }
    }

    /**
     * Рантайм-переход при исчерпании бюджета замен/стойки. Возвращает `true`,
     * если процесс уже перезапущен с `auto_js`; `false` — вызывающий обязан
     * остановить туннель.
     */
    private suspend fun tryFallbackFromAutoApi(
        previous: TunnelParams,
        store: SettingsStore,
        profile: Int,
        workers: Int,
        reason: String,
    ): Boolean {
        val decision = VkAutoFallbackPolicy.onRuntimeExhausted(
            failure = VkAutoCallsFailure.NO_CALLS,
            hasToken = store.profile.vkAccessToken(profile).isNotBlank(),
            tokenInvalid = TunnelManager.isVkTokenInvalid(),
        )
        if (decision != VkFallbackDecision.FALLBACK) {
            logVkFallbackUnavailable(decision)
            return false
        }

        val message = VkAutoFallbackPolicy.runtimeLog(reason)
        TunnelManager.updateLog("vk_auto_fallback_runtime", message, 60, false)
        Log.i("CSQTT/VK", message)
        setAutoFallbackActive(store, profile, true)
        val fallback = resolveAutoHashes(
            store,
            workers,
            profile,
            previous.vkHashMode,
            forcedMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
        ).hashes
        if (fallback == null) {
            setAutoFallbackActive(store, profile, false)
            logVkFallbackFailure("не удалось создать звонок Авто ВК")
            return false
        }

        val nextGeneration = store.reserveConnectionGeneration(
            proposed = if (previous.generationId == Long.MAX_VALUE) {
                Long.MAX_VALUE
            } else {
                previous.generationId + 1
            },
        )
        val next = previous.withAutoJsFallback(
            token = fallback.accessToken,
            generationId = nextGeneration,
            sessionSalt = newTunnelSessionId(),
        )
        serviceScope.launch(Dispatchers.Main) {
            TunnelManager.start(applicationContext, next, isSwitching = true)
        }
        return true
    }

    private fun recoverUnavailableVkCall(hash: String, code: Int) {
        // Токен отвергнут VK: ремонт остановлен. Ни бюджета замен, ни паузы,
        // ни нового calls.start — живые звонки и реестр уже сохранены выше.
        if (TunnelManager.isVkTokenInvalid()) {
            // TokenInvalid обрабатывает TunnelManager: он логирует/останавливает
            // auto_js один раз. Здесь не дублируем строку и не запускаем stop.
            TunnelManager.completeVkCallRecovery()
            return
        }
        if (hash.isBlank()) {
            TunnelManager.completeVkCallRecovery()
            return
        }
        callRecoveryJob = serviceScope.launch {
            var restartScheduled = false
            try {
                val previous = TunnelManager.getCurrentParams() ?: return@launch
                val store = SettingsStore(applicationContext)
                val activeProfile = store.profile.activeProfile.first()
                // Профиль сменили, а процесс всё ещё на старом снимке: переключение,
                // скорее всего, упало транзиентно (нет сети). Хоронить восстановление
                // нельзя — повторяем переключение: prepare либо поднимет новый профиль,
                // либо снова оставит старое подключение живым.
                if (previous.profile >= 0 && previous.profile != activeProfile) {
                    TunnelManager.completeVkCallRecovery()
                    reconnectForProfile(activeProfile)
                    return@launch
                }
                // Восстановление работает по профилю сессии, а не по разрешённому
                // активному: процесс и его звонки принадлежат снимку.
                val sessionProfile = previous.profile.takeIf { it >= 0 } ?: activeProfile
                val snapshot = store.profile.prepareSnapshot(sessionProfile) ?: return@launch
                val vkHashMode = previous.vkHashMode
                val source = resolveConnectionSource(store, sessionProfile) ?: return@launch
                val accountAutoJs = previous.vkAuthMode == CsqttConstants.VkAuth.MODE_AUTO_JS ||
                    vkHashMode == CsqttConstants.VkAutoHash.MODE_AUTO_JS
                val workers = WorkerCountPolicy.normalize(
                    snapshot.workersPerHash,
                    maximum = CsqttConstants.Tunnel.MAX_WORKERS,
                )
                // auto_js — единственный звонок. Код 0 — застой credential'а:
                // ограниченный retry в том же режиме. Реальная смерть звонка/
                // токена — стоп, без бесконечного resolveAutoHashes по кругу.
                if (accountAutoJs) {
                    if (code == 0) {
                        if (!vkCallStallBudget.tryConsume()) {
                            setAutoFallbackActive(store, sessionProfile, false)
                            logVkFallbackFailure("застой Авто ВК: лимит повторов исчерпан")
                            launch(Dispatchers.Main) { TunnelManager.stop() }
                            return@launch
                        }
                        TunnelManager.updateLog(
                            "vk_auto_stall_retry",
                            "[VK] Авто ВК: застой credential'а · повтор через 30 с",
                            36,
                            false,
                        )
                        delay(30_000L)
                        if (TunnelManager.getCurrentParams() == null) return@launch
                        setAutoFallbackActive(store, sessionProfile, true)
                        val retry = resolveAutoHashes(
                            store,
                            workers,
                            sessionProfile,
                            vkHashMode,
                            forcedMode = CsqttConstants.VkAutoHash.MODE_AUTO_JS,
                        ).hashes
                        if (retry == null) {
                            setAutoFallbackActive(store, sessionProfile, false)
                            logVkFallbackFailure("не удалось повторить Авто ВК после застоя")
                            launch(Dispatchers.Main) { TunnelManager.stop() }
                            return@launch
                        }
                        val nextGeneration = store.reserveConnectionGeneration(
                            proposed = if (previous.generationId == Long.MAX_VALUE) {
                                Long.MAX_VALUE
                            } else {
                                previous.generationId + 1
                            },
                        )
                        val next = previous.withAutoJsFallback(
                            token = retry.accessToken,
                            generationId = nextGeneration,
                            sessionSalt = newTunnelSessionId(),
                        )
                        launch(Dispatchers.Main) {
                            TunnelManager.start(applicationContext, next, isSwitching = true)
                        }
                        return@launch
                    }
                    setAutoFallbackActive(store, sessionProfile, false)
                    logVkFallbackFailure("звонок Авто ВК недоступен (код $code)")
                    launch(Dispatchers.Main) { TunnelManager.stop() }
                    return@launch
                }
                val resolved = when {
                    vkHashMode == CsqttConstants.VkAutoHash.MODE_AUTO_API -> {
                        val profile = sessionProfile
                        val callStore = VkCallStore(applicationContext)
                        // Доменный код значит, что ссылка мертва. Иначе — сеть, застой без
                        // credential'а или чужая ошибка: ссылка, скорее всего, жива, и её
                        // стоит повторить, а не выбрасывать.
                        var replaceLink = VkCallEventPolicy.isCallDomainCode(code)
                        if (!replaceLink) {
                            val nowMs = System.currentTimeMillis()
                            var dropped = false
                            var failedCount: Int? = null
                            try {
                                callStore.update(profile) { current ->
                                    val entry = current.firstOrNull { it.hash == hash }
                                    if (entry == null) {
                                        // Хеша нет в реестре (auto_js или чужая
                                        // сессия) — учитывать нечего, оставляем прежний путь.
                                        current
                                    } else {
                                        val failed = VkCallReusePolicy.registerFailure(entry, nowMs)
                                        failedCount = failed.failCount
                                        dropped = VkCallReusePolicy.shouldDrop(failed)
                                        if (dropped) {
                                            current.filterNot { it.callId == entry.callId }
                                        } else {
                                            current.map { if (it.callId == entry.callId) failed else it }
                                        }
                                    }
                                }
                            } catch (e: CancellationException) {
                                throw e
                            } catch (e: Exception) {
                                Log.w("TunnelService", "Не удалось учесть сбой звонка $hash", e)
                            }
                            replaceLink = dropped
                            val stallCount = failedCount
                            if (!replaceLink && stallCount != null) {
                                // Застой помечает hash недоступным и останавливает группу в
                                // текущем процессе: без перезапуска поток не вернётся, поэтому
                                // перезапускаем, но с паузой (лимиты VK остывают) и бюджетом.
                                if (!vkCallStallBudget.tryConsume()) {
                                    if (
                                        tryFallbackFromAutoApi(
                                            previous,
                                            store,
                                            sessionProfile,
                                            workers,
                                            "исчерпан лимит повторов после застоя",
                                        )
                                    ) {
                                        return@launch
                                    }
                                    // failover/отказ уже залогирован выше.
                                    launch(Dispatchers.Main) { TunnelManager.stop() }
                                    return@launch
                                }
                                TunnelManager.updateLog(
                                    "vk_call_stall_retry",
                                    "[VK] Застой по хешу \"${displayVkHash(hash)}\" · повтор через 30 с ($stallCount/${VkCallReusePolicy.MAX_FAILURES})",
                                    36,
                                    false,
                                )
                                delay(30_000L)
                                // Пользователь мог остановить туннель за время паузы: stopLocked обнуляет
                                // currentParams, и отложенный старт не должен воскрешать остановленный туннель.
                                if (TunnelManager.getCurrentParams() == null) return@launch
                            }
                        }
                        if (replaceLink) {
                            if (!vkCallReplacementBudget.tryConsume()) {
                                if (
                                    tryFallbackFromAutoApi(
                                        previous,
                                        store,
                                        sessionProfile,
                                        workers,
                                        "исчерпан лимит замен звонков",
                                    )
                                ) {
                                    return@launch
                                }
                                // failover/отказ уже залогирован выше.
                                launch(Dispatchers.Main) { TunnelManager.stop() }
                                return@launch
                            }
                            // Мёртвый звонок уже не закрыть — просто забываем его, остальные
                            // ссылки остаются в реестре и переиспользуются без нового calls.start.
                            try {
                                callStore.update(profile) { current ->
                                    current.filterNot { it.hash == hash }
                                }
                            } catch (e: CancellationException) {
                                throw e
                            } catch (e: Exception) {
                                Log.w("TunnelService", "Не удалось убрать звонок $hash из реестра", e)
                            }
                        }
                        val replacedAttempt = resolveAutoHashes(
                            store,
                            workersPerHash = workers,
                            profile = sessionProfile,
                            configuredHashMode = vkHashMode,
                        )
                        val replaced = replacedAttempt.hashes
                        if (
                            replaced == null &&
                            VkAutoFallbackPolicy.isFallbackable(replacedAttempt.failure) &&
                            tryFallbackFromAutoApi(
                                previous,
                                store,
                                sessionProfile,
                                workers,
                                "Авто API не дал замену звонка",
                            )
                        ) {
                            return@launch
                        }
                        replaced
                    }
                    else -> null
                } ?: return@launch
                if (resolved.value.isBlank() && resolved.mode != CsqttConstants.VkAutoHash.MODE_AUTO_JS) {
                    launch(Dispatchers.Main) { TunnelManager.stop() }
                    return@launch
                }
                val nextGeneration = store.reserveConnectionGeneration(
                    proposed = if (previous.generationId == Long.MAX_VALUE) {
                        Long.MAX_VALUE
                    } else {
                        previous.generationId + 1
                    },
                )
                val next = previous.copy(
                    peer = source.peer,
                    vkHashes = resolved.value,
                    workersPerHash = workers,
                    password = source.password,
                    vkAuthMode = if (resolved.mode == CsqttConstants.VkAutoHash.MODE_AUTO_JS) {
                        CsqttConstants.VkAuth.MODE_AUTO_JS
                    } else {
                        previous.vkAuthMode
                    },
                    generationId = nextGeneration,
                    sessionSalt = newTunnelSessionId(),
                    allowHashRedistribution = resolved.allowWorkerRedistribution,
                    vkHashMode = resolved.mode,
                    vkAccessToken = resolved.accessToken,
                    vkJoinCalls = resolved.calls,
                )
                launch(Dispatchers.Main) {
                    TunnelManager.start(applicationContext, next, isSwitching = true)
                }
                restartScheduled = true
            } finally {
                if (!restartScheduled) TunnelManager.completeVkCallRecovery()
                if (callRecoveryJob === coroutineContext[Job]) callRecoveryJob = null
            }
        }
    }

    private fun tryStartPersistentForeground(notification: Notification, operation: String): Boolean {
        return try {
            startPersistentForeground(notification)
            true
        } catch (e: Exception) {
            Log.e("TunnelService", "Foreground service rejected during $operation", e)
            TunnelManager.updateLog(
                "foreground_start_error",
                "Android заблокировал foreground-сервис ($operation): ${e.message ?: e.javaClass.simpleName}",
                99,
                true,
            )
            false
        }
    }

    private fun isCurrentStart(generation: Long): Boolean =
        generation == startGeneration && !isStopping && serviceJob.isActive

    private fun startTunnel(params: TunnelParams) {
        if (isStopping || !serviceJob.isActive) return
        autoPauseRequested = true
        if (autoPauseOnWifiEnabled && wifiConnectedForAutoPause()) {
            serviceScope.launch { reconcileWifiAutoPause() }
            return
        }
        updateNotification("Подключение...")
        acquireWakeLock()
        acquireWifiLock()

        CaptchaWebViewManager.onTunnelStart(applicationContext)

        // Синхронный снимок физических сетей перед `TunnelManager.start`: callback'и
        // асинхронны, и без этого первый процесс мог бы стартовать с пустым list-тиром.
        refreshPhysicalDnsServers()

        serviceScope.launch {
            runCatching { SettingsStore(applicationContext).saveTunnelWasRunning(true) }
        }

        TunnelManager.start(this, params)
        if (!physicalNetworks.hasUsableNetwork()) {
            TunnelManager.suspendForNoNetwork(physicalNetworkPauseReason(isAirplaneModeOn()))
        }
        TunnelManager.scope.launch(Dispatchers.Main) {
            VkAutoCallsManager.replayPendingLogs()
        }
        startStatsUpdater()
    }

    private fun registerPhysicalNetworkCallback() {
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                networkLossJob?.cancel()
                networkLossJob = null
                requestWifiAutoPauseReconciliation()
                rememberPhysicalCandidate(network)
                refreshPhysicalDnsServers()
                if (autoPausedForWifi) return
                startVkNetworkProbe(network)
            }

            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                updatePhysicalWifiNetwork(network, capabilities)
                requestWifiAutoPauseReconciliation()
                if (hasPhysicalInternetCapability(capabilities)) {
                    rememberPhysicalCandidate(network)
                    if (!autoPausedForWifi) startVkNetworkProbe(network)
                } else {
                    forgetPhysicalNetwork(network)
                }
                refreshPhysicalDnsServers()
            }

            override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                refreshPhysicalDnsServers()
            }

            override fun onLost(network: Network) {
                forgetPhysicalWifiNetwork(network)
                requestWifiAutoPauseReconciliation()
                forgetPhysicalNetwork(network)
                refreshPhysicalDnsServers()
            }
        }
        networkCallback = callback
        runCatching {
            connectivityManager.registerNetworkCallback(
                NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build(),
                callback,
            )
        }.onFailure {
            Log.w("TunnelService", "Unable to register physical network callback", it)
            networkCallback = null
        }
    }

    private fun rememberPhysicalCandidate(network: Network) {
        synchronized(vkProbeLock) {
            physicalCandidates.add(network)
        }
    }

    private fun isPhysicalCandidate(network: Network): Boolean = synchronized(vkProbeLock) {
        network in physicalCandidates
    }

    private fun startVkNetworkProbe(network: Network) {
        if (autoPausedForWifi) return
        if (physicalNetworks.isUsable(network)) return
        synchronized(vkProbeLock) {
            if (network !in physicalCandidates || vkProbeJobs[network]?.isActive == true) return
            val job = serviceScope.launch(Dispatchers.IO, start = CoroutineStart.LAZY) {
                var failures = 0
                try {
                    while (isActive && !physicalNetworks.isUsable(network)) {
                        if (probeVkThrough(network)) {
                            if (!isActive || !isPhysicalCandidate(network)) return@launch
                            updatePhysicalNetwork(network, true)
                            return@launch
                        }
                        failures++
                        delay(vkProbeRetryDelayMs(failures))
                    }
                } finally {
                    synchronized(vkProbeLock) {
                        if (vkProbeJobs[network] === coroutineContext[Job]) {
                            vkProbeJobs.remove(network)
                        }
                    }
                }
            }
            vkProbeJobs[network] = job
            job.start()
        }
    }

    private fun forgetPhysicalNetwork(network: Network) {
        synchronized(vkProbeLock) {
            physicalCandidates.remove(network)
            vkProbeJobs.remove(network)?.cancel()
        }
        updatePhysicalNetwork(network, false)
    }

    private fun probeVkThrough(network: Network): Boolean = VK_PROBE_URLS.any { address ->
        val url = URL(address)
        probeVkRequest { network.openConnection(url) as HttpURLConnection }
            ?: probeVkUnboundFallback(network, url)
    }

    private fun probeVkUnboundFallback(network: Network, url: URL): Boolean {
        val active = runCatching { connectivityManager.activeNetwork }.getOrNull()
        if (active != null && active != network) return false
        return probeVkRequest { url.openConnection() as HttpURLConnection } ?: false
    }

    private fun probeVkRequest(open: () -> HttpURLConnection): Boolean? {
        val connection = runCatching(open).getOrNull() ?: return null
        return try {
            connection.instanceFollowRedirects = false
            connection.connectTimeout = VK_PROBE_CONNECT_TIMEOUT_MS
            connection.readTimeout = VK_PROBE_READ_TIMEOUT_MS
            connection.useCaches = false
            connection.requestMethod = "GET"
            connection.setRequestProperty("Connection", "close")
            connection.setRequestProperty("Range", "bytes=0-0")
            connection.setRequestProperty("Accept-Encoding", "identity")
            connection.setRequestProperty("User-Agent", "Mozilla/5.0")
            isVkProbeHttpResponse(connection.responseCode)
        } catch (_: Exception) {
            null
        } finally {
            connection.disconnect()
        }
    }

    private suspend fun awaitVkNetwork(): Boolean {
        val deadline = SystemClock.elapsedRealtime() + 60_000L
        while (
            serviceScope.coroutineContext[Job]?.isActive != false &&
            SystemClock.elapsedRealtime() < deadline
        ) {
            if (physicalNetworks.hasUsableNetwork()) return true
            currentPhysicalCandidates().forEach { network ->
                rememberPhysicalCandidate(network)
                startVkNetworkProbe(network)
            }
            delay(250)
        }
        if (serviceScope.coroutineContext[Job]?.isActive != false) {
            TunnelManager.updateLog(
                "vk_network_timeout",
                "[СЕТЬ] Не удалось дождаться доступной сети VK за 60 секунд.",
                99,
                true,
            )
        }
        return false
    }

    private fun currentPhysicalCandidates(): List<Network> {
        val candidates = synchronized(vkProbeLock) { physicalCandidates.toList() }
        if (candidates.isNotEmpty()) return candidates
        val active = runCatching { connectivityManager.activeNetwork }.getOrNull() ?: return emptyList()
        val usable = runCatching {
            connectivityManager.getNetworkCapabilities(active)
                ?.let(::hasPhysicalInternetCapability) == true
        }.getOrDefault(false)
        return if (usable) listOf(active) else emptyList()
    }

    private fun verifyVkAndRestart() {
        if (vkRecoveryJob?.isActive == true) return
        vkRecoveryJob = serviceScope.launch(Dispatchers.IO) {
            try {
                if (!TunnelManager.running.value || TunnelManager.activeWorkers.value != 0) {
                    return@launch
                }
                val candidates = currentPhysicalCandidates()
                val ready = candidates.firstOrNull(::probeVkThrough)
                if (ready != null) {
                    rememberPhysicalCandidate(ready)
                    updatePhysicalNetwork(ready, true)
                    if (TunnelManager.activeWorkers.value == 0) {
                        TunnelManager.restartAfterVkRecovery(applicationContext)
                    }
                    return@launch
                }
                candidates.forEach { network ->
                    rememberPhysicalCandidate(network)
                    startVkNetworkProbe(network)
                }
            }
            finally {
                if (vkRecoveryJob === coroutineContext[Job]) vkRecoveryJob = null
            }
        }
    }

    private fun verifyVkAndSuspend() {
        if (vkRecoveryJob?.isActive == true) return
        vkRecoveryJob = serviceScope.launch(Dispatchers.IO) {
            try {
                val candidates = currentPhysicalCandidates()
                val ready = candidates.firstOrNull(::probeVkThrough)
                if (ready != null) {
                    rememberPhysicalCandidate(ready)
                    updatePhysicalNetwork(ready, true)
                    return@launch
                }
                candidates.forEach { network ->
                    rememberPhysicalCandidate(network)
                    startVkNetworkProbe(network)
                }
            } finally {
                if (vkRecoveryJob === coroutineContext[Job]) vkRecoveryJob = null
            }
        }
    }

    private fun updatePhysicalNetwork(network: Network, usable: Boolean) {
        val transition = physicalNetworks.update(network, usable)
        if (autoPausedForWifi) return
        when (transition) {
            PhysicalNetworkTransition.AVAILABLE -> {
                networkLossJob?.cancel()
                networkLossJob = null
                TunnelManager.onPhysicalNetworkAvailable(applicationContext)
                serviceScope.launch { updateNotification(currentNotificationText(), force = true) }
            }
            PhysicalNetworkTransition.UNAVAILABLE -> {
                networkSwapJob?.cancel()
                schedulePhysicalNetworkLossCheck()
            }
            PhysicalNetworkTransition.CHANGED -> Unit
            PhysicalNetworkTransition.NONE -> Unit
        }
    }

    private fun schedulePhysicalNetworkLossCheck() {
        if (networkLossJob?.isActive == true) return
        networkLossJob = serviceScope.launch {
            delay(NETWORK_LOSS_GRACE_MS)
            if (physicalNetworks.hasUsableNetwork() || autoPausedForWifi) return@launch

            currentPhysicalCandidates().forEach { network ->
                rememberPhysicalCandidate(network)
                startVkNetworkProbe(network)
            }
            if (!physicalNetworks.hasUsableNetwork()) {
                TunnelManager.suspendForNoNetwork(physicalNetworkPauseReason(isAirplaneModeOn()))
                updateNotification(currentNotificationText(), force = true)
            }
        }.also { job ->
            job.invokeOnCompletion {
                if (networkLossJob === job) networkLossJob = null
            }
        }
    }

    private fun registerAirplaneModeReceiver() {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action != Intent.ACTION_AIRPLANE_MODE_CHANGED) return
                if (isAirplaneModeOn() && !physicalNetworks.hasUsableNetwork()) {
                    TunnelManager.suspendForNoNetwork(physicalNetworkPauseReason(true))
                    updateNotification(currentNotificationText(), force = true)
                }
            }
        }
        val registered = runCatching {
            ContextCompat.registerReceiver(
                this,
                receiver,
                IntentFilter(Intent.ACTION_AIRPLANE_MODE_CHANGED),
                ContextCompat.RECEIVER_EXPORTED,
            )
        }.isSuccess
        if (registered) airplaneModeReceiver = receiver
    }

    private fun registerPackageChangeReceiver() {
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                when (intent.action) {
                    Intent.ACTION_PACKAGE_ADDED,
                    Intent.ACTION_PACKAGE_REMOVED,
                    Intent.ACTION_PACKAGE_REPLACED -> onPackageChanged(intent)
                }
            }
        }
        // Схема "package" обязательна: без неё пакетные broadcast'ы не придут.
        val filter = IntentFilter().apply {
            addAction(Intent.ACTION_PACKAGE_ADDED)
            addAction(Intent.ACTION_PACKAGE_REMOVED)
            addAction(Intent.ACTION_PACKAGE_REPLACED)
            addDataScheme("package")
        }
        val registered = runCatching {
            ContextCompat.registerReceiver(
                this,
                receiver,
                filter,
                ContextCompat.RECEIVER_EXPORTED,
            )
        }.isSuccess
        if (registered) packageChangeReceiver = receiver
    }

    private fun onPackageChanged(intent: Intent) {
        if (!TunnelManager.running.value) return
        val rule = TunnelManager.activeServerRoutingRule.value
        val changedPackage = intent.data?.schemeSpecificPart?.takeIf { it.isNotEmpty() } ?: return
        val transportPackages = CsqttConstants.General.VK_TRANSPORT_PACKAGES +
            applicationContext.packageName
        // Снимок пользовательского списка оранжевых: в обычном белом списке они
        // входят в allow-набор, поэтому их переустановка тоже меняет покрытие.
        val orangeEnabled = SettingsStore.cachedOrangeTunnelEnabled
            ?.split(",")
            ?.filter { it.isNotEmpty() }
            ?.toSet()
            .orEmpty()
        fun localSet(raw: String?) = raw?.split(",")?.filter { it.isNotEmpty() }?.toSet().orEmpty()
        val needsRebuild = if (rule != null) {
            val localBlack = localSet(SettingsStore.cachedExcludedApps)
            val rulePackages = rule.packages.toSet()
            fun isInstalledOnDevice(pkg: String) =
                runCatching {
                    applicationContext.packageManager.getPackageInfo(pkg, 0)
                }.isSuccess
            // Предикат подмены — по СЫРОМУ правилу, общий с планом, карточкой
            // и подписью диалога: исключение последнего видимого пакета не
            // должно превращать видимое правило в device-wide подмену.
            val substituted = AppRoutingPolicy.isServerWhitelistInvisible(
                rule.isWhite,
                rulePackages,
                ::isInstalledOnDevice,
            )
            // Пользовательский слой под правилом — всегда чёрный список: под
            // чёрным он дополняет запрет, под белым вычитается из allow-набора.
            // Переустановка исключённого пакета меняет покрытие, поэтому
            // триггер получает тот же список, что и план.
            PackageChangePolicy.needsVpnRebuild(
                rule,
                changedPackage,
                transportPackages,
                orangeEnabled,
                localBlack,
                planSubstituted = substituted,
            )
        } else {
            // Локальный режим: правило исчезло — главный список профиля снова
            // задаёт план. Переустановка пакета из него оставит новый UID не там,
            // поэтому триггер обязателен и здесь.
            val isWhitelist = SettingsStore.cachedIsWhitelist ?: false
            val localPackages = localSet(
                if (isWhitelist) SettingsStore.cachedWhitelistApps else SettingsStore.cachedExcludedApps
            )
            PackageChangePolicy.needsVpnRebuild(isWhitelist, localPackages, changedPackage, transportPackages)
        }
        if (!needsRebuild) return

        // Обновление приложения присылает несколько событий подряд, а пересборка
        // рвёт TCP у UID с изменившимся покрытием: ждём, пока пачка уляжется.
        //
        // Поле дебаунса принадлежит главному потоку: `onReceive` и `onDestroy`
        // приходят на нём, а обработчик завершения естественно завершившейся
        // задачи выполняется на `Dispatchers.Default`. Поэтому и отмена, и запуск,
        // и очистка идут через главный поток: иначе обработчик, прочитав
        // устаревшее поле, обнулил бы ссылку на более новую задачу, и следующая
        // пачка событий уже не смогла бы её отменить.
        serviceScope.launch(Dispatchers.Main.immediate) {
            packageChangeReloadJob?.cancel()
            val job = serviceScope.launch {
                delay(PackageChangePolicy.REBUILD_DEBOUNCE_MS)
                TunnelManager.reloadVpn()
            }
            packageChangeReloadJob = job
            job.invokeOnCompletion {
                serviceScope.launch(Dispatchers.Main.immediate) {
                    if (packageChangeReloadJob === job) packageChangeReloadJob = null
                }
            }
        }
    }

    private fun hasPhysicalInternetCapability(capabilities: NetworkCapabilities): Boolean =
        isEligiblePhysicalNetwork(
            hasInternet = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET),
            notVpn = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN),
            wifi = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI),
            cellular = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR),
        )

    /**
     * Читает DNS физической сети — не VPN. Пока туннель поднят, `activeNetwork`
     * это VPN, и его DNS (`77.88.8.8` на TUN) клиенту напрямую недоступен,
     * поэтому перебираются ВСЕ сети. Вызов идёт на callback-потоке и делает
     * только binder-снимок: тяжёлой работы нет.
     */
    private fun readPhysicalDnsCandidates(): List<PhysicalDnsCandidate> {
        // allNetworks устарел (API 31), но только он даёт все сети без гонки:
        // callback-карта на старте ещё пуста.
        @Suppress("DEPRECATION")
        val networks = runCatching { connectivityManager.allNetworks }.getOrNull() ?: return emptyList()
        val activeNetwork = runCatching { connectivityManager.activeNetwork }.getOrNull()
        return networks.mapNotNull { network ->
            val capabilities = runCatching { connectivityManager.getNetworkCapabilities(network) }
                .getOrNull() ?: return@mapNotNull null
            val linkProperties = runCatching { connectivityManager.getLinkProperties(network) }
                .getOrNull() ?: return@mapNotNull null
            val isVpn = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
            val hasInternet = capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
            // Captive portal: INTERNET без VALIDATED, DNS при этом может работать.
            if (isVpn || !hasInternet) return@mapNotNull null
            PhysicalDnsCandidate(
                active = network == activeNetwork,
                // `usable` — это «VK достижим», а не «DNS жив»: политика сортирует
                // по нему, но не отбрасывает сеть с ещё не подтверждённым VK.
                usable = physicalNetworks.isUsable(network),
                isVpn = isVpn,
                hasInternet = hasInternet,
                isWifi = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI),
                isCellular = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR),
                // Bootstrap — только IPv4; IPv6-адреса в link-тир не попадают.
                ipv4Servers = linkProperties.dnsServers
                    .filterIsInstance<Inet4Address>()
                    .mapNotNull { it.hostAddress },
            )
        }
    }

    private fun refreshPhysicalDnsServers() {
        TunnelManager.onPhysicalDnsChanged(PhysicalDnsPolicy.select(readPhysicalDnsCandidates()))
    }

    private fun isAirplaneModeOn(): Boolean =
        runCatching {
            Settings.Global.getInt(contentResolver, Settings.Global.AIRPLANE_MODE_ON, 0) != 0
        }.getOrDefault(false)

    private fun stopTunnel(finishVkCalls: Boolean = false) {
        startJob?.cancel()
        startJob = null
        startGeneration++
        if (isStopping) return
        isStopping = true
        TunnelManager.stopping.value = true
        stopWifiAutoPauseWatch()
        autoPauseRequested = false
        TunnelManager.starting.value = false
        updateJob?.cancel()
        serviceScope.launch {
            // An in-flight pause can be suspended in DataStore/manager cleanup.
            // Finish manual shutdown after it; the final persisted intent is off.
            autoPauseMutex.withLock {
                autoPausedForWifi = false
                TunnelManager.leaveWifiAutoPause()
                runCatching { SettingsStore(applicationContext).saveTunnelWasRunning(false) }
                releaseTunnelResources(finishVkCalls)
                stopForeground(STOP_FOREGROUND_REMOVE)
                foregroundStarted = false
                stopSelf()
            }
        }
    }

    private fun releaseTunnelResources(finishVkCalls: Boolean = false) {
        if (resourcesReleased) return
        resourcesReleased = true
        stopWifiAutoPauseWatch()
        CaptchaWebViewManager.onTunnelStop()
        // Обычная остановка (finishVkCalls=false) звонки не трогает: ссылки живут в реестре.
        // Завершение VK-звонков сюда приходит только как явное закрытие.
        if (finishVkCalls) {
            val appContext = applicationContext
            TunnelManager.scope.launch(Dispatchers.IO) {
                try {
                    val store = SettingsStore(appContext)
                    val profile = TunnelManager.getCurrentParams()?.profile?.takeIf { it >= 0 }
                        ?: store.profile.activeProfile.first()
                    VkAutoCallsManager.closeAll(
                        appContext,
                        store.profile.vkAccessToken(profile),
                        profile,
                    )
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.w("TunnelService", "Не удалось закрыть звонки VK", e)
                }
            }
        }
        TunnelManager.stop(finishVkCalls, notifyController = false)
        releaseWakeLock()
        releaseWifiLock()
    }

    private fun observeAutoPauseOnWifi() {
        autoPauseSettingsJob?.cancel()
        autoPauseSettingsJob = serviceScope.launch {
            SettingsStore(applicationContext).autoPauseOnWifi.collect { enabled ->
                autoPauseOnWifiEnabled = enabled
                reconcileWifiAutoPause()
            }
        }
    }

    private fun observeActiveProfile() {
        profileSwitchJob?.cancel()
        profileSwitchJob = serviceScope.launch {
            SettingsStore(applicationContext).profile.activeProfile
                .distinctUntilChanged()
                // Первое значение — состояние на момент подписки, а не переключение.
                .drop(1)
                .collect { profile -> onActiveProfileChanged(profile) }
        }
    }

    private fun onActiveProfileChanged(profile: Int) {
        // Снимка ещё нет, но туннель поднимается: старт в полёте собран со СТАРОГО
        // профиля. Неизвестный профиль считается другим, иначе переключение в окне
        // старта потеряется и процесс поднимется не с тем профилем.
        val sessionProfile = TunnelManager.getCurrentParams()?.profile?.takeIf { it >= 0 }
            ?: if (TunnelManager.wantsTunnel()) Int.MIN_VALUE else profile
        when (
            profileSwitchAction(
                sessionProfile = sessionProfile,
                nextProfile = profile,
                stopping = isStopping,
                pausedForWifi = autoPausedForWifi,
                tunnelWanted = TunnelManager.wantsTunnel(),
            )
        ) {
            ProfileSwitchAction.IGNORE -> Unit
            // Автопауза Wi-Fi: процесса нет, выход из паузы пересоберёт параметры сам.
            ProfileSwitchAction.DEFER_TO_RESUME -> Unit
            ProfileSwitchAction.RECONNECT -> reconnectForProfile(profile)
        }
    }

    private fun reconnectForProfile(profile: Int) {
        startJob?.cancel()
        startJob = null
        // Восстановление звонка могло уснуть на 30 с со старым профилем — его отложенный
        // старт не должен перезаписать новый снимок.
        callRecoveryJob?.cancel()
        val generation = ++startGeneration
        if (profile < 0) {
            // Профиля нет: переподключать нечего, туннель должен быть остановлен.
            // Ветка не читает имя профиля и не пишет profile_switch: «-1» — не профиль.
            TunnelManager.updateLog(
                "profile_switch_none",
                "[ПРОФИЛЬ] Профиль не выбран — туннель будет остановлен",
                30,
                false,
            )
            serviceScope.launch(Dispatchers.Main) {
                if (isCurrentStart(generation)) stopTunnel(finishVkCalls = false)
            }
            return
        }
        updateNotification("Подключение...")
        startJob = serviceScope.launch {
            try {
                val store = SettingsStore(applicationContext)
                val name = store.profile.profileName(profile)
                TunnelManager.updateLog(
                    "profile_switch",
                    "[ПРОФИЛЬ] Переключение на «$name» — переподключение",
                    30,
                    false,
                )
                when (val prepared = prepareTunnelParams(store, profile) { isCurrentStart(generation) }) {
                    is PrepareResult.Ready -> launch(Dispatchers.Main) {
                        if (!isCurrentStart(generation)) return@launch
                        ManlCaptchaWebViewManager.cancelCaptcha()
                        vkCallReplacementBudget.reset()
                        vkCallStallBudget.reset()
                        TunnelManager.isLoggingEnabled = store.participantShowLogs.first()
                        if (TunnelManager.hasRunRequest()) {
                            // Смена профиля — граница сессии в журнале: маркер ставит
                            // `start` после выгрузки буфера, иначе строки старого профиля
                            // попали бы в новую сессию и слились бы по ключу.
                            TunnelManager.switchTo(
                                applicationContext,
                                prepared.params,
                                sessionMarker = "[ПРОФИЛЬ] «$name» — новое подключение",
                            )
                        } else {
                            // Процесса ещё не было: обычный старт, иначе requestRestart
                            // вернёт null. Но только если туннель всё ещё нужен: за время
                            // подготовки его могли остановить насовсем (бюджеты/застой).
                            if (!TunnelManager.wantsTunnel()) {
                                TunnelManager.starting.value = false
                                return@launch
                            }
                            TunnelManager.starting.value = true
                            startTunnel(prepared.params)
                        }
                    }
                    PrepareResult.Stale -> Unit
                    PrepareResult.Transient -> {
                        TunnelManager.starting.value = false
                        TunnelManager.updateLog(
                            "profile_switch_transient",
                            "[ПРОФИЛЬ] Не удалось переподключиться на «$name» — оставляем текущее подключение",
                            60,
                            false,
                        )
                    }
                    PrepareResult.Fatal -> {
                        TunnelManager.updateLog(
                            "profile_switch_stopped",
                            "[ПРОФИЛЬ] Профиль «$name» не готов к подключению — туннель остановлен",
                            99,
                            true,
                        )
                        launch(Dispatchers.Main) {
                            if (isCurrentStart(generation)) stopTunnel(finishVkCalls = false)
                        }
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.e("TunnelService", "Unable to switch profile", e)
                TunnelManager.updateLog(
                    "profile_switch_error",
                    "[ERR] Не удалось переключить профиль: ${e.message ?: e.javaClass.simpleName}",
                    99,
                    true,
                )
                launch(Dispatchers.Main) {
                    if (isCurrentStart(generation)) stopTunnel(finishVkCalls = false)
                }
            }
        }
    }

    private fun requestWifiAutoPauseReconciliation() {
        serviceScope.launch {
            reconcileWifiAutoPause()
        }
    }

    private suspend fun reconcileWifiAutoPause(): Boolean = runWifiAutoPauseTransition(serviceScope) {
        autoPauseMutex.withLock {
            if (isStopping) return@withLock autoPausedForWifi
            when (
                wifiAutoPauseAction(
                    enabled = autoPauseOnWifiEnabled,
                    wifiConnected = wifiConnectedForAutoPause(),
                    desiredRunning = autoPauseRequested,
                    paused = autoPausedForWifi,
                )
            ) {
                WifiAutoPauseAction.PAUSE -> enterWifiAutoPause()
                WifiAutoPauseAction.RESUME -> resumeFromWifiAutoPause()
                WifiAutoPauseAction.NONE -> Unit
            }
            autoPausedForWifi
        }
    }

    private suspend fun enterWifiAutoPause() {
        if (!autoPauseRequested || !autoPauseOnWifiEnabled || !wifiConnectedForAutoPause()) return
        autoPausedForWifi = true
        updateJob?.cancel()
        updateJob = null
        networkSwapJob?.cancel()
        networkSwapJob = null
        vkRecoveryJob?.cancel()
        vkRecoveryJob = null
        startJob?.cancel()
        startJob = null
        startGeneration++
        synchronized(vkProbeLock) {
            vkProbeJobs.values.forEach(Job::cancel)
            vkProbeJobs.clear()
        }
        CaptchaWebViewManager.onTunnelStop()
        val completed = completeWifiAutoPause(
            isRequested = { autoPauseRequested && !isStopping },
            saveRunningIntent = { SettingsStore(applicationContext).saveTunnelWasRunning(true) },
            pauseDataPlane = { TunnelManager.pauseForWifi() },
        )
        if (!completed) return
        releaseWakeLock()
        releaseWifiLock()
        updateNotification("Ожидание. Автопауза при Wi-Fi")
        startWifiAutoPauseWatch()
    }

    private fun resumeFromWifiAutoPause() {
        if (!autoPausedForWifi || !autoPauseRequested || isStopping) return
        autoPausedForWifi = false
        stopWifiAutoPauseWatch()
        TunnelManager.leaveWifiAutoPause()
        acquireWakeLock()
        TunnelManager.updateLog(
            "wifi_auto_resume",
            "[NET] Автопауза Wi-Fi завершена · восстановление подключения",
            2,
            false,
            LogLevel.NET,
        )
        updateNotification("Подключение...")
        if (!restoreTunnel()) stopTunnel()
    }

    private fun startWifiAutoPauseWatch() {
        if (autoPauseWifiWatchJob?.isActive == true) return
        val job = serviceScope.launch(start = CoroutineStart.LAZY) {
            try {
                while (autoPausedForWifi && autoPauseRequested && isActive) {
                    delay(AUTO_PAUSE_WIFI_RECONCILE_MS)
                    reconcileWifiAutoPause()
                }
            } finally {
                if (autoPauseWifiWatchJob === coroutineContext[Job]) {
                    autoPauseWifiWatchJob = null
                }
            }
        }
        autoPauseWifiWatchJob = job
        job.start()
    }

    private fun stopWifiAutoPauseWatch() {
        autoPauseWifiWatchJob?.cancel()
        autoPauseWifiWatchJob = null
    }

    private fun updatePhysicalWifiNetwork(network: Network, capabilities: NetworkCapabilities) {
        val physicalWifi = hasPhysicalWifiCapability(capabilities)
        synchronized(wifiNetworkLock) {
            if (physicalWifi) {
                physicalWifiNetworks.add(network)
            } else {
                physicalWifiNetworks.remove(network)
            }
        }
    }

    private fun forgetPhysicalWifiNetwork(network: Network) {
        synchronized(wifiNetworkLock) {
            physicalWifiNetworks.remove(network)
        }
    }

    private fun wifiConnectedForAutoPause(): Boolean {
        return effectiveWifiAutoPauseConnection(
            callbackWifiConnected = hasPhysicalWifiNetwork(),
            defaultPhysicalWifiConnected = defaultPhysicalWifiNetwork(),
        )
    }

    private fun defaultPhysicalWifiNetwork(): Boolean? {
        // During a handover/closing TUN, Android can briefly have no default.
        // That is unknown, not proof that a still-present Wi-Fi disappeared.
        val active = runCatching { connectivityManager.activeNetwork }.getOrNull() ?: return null
        val capabilities = runCatching { connectivityManager.getNetworkCapabilities(active) }.getOrNull()
            ?: return null
        if (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) return null
        return hasPhysicalWifiCapability(capabilities)
    }

    private fun hasPhysicalWifiNetwork(): Boolean {
        synchronized(wifiNetworkLock) {
            return physicalWifiNetworks.isNotEmpty()
        }
    }

    private fun hasPhysicalWifiCapability(capabilities: NetworkCapabilities): Boolean =
        capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
            capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) &&
            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)

    private fun sanitizeCaptchaMode(mode: String?): String {
        return when (mode?.lowercase()) {
            "auto" -> "auto"
            "rjs" -> "rjs"
            "wv" -> "wv"
            else -> "auto"
        }
    }

    private fun sanitizeVkAuthMode(mode: String?): String {
        return when (mode?.lowercase()) {
            CsqttConstants.VkAuth.MODE_CAPTCHA -> CsqttConstants.VkAuth.MODE_CAPTCHA
            // auto_js — только transient fallback, не persisted/intent значение.
            CsqttConstants.VkAuth.MODE_AUTO_JS,
            CsqttConstants.VkAuth.MODE_AUTO_API,
            -> CsqttConstants.VkAuth.MODE_AUTO_API
            else -> CsqttConstants.VkAuth.MODE_AUTO_API
        }
    }

    private fun acquireWakeLock() {
        val now = SystemClock.elapsedRealtime()
        if (wakeLock?.isHeld == true && now < wakeLockExpiresAtElapsedMs - WAKE_LOCK_RENEWAL_WINDOW_MS) return
        if (wakeLock?.isHeld == true) wakeLock?.release()
        val pm = getSystemService(POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(
            PowerManager.PARTIAL_WAKE_LOCK,
            "csqtt:tunnel_cpu"
        ).apply {
            setReferenceCounted(false)
            acquire(WAKE_LOCK_TIMEOUT_MS)
        }
        wakeLockExpiresAtElapsedMs = now + WAKE_LOCK_TIMEOUT_MS
    }

    @Suppress("DEPRECATION")
    private fun acquireWifiLock() {
        if (wifiLock?.isHeld == true) return
        val wm = applicationContext.getSystemService(WIFI_SERVICE) as WifiManager

        wifiLock = wm.createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "csqtt:wifi_perf").apply {
            setReferenceCounted(false)
            acquire()
        }
    }

    private fun releaseWakeLock() {
        if (wakeLock?.isHeld == true) {
            wakeLock?.release()
        }
        wakeLock = null
        wakeLockExpiresAtElapsedMs = 0L
    }

    private fun releaseWifiLock() {
        if (wifiLock?.isHeld == true) {
            wifiLock?.release()
        }
        wifiLock = null
    }

    private fun startStatsUpdater() {
        updateJob?.cancel()
        updateJob = serviceScope.launch(Dispatchers.Main) {
            var wasEverUp = TunnelManager.running.value || TunnelManager.processStartedAtMs > 0L
            val startedAt = SystemClock.elapsedRealtime()
            delay(1000)
            while (isActive) {
                val running = TunnelManager.running.value
                wasEverUp = wasEverUp || running || TunnelManager.processStartedAtMs > 0L
                if (running) {
                    acquireWakeLock()
                    acquireWifiLock()
                }
                if (
                    TunnelServicePolicy.shouldStop(
                        wasEverRunning = wasEverUp,
                        running = running,
                        elapsedMs = SystemClock.elapsedRealtime() - startedAt,
                        pausedForWifi = autoPausedForWifi,
                    )
                ) {
                    stopTunnel()
                    break
                }
                // Счётчики трафика в уведомлении читаются только при включённом экране: с выключенным
                // это публикация уведомления каждые несколько секунд впустую. Следующий такт после
                // включения экрана приведёт текст в актуальное состояние.
                if (TunnelNotificationPolicy.shouldRefreshTraffic(screenInteractive())) {
                    updateNotification(currentNotificationText())
                }
                delay(2000)
            }
        }
        startNotificationStateUpdates()
    }

    /**
     * Соединение меняет текст уведомления, но не приходит через `statistics`:
     * обновляем шторку сразу, не дожидаясь такта с включённым экраном.
     */
    private fun startNotificationStateUpdates() {
        notificationStateJob?.cancel()
        notificationStateJob = serviceScope.launch(Dispatchers.Main) {
            TunnelManager.connectionUiState.collect {
                updateNotification(currentNotificationText(), force = true)
            }
        }
    }

    private fun currentNotificationText(): String {
        return buildTunnelNotificationText()
    }

    private fun screenInteractive(): Boolean =
        runCatching { (getSystemService(POWER_SERVICE) as PowerManager).isInteractive }.getOrDefault(true)

    private fun buildTunnelNotificationText(): String {
        // Ожидание важнее счётчиков: запоздавшее событие STATS не должно
        // возвращать в шторку старые цифры, пока сеть ещё не вернулась.
        // Порядок пауз — как в панели: Wi-Fi перекрывает потерю сети.
        if (TunnelManager.autoPausedForWifi.value) return "Ожидание. Автопауза при Wi-Fi"
        TunnelManager.networkPauseReason.value?.let { reason ->
            return networkPauseStatusText(reason)
        }
        if (!TunnelManager.connected.value) {
            return if (TunnelManager.connectionStalled.value) "Нет соединения" else "Подключение..."
        }
        val statsText = TunnelManager.stats.value.trim()
        return when {
            statsText.isEmpty() -> "Туннель активен"
            statsText == "Ожидание данных..." -> "Туннель активен"
            else -> statsText
        }
    }

    private fun createNotificationChannel() {
        val channel = NotificationChannel(
            TUNNEL_NOTIFICATION_CHANNEL_ID,
            "reCSQTT Туннель",
            NotificationManager.IMPORTANCE_LOW
        ).apply {
            description = "Уведомление о работе туннеля"
            setShowBadge(false)

            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            setSound(null, null)
            enableVibration(false)
        }
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
    }

    private fun createNotification(text: String, actionName: String = "STOP", actionTitle: String = "Отключить"): Notification {
        val openIntent = PendingIntent.getActivity(
            this, 0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val stopIntent = PendingIntent.getService(
            this, if (actionName == "STOP") 1 else 2,
            Intent(this, TunnelService::class.java).apply { action = actionName },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        val restoreIntent = PendingIntent.getService(
            this, 3,
            Intent(this, TunnelService::class.java).apply { action = "RESTORE_NOTIFICATION" },
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        )

        return NotificationCompat.Builder(this, TUNNEL_NOTIFICATION_CHANNEL_ID)
            .setContentTitle("reCSQTT")
            .setContentText(text)
            .setSmallIcon(R.drawable.ic_stat_c)
            .setOngoing(true)
            .setLocalOnly(true)
            .setContentIntent(openIntent)
            .addAction(R.drawable.ic_stop, actionTitle, stopIntent)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)

            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)

            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .setOnlyAlertOnce(true) 
            .setSilent(true) 
            .setShowWhen(false)
            .setUsesChronometer(false)
            .setWhen(0L)
            .setPriority(NotificationCompat.PRIORITY_LOW)
            .setDeleteIntent(restoreIntent)
            .build()
            .also {
                it.flags = it.flags or Notification.FLAG_ONGOING_EVENT or Notification.FLAG_NO_CLEAR or Notification.FLAG_FOREGROUND_SERVICE
            }
    }

    private fun startPersistentForeground(notification: Notification) {
        notification.flags = notification.flags or Notification.FLAG_ONGOING_EVENT or Notification.FLAG_NO_CLEAR or Notification.FLAG_FOREGROUND_SERVICE
        if (Build.VERSION.SDK_INT >= 34) {
            startForeground(TUNNEL_NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(TUNNEL_NOTIFICATION_ID, notification)
        }
        foregroundStarted = true
    }

    private fun updateNotification(text: String, force: Boolean = false) {
        if (lastNotificationText == text && isNotificationVisible()) return
        val now = android.os.SystemClock.elapsedRealtime()
        if (!force &&
            lastNotificationText != null &&
            now - lastNotificationPostElapsedMs < NOTIFICATION_MIN_REBUILD_INTERVAL_MS
        ) {
            return
        }
        lastNotificationText = text
        lastNotificationPostElapsedMs = now
        val notification = createNotification(text)
        if (foregroundStarted) {
            getSystemService(NotificationManager::class.java).notify(TUNNEL_NOTIFICATION_ID, notification)
        } else {
            startPersistentForeground(notification)
        }
    }

    private fun isNotificationVisible(): Boolean {
        return runCatching {
            getSystemService(NotificationManager::class.java)
                .activeNotifications
                .any { it.id == TUNNEL_NOTIFICATION_ID }
        }.getOrDefault(false)
    }

    override fun onDestroy() {
        isStopping = true
        startJob?.cancel()
        startJob = null
        startGeneration++
        autoPauseSettingsJob?.cancel()
        autoPauseSettingsJob = null
        stopWifiAutoPauseWatch()
        updateJob?.cancel()
        updateJob = null
        notificationStateJob?.cancel()
        notificationStateJob = null
        networkSwapJob?.cancel()
        networkSwapJob = null
        networkLossJob?.cancel()
        networkLossJob = null
        vkRecoveryJob?.cancel()
        vkRecoveryJob = null
        synchronized(vkProbeLock) {
            vkProbeJobs.values.forEach(Job::cancel)
            vkProbeJobs.clear()
            physicalCandidates.clear()
        }
        releaseTunnelResources(finishVkCalls = false)
        if (foregroundStarted) {
            stopForeground(STOP_FOREGROUND_REMOVE)
            foregroundStarted = false
        }
        serviceJob.cancel()
        networkCallback?.let { callback ->
            runCatching { connectivityManager.unregisterNetworkCallback(callback) }
        }
        networkCallback = null
        airplaneModeReceiver?.let { receiver ->
            runCatching { unregisterReceiver(receiver) }
        }
        airplaneModeReceiver = null
        packageChangeReloadJob?.cancel()
        packageChangeReloadJob = null
        packageChangeReceiver?.let { receiver ->
            runCatching { unregisterReceiver(receiver) }
        }
        packageChangeReceiver = null
        physicalNetworks.clear()
        synchronized(wifiNetworkLock) {
            physicalWifiNetworks.clear()
        }
        TunnelManager.activeScope = TunnelManager.scope
        super.onDestroy()
    }

    override fun onBind(intent: Intent?): IBinder? = null
}
