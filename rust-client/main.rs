#![allow(linker_messages)]

mod auth;
mod captcha;
mod captcha_slider;
mod cpu_task;
pub mod direct_relay;
mod dispatcher;
mod dns;
#[path = "../shared/dtls.rs"]
pub mod dtls;
mod events;
mod logging;
mod namegen;
mod obfs;
mod packet;
mod peer_cache;
mod profiles;
mod protocol;
mod quic_sni;
mod repair;
mod session;
mod sni;
#[path = "../shared/spsc_ring.rs"]
mod spsc_ring;
mod srtp_mode;
mod stats;
mod stun_codec;
mod tun;
mod turn;
mod turn_core;
mod turn_endpoint;
mod turn_ip_pool;
mod turn_stream;
mod vk_join;
mod vk_js_calls;
#[path = "../shared/wire_protocol.rs"]
mod wire_protocol;
mod worker;
mod wrap;

use anyhow::{Context, Result, bail};
use auth::VkAuth;
use base64::{Engine, engine::general_purpose::STANDARD};
use captcha::CaptchaSolver;
use clap::Parser;
use dispatcher::{Dispatcher, Termination};
use events::Events;
use obfs::ObfsMode;
use packet::{PacketPool, packet_pool_size};
use peer_cache::{PeerCache, PeerCacheGuard};
use repair::RepairState;
use session::ShutdownCoordinator;
use srtp_mode::SrtpMode;
use stats::Stats;
use std::{
    collections::HashSet,
    io::BufRead,
    net::{IpAddr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio_util::sync::CancellationToken;
use turn_endpoint::TurnTransportMode;
use turn_ip_pool::{TurnIpPool, parse_custom_turn_ips};
use vk_join::MultiCallBroker;
use worker::{
    CREDENTIAL_FETCH_CONCURRENCY, GROUPS_PER_CREDENTIAL, GroupContext, PauseGate, RuntimeParams,
    WORKER_START_INTERVAL, WORKERS_PER_GROUP, WorkerStartPacer, parse_hashes, run_groups,
};
use wrap::derive_wrap_key;
use zeroize::Zeroize;

const EXIT_NORMAL: i32 = 0;
const EXIT_FATAL: i32 = 1;
const EXIT_TUN_LOST: i32 = 3;
const MAX_VK_HASHES: usize = 6;
pub const MAX_WORKERS: usize = 100;
const STREAMS_PER_RUNTIME_WORKER: usize = 8;
const STDIN_QUEUE_CAPACITY: usize = 64;
const MAX_STDIN_LINE_BYTES: usize = 64 * 1024;
type StdinLine = std::io::Result<String>;

#[derive(Parser)]
#[command(disable_help_flag = true)]
struct Arguments {
    #[arg(long, default_value = "")]
    turn: String,
    #[arg(long = "custom-turn-ips", default_value = "")]
    custom_turn_ips: String,
    #[arg(long, default_value = "")]
    port: String,
    #[arg(long, default_value = "127.0.0.1:9000")]
    listen: String,
    #[arg(long, default_value = "", allow_hyphen_values = true)]
    vk: String,
    #[arg(long, default_value = "auto_api")]
    vk_hash_mode: String,
    #[arg(long, default_value = "")]
    peer: String,
    #[arg(long = "dns-servers", default_value = "")]
    dns_servers: String,
    #[arg(long = "peer-cache", default_value = "")]
    peer_cache: String,
    #[arg(short = 'n', long, default_value_t = 18)]
    workers: usize,
    #[arg(long, default_value_t = 0)]
    runtime_threads: usize,
    #[arg(long, default_value = "auto_api")]
    vk_auth_mode: String,
    #[arg(long, default_value = "auto")]
    captcha_mode: String,
    #[arg(long, default_value = "chrome")]
    fingerprint: String,
    #[arg(long, default_value = "")]
    client_ids: String,
    #[arg(long, default_value = "unified")]
    obfs: String,
    #[arg(long, default_value = "udp")]
    turn_transport: String,
    #[arg(long, default_value = "auto")]
    srtp_mode: String,
    #[arg(long = "gen", default_value_t = 0)]
    generation: u64,
    #[arg(long, default_value = "")]
    salt: String,
    #[arg(long, default_value = "")]
    tun_uds: String,
    #[arg(long = "domain-routing", default_value_t = false)]
    domain_routing: bool,
    #[arg(long = "domain-whitelist", default_value_t = false)]
    domain_whitelist: bool,
    #[arg(long = "direct-domains", default_value = "")]
    direct_domains: String,
    #[arg(long = "domains-file")]
    domains_file: Vec<String>,
    #[arg(long = "ip-whitelist", default_value_t = false)]
    ip_whitelist: bool,
    #[arg(long = "direct-ips", default_value = "")]
    direct_ips: String,
    #[arg(long = "routing-ips-sha", default_value = "")]
    routing_ips_sha: String,
    #[arg(long = "routing-content-sha-file", default_value = "")]
    routing_content_sha_file: String,
    #[arg(long = "exact-workers", default_value_t = false)]
    exact_workers: bool,
}

fn main() {
    std::panic::set_hook(Box::new(|info| {
        let msg = format!("[PANIC] Rust client task failed: {info}\n");
        #[cfg(unix)]
        unsafe {
            let _ = libc::write(libc::STDERR_FILENO, msg.as_ptr().cast(), msg.len());
        }
        #[cfg(not(unix))]
        {
            use std::io::Write;
            let mut stderr = std::io::stderr().lock();
            let _ = stderr.write_all(msg.as_bytes());
            let _ = stderr.flush();
        }
    }));
    let arguments = Arguments::parse_from(normalized_arguments());
    let runtime = match build_runtime(runtime_worker_threads(
        arguments.workers,
        arguments.runtime_threads,
    )) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("[ФАТАЛ] {error:#}");
            std::process::exit(EXIT_FATAL);
        }
    };
    let exit_code = runtime.block_on(async {
        match tokio::spawn(run(arguments)).await {
            Ok(Ok(code)) => code,
            Ok(Err(error)) => {
                crate::log_error!("[ФАТАЛ] {error:#}");
                EXIT_FATAL
            }
            Err(error) => {
                crate::log_error!("[ФАТАЛ] паника верхнего уровня изолирована: {error}");
                EXIT_FATAL
            }
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(2));
    let _ = logging::shutdown(Duration::from_secs(1));
    std::process::exit(exit_code);
}

fn build_runtime(default_worker_threads: usize) -> Result<tokio::runtime::Runtime> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.worker_threads(default_worker_threads);
    builder
        .enable_all()
        .build()
        .context("создание Tokio runtime")
}

fn runtime_worker_threads(requested_workers: usize, configured_threads: usize) -> usize {
    let available = std::thread::available_parallelism()
        .map(|parallelism| parallelism.get())
        .unwrap_or(1);
    runtime_worker_threads_with_limit(requested_workers, configured_threads, available)
}

fn runtime_worker_threads_with_limit(
    requested_workers: usize,
    configured_threads: usize,
    available_threads: usize,
) -> usize {
    let available = available_threads.max(1);
    if configured_threads != 0 {
        return configured_threads.clamp(1, available);
    }
    normalize_worker_count(requested_workers)
        .div_ceil(STREAMS_PER_RUNTIME_WORKER)
        .clamp(1, available)
}

async fn run(arguments: Arguments) -> Result<i32> {
    validate_vk_auth_mode(&arguments.vk_auth_mode)?;
    validate_vk_hash_mode(&arguments.vk_hash_mode)?;
    validate_vk_mode_pair(&arguments.vk_hash_mode, &arguments.vk_auth_mode)?;
    let js_hash_mode = arguments.vk_hash_mode.eq_ignore_ascii_case("auto_js");
    let js_auth_mode = arguments.vk_auth_mode.eq_ignore_ascii_case("auto_js");
    let api_hash_mode = arguments.vk_hash_mode.eq_ignore_ascii_case("auto_api");
    if arguments.peer.is_empty() || (!js_hash_mode && !api_hash_mode && arguments.vk.is_empty()) {
        bail!("[КЛИЕНТ] Нужны -peer и хеши VK");
    }
    let password = std::env::var("CSQTT_PASSWORD").unwrap_or_default();
    if password.is_empty() {
        bail!("[КЛИЕНТ] Нужен пароль в переменной CSQTT_PASSWORD");
    }
    let mut stdin = spawn_stdin_reader();
    let events = Events::from_env();
    dns::global().update_link_servers(&arguments.dns_servers);
    let peer_cache = PeerCache::new(&arguments.peer_cache);
    let (peer, peer_from_cache, peer_cache_key) =
        resolve_peer(&arguments.peer, &peer_cache).await?;
    let peer_cache_guard = Arc::new(PeerCacheGuard::new(
        peer_cache,
        peer_from_cache,
        events.ready_flag(),
        peer_cache_key,
    ));
    let mode = ObfsMode::parse(&arguments.obfs)?;
    let turn_transport = TurnTransportMode::parse(&arguments.turn_transport)?;
    let srtp_mode = SrtpMode::parse(&arguments.srtp_mode)?;
    let wrap_key = derive_wrap_key(&password)?;
    let client_wrap_key = wrap_key;
    let session_profile = profiles::random_profile(&arguments.fingerprint);
    let mut js_calls = None;
    let mut js_credential_broker = None;
    let mut join_broker: Option<Arc<MultiCallBroker>> = None;
    let hash_source = if js_hash_mode {
        let bootstrap = read_vk_js_bootstrap(&mut stdin).await?;
        let started = vk_js_calls::start(bootstrap, js_auth_mode, &session_profile).await?;
        let hashes = started.hashes.join(",");
        js_calls = Some(started.active);
        js_credential_broker = Some(started.credential_broker);
        hashes
    } else if api_hash_mode {
        let bootstrap = read_vk_join_bootstrap(&mut stdin).await?;
        if arguments.generation > 0 && bootstrap.generation_id != arguments.generation {
            bail!("[КЛИЕНТ] VK join bootstrap generation не совпадает с -gen");
        }
        let cli_hashes = parse_hashes(&arguments.vk);
        if !bootstrap.matches_hashes(&cli_hashes) {
            bail!("[КЛИЕНТ] Хеши -vk не совпадают с VK join bootstrap");
        }
        let hashes = bootstrap.hashes().collect::<Vec<_>>().join(",");
        join_broker = Some(Arc::new(MultiCallBroker::new(bootstrap, &session_profile)?));
        hashes
    } else {
        arguments.vk.clone()
    };
    let hashes: Vec<_> = parse_hashes(&hash_source)
        .into_iter()
        .take(MAX_VK_HASHES)
        .collect();
    if hashes.is_empty() {
        bail!("[КЛИЕНТ] Нет хешей VK");
    }
    let workers = if arguments.exact_workers {
        arguments.workers.clamp(3, MAX_WORKERS)
    } else {
        normalize_worker_count(arguments.workers)
    };
    let groups = workers.div_ceil(WORKERS_PER_GROUP);
    let cancel = CancellationToken::new();
    let captcha = CaptchaSolver::new(&arguments.captcha_mode, cancel.clone());
    let client_ids: Vec<_> = arguments
        .client_ids
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .collect();
    let auth = Arc::new(VkAuth::new(
        &arguments.vk_auth_mode,
        session_profile,
        &client_ids,
        captcha.clone(),
        js_credential_broker,
        join_broker,
    ));
    let stats = Arc::new(Stats::default());
    let paused = Arc::new(PauseGate::new());
    let finish_js_calls = Arc::new(AtomicBool::new(false));
    let parent_task = start_parent_monitor(cancel.clone());
    events.process(std::process::id());
    let pool = PacketPool::new(packet_pool_size(MAX_WORKERS));
    let tun_uds = (!arguments.tun_uds.is_empty()).then_some(arguments.tun_uds.clone());
    let mut direct_domains = crate::sni::parse_direct_domains(&arguments.direct_domains);
    for file_path in &arguments.domains_file {
        if let Ok(content) = std::fs::read_to_string(file_path) {
            let file_domains = crate::sni::parse_direct_domains(&content);
            for domain in file_domains {
                if !direct_domains.contains(&domain) {
                    direct_domains.push(domain);
                }
            }
        }
    }
    direct_domains.truncate(1024);
    let domain_routing = dispatcher::DomainRoutingConfig {
        enabled: arguments.domain_routing,
        direct_domains: Arc::new(direct_domains),
        is_whitelist: arguments.domain_whitelist,
        ip_is_whitelist: arguments.ip_whitelist,
        ip_rules: Arc::new(sni::IpRuleSet::parse(&arguments.direct_ips)),
        template_ip_rules: Arc::new(sni::IpRuleSet::default()),
    };
    let routing_ips_sha = protocol::parse_routing_ips_sha(&arguments.routing_ips_sha);
    if routing_ips_sha.is_none() && !arguments.routing_ips_sha.trim().is_empty() {
        crate::log_error!("[КЛИЕНТ] -routing-ips-sha проигнорирован: ожидается 64 hex");
    }
    let routing_ips_sha: Option<Arc<str>> = routing_ips_sha.map(Arc::from);
    let routing_content_sha_file = (!arguments.routing_content_sha_file.trim().is_empty())
        .then(|| std::path::PathBuf::from(arguments.routing_content_sha_file.trim()));
    let dispatcher_result = Dispatcher::start_with_domain_routing(
        &arguments.listen,
        tun_uds,
        pool.clone(),
        stats.clone(),
        cancel.clone(),
        domain_routing,
        workers,
    )
    .await;
    let (dispatcher, local_port) = match dispatcher_result {
        Ok(value) => value,
        Err(error) => {
            if let Some(active) = js_calls.take() {
                active.leave_creator().await;
            }
            return Err(error);
        }
    };
    let control_task = start_control_input(
        cancel.clone(),
        paused.clone(),
        captcha,
        events.clone(),
        finish_js_calls.clone(),
        dispatcher.clone(),
        stdin,
    );
    let local_port: Arc<str> = Arc::from(local_port);
    let raw_turn_ips = if !arguments.custom_turn_ips.is_empty() {
        &arguments.custom_turn_ips
    } else {
        &arguments.turn
    };
    let turn_ip_pool = Arc::new(TurnIpPool::new(
        parse_custom_turn_ips(raw_turn_ips),
        MAX_WORKERS,
    ));
    let initial_workers = workers;
    let scale_notify = Arc::new(tokio::sync::Notify::new());
    let params_workers = Arc::new(AtomicUsize::new(initial_workers));
    let params = Arc::new(RuntimeParams {
        peer,
        turn_host: (!arguments.turn.is_empty()).then(|| Arc::from(arguments.turn.as_str())),
        turn_port: (!arguments.port.is_empty()).then(|| Arc::from(arguments.port.as_str())),
        turn_ip_pool,
        turn_transport,
        srtp_mode,
        hashes: hashes.into(),
        wrap_key,
        client_wrap_key,
        mode,
        generation: arguments.generation,
        salt: Arc::from(arguments.salt.as_str()),
        local_port: local_port.clone(),
        password: Arc::from(password.as_str()),
        workers: params_workers,
        configured_workers: workers,
        routing_ips_sha: routing_ips_sha.clone(),
        routing_content_sha_file: routing_content_sha_file.clone(),
    });
    print_configuration(
        &arguments,
        auth.client_ids(),
        workers,
        groups,
        &params,
        &local_port,
    );
    let repair = RepairState::new(MAX_WORKERS);
    let stats_task = tokio::spawn(stats.clone().run(events.clone(), cancel.clone()));
    let (config_tx, mut config_rx) = tokio::sync::mpsc::channel::<String>(32);
    let config_events = events.clone();
    let config_task = tokio::spawn(async move {
        let mut last_config = None;
        while let Some(config) = config_rx.recv().await {
            if last_config.as_deref() == Some(config.as_str()) {
                continue;
            }
            if let Some(value) = config.strip_prefix("TUNCONF:") {
                let mut fields = value.splitn(3, ':');
                let ip = fields.next().unwrap_or_default();
                let dns = fields.next().unwrap_or_default();
                crate::log_error!("[КЛИЕНТ] Tunnel IP: {ip}/32 | DNS: {dns}");
            }
            config_events.config(&config);
            last_config = Some(config);
        }
    });
    let (ready_credential_tx, ready_credential_rx) =
        if should_leave_js_creator(js_hash_mode, js_auth_mode) {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
    let context = Arc::new(GroupContext {
        params,
        auth,
        dispatcher: dispatcher.clone(),
        pool,
        stats,
        events: events.clone(),
        paused,
        config_tx,
        start_pacer: Arc::new(WorkerStartPacer::new(WORKER_START_INTERVAL)),
        credential_pacer: Arc::new(tokio::sync::Semaphore::new(CREDENTIAL_FETCH_CONCURRENCY)),
        ready_credential_tx,
        config_sent: Arc::new(AtomicBool::new(false)),
        config_in_flight: Arc::new(AtomicBool::new(false)),
        server_stream_repair: Arc::new(AtomicBool::new(false)),
        repair,
        shutdown: Arc::new(ShutdownCoordinator::new()),
        cancel: cancel.clone(),
        scale_notify,
    });
    let required_ready_bots = required_js_ready_bots(groups);
    if js_auth_mode {
        crate::log_error!("[VK JS] Создатель удерживает звонок");
    }
    let creator_leave_task = match (js_calls.as_ref(), ready_credential_rx) {
        (Some(active), Some(receiver)) => Some(tokio::spawn(leave_js_creator_after_ready_workers(
            active.clone(),
            receiver,
            required_ready_bots,
            cancel.clone(),
        ))),
        _ => None,
    };
    let shutdown_events = events.clone();
    let tun_lost_events = events.clone();
    let tun_io_lost = dispatcher.tun_io_lost.clone();
    tokio::spawn(async move {
        loop {
            tun_io_lost.notified().await;
            tun_lost_events.tun_lost();
        }
    });
    let groups_future = run_groups(context);
    tokio::pin!(groups_future);
    let groups_completed = tokio::select! {
        _ = &mut groups_future => true,
        _ = tokio::signal::ctrl_c() => {
            crate::log_error!("[КЛИЕНТ] Получен сигнал завершения");
            cancel.cancel();
            false
        }
        _ = cancel.cancelled() => false,
    };
    cancel.cancel();
    if !groups_completed {
        groups_future.await;
    }
    dispatcher.shutdown().await;
    stats_task.abort();
    config_task.abort();
    control_task.abort();
    parent_task.abort();
    let _ = stats_task.await;
    let _ = config_task.await;
    let _ = control_task.await;
    let _ = parent_task.await;
    if let Some(mut task) = creator_leave_task
        && tokio::time::timeout(Duration::from_secs(9), &mut task)
            .await
            .is_err()
    {
        task.abort();
        let _ = task.await;
    }
    if let Some(active) = js_calls.take() {
        if finish_js_calls.load(Ordering::Acquire) {
            active.finish().await;
        } else {
            active.leave_creator().await;
        }
    }
    let termination = dispatcher.termination();
    // Пир из кэша без первого READY — адрес устарел, файл удаляется.
    peer_cache_guard.finish();
    shutdown_events.stopped();
    crate::log_error!("[КЛИЕНТ] Все воркеры завершены");
    match termination {
        None => Ok(EXIT_NORMAL),
        Some(Termination::TunLost) => Ok(EXIT_TUN_LOST),
        Some(Termination::Fatal) => bail!("аварийное завершение TUN или UDP задачи"),
    }
}

async fn leave_js_creator_after_ready_workers(
    active: vk_js_calls::ActiveCalls,
    receiver: tokio::sync::mpsc::UnboundedReceiver<usize>,
    required_ready_bots: usize,
    cancel: CancellationToken,
) {
    let all_ready = wait_for_js_credential_readiness(receiver, required_ready_bots, cancel).await;
    if all_ready {
        crate::log_error!("[VK JS] TURN-боты готовы, создатель выходит из звонка");
    }
    let _ = tokio::time::timeout(Duration::from_secs(8), active.leave_creator()).await;
}

async fn wait_for_js_credential_readiness(
    mut receiver: tokio::sync::mpsc::UnboundedReceiver<usize>,
    expected_credentials: usize,
    cancel: CancellationToken,
) -> bool {
    let mut ready = HashSet::with_capacity(expected_credentials);
    while ready.len() < expected_credentials {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            credential = receiver.recv() => match credential {
                Some(credential) => {
                    ready.insert(credential);
                }
                None => break,
            },
        }
    }
    ready.len() == expected_credentials
}

fn required_js_ready_bots(groups: usize) -> usize {
    groups.div_ceil(GROUPS_PER_CREDENTIAL).clamp(1, 2)
}

fn normalize_worker_count(requested: usize) -> usize {
    if requested <= 5 {
        return 5;
    }
    requested.clamp(WORKERS_PER_GROUP, MAX_WORKERS) / WORKERS_PER_GROUP * WORKERS_PER_GROUP
}

fn should_leave_js_creator(js_hash_mode: bool, js_auth_mode: bool) -> bool {
    js_hash_mode && js_auth_mode
}

/// Режимы VK Auth, которые клиент действительно умеет обслуживать.
const VK_AUTH_MODES: [&str; 4] = ["vkcalls", "legacy", "auto_js", "auto_api"];

/// Неизвестный режим — ошибка запуска, а не тихое переключение на `vkcalls`:
/// иначе опечатка в конфиге даёт другой путь авторизации молча.
fn validate_vk_auth_mode(mode: &str) -> Result<()> {
    if VK_AUTH_MODES
        .iter()
        .any(|supported| mode.eq_ignore_ascii_case(supported))
    {
        return Ok(());
    }
    bail!(
        "[КЛИЕНТ] Неизвестный режим VK Auth: {mode} (допустимо: vkcalls, legacy, auto_js, auto_api)"
    )
}

/// Режимы хешей, которые клиент действительно умеет обслуживать.
const VK_HASH_MODES: [&str; 2] = ["auto_api", "auto_js"];

/// Опечатка в `-vk-hash-mode` не должна молча включать не-JS путь.
fn validate_vk_hash_mode(mode: &str) -> Result<()> {
    if VK_HASH_MODES
        .iter()
        .any(|supported| mode.eq_ignore_ascii_case(supported))
    {
        return Ok(());
    }
    bail!("[КЛИЕНТ] Неизвестный режим VK хешей: {mode} (допустимо: auto_api, auto_js)")
}

/// `auto_api` — единый путь: хеши из bootstrap и TURN через брокер.
///
/// Пара «JS-хеши + не-JS Auth» и наоборот не имеет источника хешей/кредов,
/// поэтому отвергается на старте, а не падает позже в воркере.
fn validate_vk_mode_pair(hash_mode: &str, auth_mode: &str) -> Result<()> {
    let hash = hash_mode.to_ascii_lowercase();
    let auth = auth_mode.to_ascii_lowercase();
    if hash == "auto_api" && auth != "auto_api" {
        bail!("[КЛИЕНТ] Режим VK хешей auto_api требует VK Auth auto_api");
    }
    if auth == "auto_api" && hash != "auto_api" {
        bail!("[КЛИЕНТ] Режим VK Auth auto_api требует режим хешей auto_api");
    }
    if auth == "auto_js" && hash != "auto_js" {
        bail!("[КЛИЕНТ] Режим VK Auth auto_js требует режим хешей auto_js");
    }
    Ok(())
}

fn normalized_arguments() -> Vec<String> {
    std::env::args().map(normalize_cli_argument).collect()
}

fn normalize_cli_argument(argument: String) -> String {
    const LONG_FLAGS: &[&str] = &[
        "turn",
        "custom-turn-ips",
        "port",
        "listen",
        "vk",
        "vk-hash-mode",
        "peer",
        "dns-servers",
        "peer-cache",
        "client-ids",
        "vk-auth-mode",
        "captcha-mode",
        "fingerprint",
        "obfs",
        "turn-transport",
        "srtp-mode",
        "gen",
        "salt",
        "tun-uds",
        "domain-routing",
        "domain-whitelist",
        "direct-domains",
        "domains-file",
        "ip-whitelist",
        "direct-ips",
        "routing-ips-sha",
        "routing-content-sha-file",
        "runtime-threads",
        "workers",
        "exact-workers",
    ];
    let Some(rest) = argument.strip_prefix('-') else {
        return argument;
    };
    let name = rest.split_once('=').map_or(rest, |(name, _)| name);
    if !rest.starts_with('-') && LONG_FLAGS.contains(&name) {
        format!("-{argument}")
    } else {
        argument
    }
}

fn normalize_stdin_line(mut bytes: Vec<u8>) -> String {
    while bytes.last() == Some(&b'\n') || bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn spawn_stdin_reader() -> tokio::sync::mpsc::Receiver<StdinLine> {
    let (sender, receiver) = tokio::sync::mpsc::channel(STDIN_QUEUE_CAPACITY);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut reader = stdin.lock();
        let mut line = Vec::new();
        loop {
            let available = match reader.fill_buf() {
                Ok(available) => available,
                Err(error) => {
                    let _ = sender.blocking_send(Err(error));
                    break;
                }
            };
            if available.is_empty() {
                if !line.is_empty() {
                    let _ = sender.blocking_send(Ok(normalize_stdin_line(line)));
                }
                break;
            }
            let mut chunk_end = available.len();
            let mut complete = false;
            if let Some(position) = available.iter().position(|&b| b == b'\n') {
                chunk_end = position;
                complete = true;
            }
            line.extend_from_slice(&available[..chunk_end]);
            let consumed = if complete {
                chunk_end + 1
            } else {
                available.len()
            };
            reader.consume(consumed);

            if line.len() > MAX_STDIN_LINE_BYTES {
                let _ = sender.blocking_send(Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "stdin line too large",
                )));
                break;
            }
            if complete
                && sender
                    .blocking_send(Ok(normalize_stdin_line(std::mem::take(&mut line))))
                    .is_err()
            {
                break;
            }
        }
    });
    receiver
}

async fn read_vk_js_bootstrap(
    stdin: &mut tokio::sync::mpsc::Receiver<StdinLine>,
) -> Result<vk_js_calls::Bootstrap> {
    let mut line = tokio::time::timeout(Duration::from_secs(15), stdin.recv())
        .await
        .context("тайм-аут передачи данных Auto JS")?
        .context("канал stdin закрыт до передачи данных Auto JS")?
        .context("чтение данных Auto JS")?;
    let encoded = line
        .trim()
        .strip_prefix("VK_JS_BOOTSTRAP:")
        .context("неверный формат данных Auto JS")?;
    if encoded.len() > 32 * 1024 {
        bail!("слишком большие данные Auto JS");
    }
    let mut decoded = STANDARD
        .decode(encoded)
        .context("повреждены данные Auto JS")?;
    let bootstrap: vk_js_calls::Bootstrap =
        serde_json::from_slice(&decoded).context("некорректные данные Auto JS")?;
    decoded.zeroize();
    line.zeroize();
    Ok(bootstrap)
}

/// Первая строка stdin для `auto_api`: access token и список звонков.
///
/// Повторные `VK_JOIN_BOOTSTRAP` после первой строки не применяются — канал
/// дальше принадлежит управлению, а подмена набора звонков на лету не
/// предусмотрена.
async fn read_vk_join_bootstrap(
    stdin: &mut tokio::sync::mpsc::Receiver<StdinLine>,
) -> Result<vk_join::JoinBootstrap> {
    let mut line = tokio::time::timeout(Duration::from_secs(15), stdin.recv())
        .await
        .context("тайм-аут передачи VK join bootstrap")?
        .context("канал stdin закрыт до передачи VK join bootstrap")?
        .context("чтение VK join bootstrap")?;
    let encoded = line
        .trim()
        .strip_prefix("VK_JOIN_BOOTSTRAP:")
        .context("неверный формат VK join bootstrap")?;
    if encoded.len() > 32 * 1024 {
        bail!("слишком большой VK join bootstrap");
    }
    let mut decoded = STANDARD
        .decode(encoded)
        .context("повреждён VK join bootstrap")?;
    let bootstrap = vk_join::JoinBootstrap::parse(&decoded);
    decoded.zeroize();
    line.zeroize();
    bootstrap
}

/// Резолв `--peer`: один проход ладдера (повтор после полной тишины уже внутри
/// `dns`), кэш последнего IP — только после отказа DNS.
async fn resolve_peer(
    peer: &str,
    cache: &PeerCache,
) -> Result<(SocketAddr, bool, Option<(String, IpAddr)>)> {
    resolve_peer_with(
        peer,
        |host| async move { dns::global().lookup_a(&host).await },
        cache,
    )
    .await
}

/// Тестируемая часть `resolve_peer`: lookup инжектируется, кэш — снаружи.
///
/// Возвращает адрес, признак «взят из кэша» и ключ для записи в кэш после
/// первого READY. Литеральный адрес ключа не даёт; успешный DNS и попадание
/// в кэш дают `(host, ip)`. До READY файл не пишется, поэтому SIGKILL не
/// оставляет непроверенный IP.
async fn resolve_peer_with<F, Fut>(
    peer: &str,
    lookup: F,
    cache: &PeerCache,
) -> Result<(SocketAddr, bool, Option<(String, IpAddr)>)>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<IpAddr>>>,
{
    let peer = peer.trim();
    if let Ok(address) = peer.parse::<SocketAddr>() {
        return Ok((address, false, None));
    }
    let (host, port) = dns::split_host_port(peer).context("ошибка разбора пира")?;
    match lookup(host.clone()).await {
        Ok(addresses) => {
            let ip = addresses
                .into_iter()
                .next()
                .context("пустой DNS-ответ для пира")?;
            Ok((SocketAddr::new(ip, port), false, Some((host, ip))))
        }
        Err(error) => match cache.read(&host) {
            Some(ip) => {
                crate::log_error!("[DNS] Использован последний IP пира {ip} для {host}");
                Ok((SocketAddr::new(ip, port), true, Some((host, ip))))
            }
            None => Err(error.context("ошибка разбора пира")),
        },
    }
}

fn start_control_input(
    cancel: CancellationToken,
    paused: Arc<PauseGate>,
    captcha: Arc<CaptchaSolver>,
    events: Events,
    finish_js_calls: Arc<AtomicBool>,
    dispatcher: Arc<Dispatcher>,
    mut stdin: tokio::sync::mpsc::Receiver<StdinLine>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let control_required = events.enabled();
        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => return,
                next = stdin.recv() => next,
            };
            let line = match next {
                Some(Ok(line)) => line,
                Some(Err(error)) => {
                    crate::log_error!("[КЛИЕНТ] Ошибка канала управления: {error}");
                    if control_required {
                        cancel.cancel();
                    }
                    return;
                }
                None => {
                    if control_required {
                        crate::log_error!("[КЛИЕНТ] Канал управления закрыт");
                        cancel.cancel();
                    }
                    return;
                }
            };
            let line = line.trim();
            if !line.contains("error:tunnel stopped") && line != "FINISH_VK_CALLS" {
                crate::log_error!("[STDIN] {}", loggable_stdin_line(line));
            }
            match line {
                "PAUSE" => paused.set_paused(true),
                "RESUME" => paused.set_paused(false),
                "FINISH_VK_CALLS" => finish_js_calls.store(true, Ordering::Release),
                "STOP" => {
                    crate::log_error!("[КЛИЕНТ] Получена команда STOP");
                    cancel.cancel();
                    return;
                }
                _ => {
                    if let Some(result) = line.strip_prefix("CAPTCHA_RESULT|") {
                        if captcha.submit_result(result.to_owned()) {
                            crate::log_error!("[КАПЧА] Результат от Kotlin записан в канал");
                        } else {
                            crate::log_error!(
                                "[КАПЧА] Канал результата уже заполнен, устаревший ответ отклонён"
                            );
                        }
                    } else if let Some(payload) = line.strip_prefix("UPDATE_DOMAINS|") {
                        dispatcher.update_domain_routing(payload);
                    } else if let Some(payload) = line.strip_prefix("UPDATE_DNS|") {
                        // Список для лога берём из того же парсера, что применяет
                        // резолвер; неверные адреса просто отбрасываются.
                        let (link, _) = dns::parse_link_servers(payload);
                        let (accepted, dropped) = dns::global().update_link_servers(payload);
                        let link = link
                            .iter()
                            .map(|server| server.ip().to_string())
                            .collect::<Vec<_>>()
                            .join(",");
                        crate::log_error!(
                            "[DNS] UPDATE_DNS: принято {accepted}, отброшено {dropped}, link=[{link}]"
                        );
                    } else if let Some(payload) = line.strip_prefix("UPDATE_IPS|") {
                        let (sha, blob) = payload.split_once('|').unwrap_or((payload, ""));
                        if let Err(error) = dispatcher
                            .update_template_ip_rules(sha, (!blob.is_empty()).then_some(blob))
                        {
                            crate::log_error!("[КЛИЕНТ] Ошибка UPDATE_IPS: {error}");
                            if control_required {
                                cancel.cancel();
                            }
                        }
                    }
                }
            }
        }
    })
}

fn loggable_stdin_line(line: &str) -> &str {
    if line.starts_with("CAPTCHA_RESULT|") {
        "CAPTCHA_RESULT|<скрыто>"
    } else if line.starts_with("VK_JS_BOOTSTRAP:") {
        "VK_JS_BOOTSTRAP:<скрыто>"
    } else if line.starts_with("VK_JOIN_BOOTSTRAP:") {
        "VK_JOIN_BOOTSTRAP:<скрыто>"
    } else if line.starts_with("UPDATE_IPS|") {
        "UPDATE_IPS|<скрыто>"
    } else if line.starts_with("UPDATE_DOMAINS|") {
        "UPDATE_DOMAINS|<скрыто>"
    } else {
        line
    }
}

fn start_parent_monitor(cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let parent = unsafe { libc::getppid() };
            if parent <= 1 {
                // Родителя нет с самого старта: процесс осиротел до запуска.
                std::process::exit(EXIT_FATAL);
            }
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {}
                }
                if unsafe { libc::getppid() } != parent {
                    // Приложение исчезло (force-stop, крах). Мягкая отмена может
                    // тянуться минутами на refresh аллокаций, а локальный порт и
                    // UDS нужны следующему запуску: даём полсекунды на логи и
                    // выходим, не дожидаясь очистки.
                    crate::log_error!("[КЛИЕНТ] родитель исчез, завершаюсь");
                    cancel.cancel();
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    std::process::exit(EXIT_FATAL);
                }
            }
        }
        #[cfg(not(unix))]
        cancel.cancelled().await;
    })
}

fn print_configuration(
    arguments: &Arguments,
    client_ids: String,
    workers: usize,
    groups: usize,
    params: &RuntimeParams,
    local_port: &str,
) {
    let hashes = params.hashes.len();
    let turn_transport = params.turn_transport;
    let srtp_mode = params.srtp_mode;
    let captcha = match arguments.captcha_mode.as_str() {
        "wv" => "WBV selected in Android",
        "rjs" => "RJS Rust v2 with WBV Auto fallback",
        _ => "AUTO: Rust v2 x2 -> WBV Auto x2 -> Rust v2 x1 -> Manual WBV",
    };
    crate::log_error!("[КЛИЕНТ] ═══════════════════════════════════════");
    crate::log_error!("[КЛИЕНТ] VK Creds: Client IDs: {client_ids}");
    crate::log_error!("[КЛИЕНТ] VK Auth: {}", arguments.vk_auth_mode);
    crate::log_error!("[КЛИЕНТ] TLS: {} fingerprint", arguments.fingerprint);
    crate::log_error!("[КЛИЕНТ] Воркеров: {workers} (групп: {groups}, по {WORKERS_PER_GROUP})");
    crate::log_error!("[КЛИЕНТ] Хешей: {hashes}");
    crate::log_error!(
        "[КЛИЕНТ] Слушаю: {} (порт {local_port}) | Пир: {}",
        arguments.listen,
        arguments.peer
    );
    crate::log_error!(
        "[КЛИЕНТ] TURN: {} | SRTP: {} | DTLS: 1.2 (ECDSA P-256) | WRAP: ON | obfs={}",
        turn_transport.as_str(),
        srtp_mode.as_str(),
        arguments.obfs,
    );
    crate::log_error!("[WRAP] WRAP Ключ вычислен ✓");
    crate::log_error!("[КЛИЕНТ] Captcha: {captcha}");
    let (link_servers, _) = dns::parse_link_servers(&arguments.dns_servers);
    let link = if link_servers.is_empty() {
        "пусто".to_owned()
    } else {
        link_servers
            .iter()
            .map(|server| server.ip().to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let peer_cache = if arguments.peer_cache.trim().is_empty() {
        "выкл".to_owned()
    } else {
        arguments.peer_cache.trim().to_owned()
    };
    crate::log_error!(
        "[КЛИЕНТ] Bootstrap DNS: link=[{link}] | static=Яндекс,НСДИ | system=on | peer-cache={peer_cache}"
    );
    if arguments.domain_routing {
        crate::log_error!(
            "[КЛИЕНТ] Доменная маршрутизация: ВКЛ (кастомных доменов: {})",
            arguments
                .direct_domains
                .split(',')
                .filter(|s| !s.trim().is_empty())
                .count()
        );
    }
    crate::log_error!("[КЛИЕНТ] ═══════════════════════════════════════");
}

#[cfg(test)]
mod worker_count_tests {
    use super::*;

    #[test]
    fn every_supported_total_maps_to_complete_allocation_groups() {
        for groups in 1..=MAX_WORKERS / WORKERS_PER_GROUP {
            let workers = groups * WORKERS_PER_GROUP;
            assert_eq!(normalize_worker_count(workers), workers);
            assert_eq!(workers / WORKERS_PER_GROUP, groups);
        }
        assert_eq!(normalize_worker_count(MAX_WORKERS), 100);
    }

    #[test]
    fn invalid_totals_never_create_partial_or_excess_group() {
        for requested in 0..=1_000 {
            let workers = normalize_worker_count(requested);
            if requested <= 5 {
                assert_eq!(workers, 5);
            } else {
                assert!((WORKERS_PER_GROUP..=MAX_WORKERS).contains(&workers));
                assert_eq!(workers % WORKERS_PER_GROUP, 0);
            }
        }
    }

    #[test]
    fn runtime_thread_budget_follows_stream_budget_and_cpu_limit() {
        assert_eq!(runtime_worker_threads_with_limit(5, 0, 16), 1);
        assert_eq!(runtime_worker_threads_with_limit(10, 0, 16), 2);
        assert_eq!(runtime_worker_threads_with_limit(15, 0, 16), 2);
        assert_eq!(runtime_worker_threads_with_limit(20, 0, 16), 3);
        assert_eq!(runtime_worker_threads_with_limit(30, 0, 16), 4);
        assert_eq!(runtime_worker_threads_with_limit(50, 0, 16), 7);
        assert_eq!(runtime_worker_threads_with_limit(100, 0, 16), 13);
        assert_eq!(runtime_worker_threads_with_limit(100, 3, 16), 3);
        assert_eq!(runtime_worker_threads_with_limit(100, 32, 16), 16);
    }

    #[test]
    fn native_worker_normalization_is_bounded_and_group_aligned() {
        assert_eq!(normalize_worker_count(usize::MAX), MAX_WORKERS);
        assert_eq!(normalize_worker_count(usize::MAX - 1), MAX_WORKERS);
        assert_eq!(normalize_worker_count(48), 40);
        assert_eq!(normalize_worker_count(5), 5);
        assert_eq!(normalize_worker_count(4), 5);
        assert_eq!(
            MAX_WORKERS.div_ceil(worker::WORKERS_PER_CREDENTIAL),
            10,
            "100 воркеров — это 10 групп, у каждой свой credential"
        );
        assert!(
            MAX_WORKERS.div_ceil(worker::WORKERS_PER_CREDENTIAL)
                <= vk_js_calls::MAX_ACCOUNT_CREDENTIALS
        );
    }

    #[test]
    fn vk_auth_mode_is_validated_explicitly() {
        for mode in [
            "vkcalls", "legacy", "auto_js", "auto_api", "VKCALLS", "Auto_Js", "AUTO_API",
        ] {
            assert!(
                validate_vk_auth_mode(mode).is_ok(),
                "{mode} должен приниматься"
            );
        }
        for mode in ["", "manual", "auto", "vkcalls ", "vkcalls!"] {
            assert!(
                validate_vk_auth_mode(mode).is_err(),
                "{mode} должен отвергаться"
            );
        }
    }

    #[test]
    fn auto_api_requires_the_matching_auth_mode() {
        assert!(validate_vk_mode_pair("auto_api", "auto_api").is_ok());
        assert!(validate_vk_mode_pair("AUTO_API", "Auto_Api").is_ok());
        assert!(validate_vk_mode_pair("auto_api", "vkcalls").is_err());
        assert!(validate_vk_mode_pair("auto_api", "auto_js").is_err());
        assert!(validate_vk_mode_pair("auto_js", "auto_api").is_err());
        assert!(validate_vk_mode_pair("vkcalls", "auto_api").is_err());
        assert!(validate_vk_mode_pair("auto_js", "auto_js").is_ok());
        assert!(validate_vk_mode_pair("auto_api", "legacy").is_err());
    }

    #[test]
    fn vk_hash_mode_defaults_to_auto_api() {
        let arguments = Arguments::try_parse_from(["csqtt-client"]).unwrap();
        assert_eq!(arguments.vk_hash_mode, "auto_api");
        assert_eq!(arguments.vk_auth_mode, "auto_api");
    }

    #[test]
    fn vk_hash_mode_is_validated_explicitly() {
        for mode in ["auto_api", "auto_js", "AUTO_JS"] {
            assert!(
                validate_vk_hash_mode(mode).is_ok(),
                "{mode} должен приниматься"
            );
        }
        for mode in ["", "manual", "auto", "auto-js"] {
            assert!(
                validate_vk_hash_mode(mode).is_err(),
                "{mode} должен отвергаться"
            );
        }
    }

    #[test]
    fn auto_js_leaves_creator_only_when_both_modes_are_active() {
        assert!(!should_leave_js_creator(true, false));
        assert!(should_leave_js_creator(true, true));
        assert!(!should_leave_js_creator(false, false));
        assert!(!should_leave_js_creator(false, true));
    }

    #[test]
    fn auto_js_waits_for_at_most_two_independent_turn_bots() {
        assert_eq!(required_js_ready_bots(1), 1);
        assert_eq!(required_js_ready_bots(GROUPS_PER_CREDENTIAL), 1);
        assert_eq!(required_js_ready_bots(GROUPS_PER_CREDENTIAL + 1), 2);
        assert_eq!(required_js_ready_bots(MAX_WORKERS / WORKERS_PER_GROUP), 2);
        assert_eq!(required_js_ready_bots(13), 2);
    }

    #[test]
    fn vk_hash_may_start_with_a_hyphen() {
        let arguments = Arguments::try_parse_from([
            "csqtt-client",
            "--vk",
            "-Wabc",
            "--peer",
            "127.0.0.1:9000",
        ])
        .unwrap();
        assert_eq!(arguments.vk, "-Wabc");
    }

    #[test]
    fn android_single_dash_flags_do_not_rewrite_hyphenated_hash_values() {
        assert_eq!(normalize_cli_argument("-vk".to_owned()), "--vk");
        assert_eq!(
            normalize_cli_argument("-client-ids".to_owned()),
            "--client-ids"
        );
        assert_eq!(
            normalize_cli_argument("-routing-content-sha-file".to_owned()),
            "--routing-content-sha-file"
        );
        assert_eq!(normalize_cli_argument("-Wabc".to_owned()), "-Wabc");
    }

    #[test]
    fn removed_identity_flags_are_not_normalized_or_accepted() {
        assert_eq!(
            normalize_cli_argument("-client-id".to_owned()),
            "-client-id"
        );
        assert_eq!(
            normalize_cli_argument("-device-id".to_owned()),
            "-device-id"
        );
        assert_eq!(normalize_cli_argument("-password".to_owned()), "-password");
        assert!(
            Arguments::try_parse_from([
                "csqtt-client",
                "--peer",
                "127.0.0.1:9000",
                "--password",
                "secret",
            ])
            .is_err()
        );
    }

    #[test]
    fn hyphenated_hash_values_parse_without_redistribution_flag() {
        let arguments = Arguments::try_parse_from([
            "csqtt-client",
            "--vk",
            "-Wabc,-Wdef",
            "--peer",
            "127.0.0.1:9000",
        ])
        .unwrap();
        assert_eq!(arguments.vk, "-Wabc,-Wdef");
    }

    #[tokio::test]
    async fn js_creator_waits_for_every_distinct_ready_credential() {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        sender.send(1).unwrap();
        sender.send(1).unwrap();
        sender.send(2).unwrap();
        assert!(wait_for_js_credential_readiness(receiver, 2, CancellationToken::new()).await);
    }

    #[tokio::test]
    async fn js_creator_wait_is_cancel_safe() {
        let (_sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(!wait_for_js_credential_readiness(receiver, 1, cancel).await);
    }

    #[tokio::test]
    async fn bootstrap_keeps_control_lines_that_follow_it() {
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let encoded = STANDARD.encode(r#"{"token":"t"}"#);
        sender
            .send(Ok(format!("VK_JS_BOOTSTRAP:{encoded}")))
            .await
            .unwrap();
        sender.send(Ok("PAUSE".to_owned())).await.unwrap();
        let bootstrap = read_vk_js_bootstrap(&mut receiver).await.unwrap();
        assert_eq!(bootstrap.token, "t");
        assert_eq!(receiver.recv().await.unwrap().unwrap(), "PAUSE");
    }

    #[tokio::test]
    async fn join_bootstrap_is_read_once_and_control_lines_still_arrive() {
        let hash = "AbCdEfGhIjKlMnOp";
        let payload = serde_json::json!({
            "v": 1,
            "token": "vk-access-token",
            "generation_id": 7,
            "calls": [{
                "hash": hash,
                "call_id": "call-1",
                "join_link": format!("https://vk.ru/call/join/{hash}")
            }]
        });
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let encoded = STANDARD.encode(serde_json::to_vec(&payload).unwrap());
        sender
            .send(Ok(format!("VK_JOIN_BOOTSTRAP:{encoded}")))
            .await
            .unwrap();
        sender.send(Ok("PAUSE".to_owned())).await.unwrap();
        let bootstrap = read_vk_join_bootstrap(&mut receiver).await.unwrap();
        assert_eq!(bootstrap.calls.len(), 1);
        assert_eq!(bootstrap.calls[0].hash, hash);
        assert_eq!(receiver.recv().await.unwrap().unwrap(), "PAUSE");
    }

    #[test]
    fn captcha_and_bootstrap_payloads_are_redacted_in_stdin_logs() {
        assert_eq!(
            loggable_stdin_line("CAPTCHA_RESULT|secret-token"),
            "CAPTCHA_RESULT|<скрыто>"
        );
        assert_eq!(
            loggable_stdin_line("VK_JS_BOOTSTRAP:abc"),
            "VK_JS_BOOTSTRAP:<скрыто>"
        );
        assert_eq!(
            loggable_stdin_line("VK_JOIN_BOOTSTRAP:abc"),
            "VK_JOIN_BOOTSTRAP:<скрыто>"
        );
        assert_eq!(loggable_stdin_line("PAUSE"), "PAUSE");
    }

    #[test]
    fn stdin_logging_hides_payload_lines() {
        assert_eq!(
            loggable_stdin_line("UPDATE_IPS|abc|def"),
            "UPDATE_IPS|<скрыто>"
        );
        assert_eq!(
            loggable_stdin_line("UPDATE_DOMAINS|enabled=1;domains=vk.com"),
            "UPDATE_DOMAINS|<скрыто>"
        );
    }

    #[test]
    fn single_dash_domain_flags_and_files_parse_correctly() {
        assert_eq!(
            normalize_cli_argument("-domains-file".to_owned()),
            "--domains-file"
        );
        let raw_args = [
            "csqtt-client",
            "--vk",
            "abc",
            "--peer",
            "127.0.0.1:9000",
            "-domains-file",
            "domains.txt",
        ];
        let normalized = raw_args
            .iter()
            .map(|s| normalize_cli_argument(s.to_string()));
        let arguments = Arguments::try_parse_from(normalized).unwrap();
        assert_eq!(arguments.domains_file, vec!["domains.txt"]);
    }

    #[test]
    fn bootstrap_dns_flags_parse_with_single_and_double_dashes() {
        let arguments = Arguments::try_parse_from([
            "csqtt-client",
            "--vk",
            "abc",
            "--peer",
            "127.0.0.1:9000",
            "--dns-servers",
            "95.167.167.95,95.167.167.96",
            "--peer-cache",
            "/data/files/peer_cache.json",
        ])
        .unwrap();
        assert_eq!(arguments.dns_servers, "95.167.167.95,95.167.167.96");
        assert_eq!(arguments.peer_cache, "/data/files/peer_cache.json");

        let normalized = [
            "csqtt-client",
            "--vk",
            "abc",
            "--peer",
            "127.0.0.1:9000",
            "-dns-servers",
            "95.167.167.95",
            "-peer-cache",
            "/data/files/peer_cache.json",
        ]
        .iter()
        .map(|s| normalize_cli_argument(s.to_string()));
        let arguments = Arguments::try_parse_from(normalized).unwrap();
        assert_eq!(arguments.dns_servers, "95.167.167.95");
        assert_eq!(arguments.peer_cache, "/data/files/peer_cache.json");

        let defaults =
            Arguments::try_parse_from(["csqtt-client", "--vk", "abc", "--peer", "127.0.0.1:9000"])
                .unwrap();
        assert!(
            defaults.dns_servers.is_empty(),
            "пустой link-тир по умолчанию"
        );
        assert!(
            defaults.peer_cache.is_empty(),
            "кэш пира выключен по умолчанию"
        );
    }

    #[test]
    fn normalize_cli_argument_rewrites_bootstrap_dns_flags() {
        assert_eq!(
            normalize_cli_argument("-dns-servers".to_owned()),
            "--dns-servers"
        );
        assert_eq!(
            normalize_cli_argument("-peer-cache".to_owned()),
            "--peer-cache"
        );
        assert_eq!(
            normalize_cli_argument("-peer-cache=/data/peer_cache.json".to_owned()),
            "--peer-cache=/data/peer_cache.json"
        );
    }

    #[test]
    fn update_dns_payload_stays_visible_in_stdin_logs() {
        assert_eq!(
            loggable_stdin_line("UPDATE_DNS|95.167.167.95,95.167.167.96"),
            "UPDATE_DNS|95.167.167.95,95.167.167.96"
        );
    }
}

#[cfg(test)]
mod peer_resolution_tests {
    use super::*;
    use std::net::Ipv4Addr;

    const PEER_IP: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 5);

    fn temp_cache(name: &str) -> (PeerCache, std::path::PathBuf) {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let unique = format!(
            "csqtt-resolve-peer-{}-{}-{name}.json",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        );
        let path = std::env::temp_dir().join(unique);
        let _ = std::fs::remove_file(&path);
        (PeerCache::new(path.to_string_lossy().as_ref()), path)
    }

    fn dns_failure() -> anyhow::Error {
        anyhow::anyhow!("DNS недоступен")
    }

    #[tokio::test]
    async fn resolve_peer_does_not_write_before_ready() {
        let (cache, path) = temp_cache("success");
        let lookups = Arc::new(AtomicUsize::new(0));
        let counter = lookups.clone();
        let (socket, from_cache, key) = resolve_peer_with(
            "peer.example:46000",
            move |host| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(host, "peer.example");
                    Ok(vec![IpAddr::V4(PEER_IP)])
                }
            },
            &cache,
        )
        .await
        .unwrap();

        assert_eq!(socket, SocketAddr::new(IpAddr::V4(PEER_IP), 46000));
        assert!(!from_cache);
        assert_eq!(lookups.load(Ordering::SeqCst), 1, "один проход ладдера");
        assert_eq!(key, Some(("peer.example".to_owned(), IpAddr::V4(PEER_IP))));
        let cache = PeerCache::new(path.to_string_lossy().as_ref());
        assert_eq!(cache.read("peer.example"), None, "до READY файл не пишется");

        let guard = PeerCacheGuard::new(
            cache,
            false,
            Arc::new(AtomicBool::new(true)),
            Some(("peer.example".to_owned(), IpAddr::V4(PEER_IP))),
        );
        guard.finish();
        let cache = PeerCache::new(path.to_string_lossy().as_ref());
        assert_eq!(cache.read("peer.example"), Some(IpAddr::V4(PEER_IP)));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_peer_falls_back_to_the_last_good_ip() {
        let (cache, path) = temp_cache("fallback");
        cache.write("peer.example", IpAddr::V4(PEER_IP));
        let (socket, from_cache, key) = resolve_peer_with(
            "peer.example:46000",
            |_| async { Err::<Vec<IpAddr>, _>(dns_failure()) },
            &cache,
        )
        .await
        .unwrap();

        assert!(from_cache, "IP должен прийти из кэша");
        assert_eq!(socket, SocketAddr::new(IpAddr::V4(PEER_IP), 46000));
        assert_eq!(key, Some(("peer.example".to_owned(), IpAddr::V4(PEER_IP))));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_peer_without_a_cached_ip_reports_the_dns_error_once() {
        let (cache, path) = temp_cache("no-cache");
        let lookups = Arc::new(AtomicUsize::new(0));
        let counter = lookups.clone();
        let error = resolve_peer_with(
            "peer.example:46000",
            move |_| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Err::<Vec<IpAddr>, _>(dns_failure())
                }
            },
            &cache,
        )
        .await
        .expect_err("без кэша пир не резолвится");

        assert_eq!(lookups.load(Ordering::SeqCst), 1, "не 15 попыток");
        assert!(format!("{error:#}").contains("DNS недоступен"), "{error:#}");
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn resolve_peer_literal_address_skips_dns_and_cache() {
        let (cache, path) = temp_cache("literal");
        let lookups = Arc::new(AtomicUsize::new(0));
        let counter = lookups.clone();
        let (socket, from_cache, key) = resolve_peer_with(
            "127.0.0.1:46000",
            move |_| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Err::<Vec<IpAddr>, _>(dns_failure())
                }
            },
            &cache,
        )
        .await
        .unwrap();

        assert_eq!(socket, "127.0.0.1:46000".parse().unwrap());
        assert!(!from_cache);
        assert_eq!(key, None, "литеральный адрес не кэшируется");
        assert_eq!(lookups.load(Ordering::SeqCst), 0, "литерал без DNS");
        assert!(!path.exists(), "литеральный адрес кэш не пишет");
    }

    #[tokio::test]
    async fn resolve_peer_guard_deletes_a_cached_ip_without_ready() {
        let (cache, path) = temp_cache("guard");
        cache.write("peer.example", IpAddr::V4(PEER_IP));
        let (_, from_cache, key) = resolve_peer_with(
            "peer.example:46000",
            |_| async { Err::<Vec<IpAddr>, _>(dns_failure()) },
            &cache,
        )
        .await
        .unwrap();
        assert!(from_cache);

        let guard = PeerCacheGuard::new(cache, from_cache, Arc::new(AtomicBool::new(false)), key);
        guard.finish();
        assert!(!path.exists(), "без READY кэш удаляется");
    }
}
