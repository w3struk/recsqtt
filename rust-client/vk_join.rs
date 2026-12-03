//! Мультизвонковый вход через уже авторизованный VK-аккаунт (`auto_api`).
//!
//! Панель присылает bootstrap: VK access token и до шести звонков. Для каждого
//! звонка `messages.getCallToken` выполняется один раз (single-flight), после
//! чего каждая когорта открывает свою OK-сессию (`auth.anonymLogin`) с
//! уникальным `device_id` и берёт TURN через `vchat.getConversationParams`, а
//! при ошибке — через `vchat.joinConversationByLink` с голым хешем.
//!
//! Анонимных методов здесь нет: токен уже выдан панелью.
//!
//! Звонок идёт по инфраструктуре OK: `api.ok.ru` / `calls.okcdn.ru` и
//! `application_key=CGMMEJLGDIHBABABA`. VK только выдаёт call-token; сессию поднимает и
//! TURN отдаёт OK. `TokenInvalid` ловит только коды VK: у OK своё пространство ошибок.

use crate::{
    auth::{CallUnavailable, TurnCredentials, is_fatal_call_error, parse_turn_credentials},
    profiles::Profile,
    vk_js_calls::{
        ApiSession, DEFAULT_OK_API, MAX_ACCOUNT_CREDENTIALS, OK_APPLICATION_KEY, RequestSite,
        VK_API_VERSION, VK_APP_ID, check_api_error, conversation_params_fields,
        credential_fingerprint, json_scalar_string, open_account_session_with_token, post_form,
        required_string, validated_api_url,
    },
};
use anyhow::{Context, Result, bail};
use primp::Client;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;
use url::Url;
use uuid::Uuid;
use zeroize::Zeroize;

const BOOTSTRAP_VERSION: u8 = 1;
const MAX_TOKEN_BYTES: usize = 4096;
const MAX_CALLS: usize = 6;
const MIN_HASH_BYTES: usize = 16;
const MAX_JOIN_COHORTS: usize = MAX_ACCOUNT_CREDENTIALS;
const VK_MIN_INTERVAL: Duration = Duration::from_millis(350);
const OK_LOGIN_CONCURRENCY: usize = 4;
const OK_LOGIN_JITTER_MAX_MS: u64 = 250;
const OK_LOGIN_JITTER_BASE_MS: u64 = 100;

fn lock_unpoisoned<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Один звонок из bootstrap панели.
#[derive(Clone, Deserialize)]
pub struct JoinCall {
    pub hash: String,
    pub call_id: String,
    pub join_link: String,
}

impl std::fmt::Debug for JoinCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JoinCall")
            .field("hash", &self.hash)
            .field("call_id", &self.call_id)
            .field("join_link", &"<скрыто>")
            .finish()
    }
}

/// Разобранный и проверенный bootstrap мультизвонкового режима.
#[derive(Clone, Deserialize)]
pub struct JoinBootstrap {
    pub v: u8,
    pub token: String,
    pub generation_id: u64,
    pub calls: Vec<JoinCall>,
}

impl std::fmt::Debug for JoinBootstrap {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("JoinBootstrap")
            .field("v", &self.v)
            .field("token", &"<скрыто>")
            .field("generation_id", &self.generation_id)
            .field("calls", &self.calls)
            .finish()
    }
}

impl Drop for JoinBootstrap {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

impl JoinBootstrap {
    /// JSON из base64-конверта `VK_JOIN_BOOTSTRAP:` (декодирование — вызывающей стороны).
    pub fn parse(decoded: &[u8]) -> Result<Self> {
        let bootstrap: Self =
            serde_json::from_slice(decoded).context("некорректные данные VK join bootstrap")?;
        bootstrap.validate()?;
        Ok(bootstrap)
    }

    /// Проверяет форму и взаимную согласованность полей.
    pub fn validate(&self) -> Result<()> {
        if self.v != BOOTSTRAP_VERSION {
            bail!("VK join bootstrap: неподдерживаемая версия {}", self.v);
        }
        if self.token.is_empty() {
            bail!("VK join bootstrap: пустой access token");
        }
        if self.token.len() > MAX_TOKEN_BYTES {
            bail!("VK join bootstrap: access token длиннее {MAX_TOKEN_BYTES} байт");
        }
        if self.token.chars().any(char::is_whitespace) {
            bail!("VK join bootstrap: access token содержит пробелы");
        }
        if !(1..=MAX_CALLS).contains(&self.calls.len()) {
            bail!(
                "VK join bootstrap: звонков {}, допустимо 1..={MAX_CALLS}",
                self.calls.len()
            );
        }
        let mut hashes = HashSet::with_capacity(self.calls.len());
        let mut call_ids = HashSet::with_capacity(self.calls.len());
        for call in &self.calls {
            if !valid_hash(&call.hash) {
                bail!("VK join bootstrap: некорректный хеш звонка");
            }
            if call.call_id.trim().is_empty() {
                bail!("VK join bootstrap: пустой call_id");
            }
            if !hashes.insert(call.hash.as_str()) {
                bail!("VK join bootstrap: повторный хеш звонка");
            }
            if !call_ids.insert(call.call_id.as_str()) {
                bail!("VK join bootstrap: повторный call_id");
            }
            if !valid_join_link(&call.join_link, &call.hash) {
                bail!("VK join bootstrap: некорректная ссылка звонка");
            }
        }
        Ok(())
    }

    pub fn hashes(&self) -> impl Iterator<Item = &str> {
        self.calls.iter().map(|call| call.hash.as_str())
    }

    /// Множество хешей bootstrap должно совпадать с множеством `-vk`.
    pub fn matches_hashes(&self, hashes: &[String]) -> bool {
        let unique: HashSet<&str> = hashes.iter().map(String::as_str).collect();
        unique.len() == hashes.len()
            && unique.len() == self.calls.len()
            && self
                .calls
                .iter()
                .all(|call| unique.contains(call.hash.as_str()))
    }
}

fn valid_hash(hash: &str) -> bool {
    hash.len() >= MIN_HASH_BYTES
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn valid_join_link(link: &str, hash: &str) -> bool {
    let Ok(parsed) = Url::parse(link) else {
        return false;
    };
    if parsed.scheme() != "https"
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.fragment().is_some()
        || parsed.query().is_some()
        || parsed.port_or_known_default() != Some(443)
    {
        return false;
    }
    let host = parsed.host_str().unwrap_or_default();
    if !matches!(host, "vk.ru" | "vk.com" | "m.vk.ru" | "m.vk.com") {
        return false;
    }
    let path = parsed.path().trim_end_matches('/');
    path == format!("/call/join/{hash}")
}

/// VK/OK отверг access token: код из набора 4, 5, 27, 28.
///
/// Отличается от `CallUnavailable`: звонок жив, а негоден именно токен, поэтому
/// хеш нельзя помечать недоступным и нельзя перебирать другие звонки как мёртвые.
/// Код 37 — это VK "invalid parameter", а не ошибка авторизации, и не должен
/// парковать аккаунт.
#[derive(Debug, Clone)]
pub struct TokenInvalid {
    pub code: i64,
    pub message: String,
}

impl std::fmt::Display for TokenInvalid {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.message.is_empty() {
            write!(
                formatter,
                "VK token недействителен (error_code={})",
                self.code
            )
        } else {
            write!(
                formatter,
                "VK token недействителен: {} (error_code={})",
                self.message, self.code
            )
        }
    }
}

impl std::error::Error for TokenInvalid {}

pub(crate) fn is_token_invalid_code(code: i64) -> bool {
    matches!(code, 4 | 5 | 27 | 28)
}

#[derive(Clone)]
struct CallToken {
    token: String,
    api_url: String,
}

impl Drop for CallToken {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}

struct CallTokenSlot {
    gate: Arc<tokio::sync::Mutex<()>>,
    cached: Option<CallToken>,
}

impl CallTokenSlot {
    fn new() -> Self {
        Self {
            gate: Arc::new(tokio::sync::Mutex::new(())),
            cached: None,
        }
    }
}

#[derive(Clone)]
struct CohortSlot {
    gate: Arc<tokio::sync::Mutex<()>>,
    session: Option<ApiSession>,
}

impl CohortSlot {
    fn new() -> Self {
        Self {
            gate: Arc::new(tokio::sync::Mutex::new(())),
            session: None,
        }
    }
}

#[derive(Default)]
struct JoinStats {
    call_tokens: AtomicU64,
    ok_logins: AtomicU64,
    params_ok: AtomicU64,
    join_ok: AtomicU64,
    token_invalid: AtomicU64,
}

/// Брокер TURN-кредов для уже авторизованного VK-аккаунта и набора звонков.
pub struct MultiCallBroker {
    token: String,
    calls: HashMap<String, JoinCall>,
    client: Client,
    /// Один call-token на брокер: `messages.getCallToken` не отправляет call_id,
    /// а живой P0 подтвердил, что токен годится для любого звонка.
    call_token: Mutex<CallTokenSlot>,
    cohorts: Mutex<HashMap<(String, usize), CohortSlot>>,
    /// Отпечаток выданного TURN-набора → (call_id, когорта), которой он достался.
    /// Повтор набора для **другой** когорты — признак общей OK-сессии; повтор
    /// той же когорты после TTL/486 допустим.
    issued_credentials: Mutex<HashMap<[u8; 32], (String, usize)>>,
    vk_rate: tokio::sync::Mutex<Option<tokio::time::Instant>>,
    login_slots: Semaphore,
    stats: JoinStats,
}

impl std::fmt::Debug for MultiCallBroker {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MultiCallBroker")
            .field("token", &"<скрыто>")
            .field("calls", &self.calls.len())
            .finish()
    }
}

impl MultiCallBroker {
    pub fn new(mut bootstrap: JoinBootstrap, profile: &Profile) -> Result<Self> {
        bootstrap.validate()?;
        let generation_id = bootstrap.generation_id;
        let call_count = bootstrap.calls.len();
        crate::log_error!(
            "[VK JOIN] Bootstrap принят: звонков {call_count}, поколение {generation_id}"
        );
        let client = Client::builder()
            .impersonate(profile.impersonate)
            .impersonate_os(profile.os)
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(8))
            .redirect(primp::redirect::Policy::limited(5))
            .dns_resolver(crate::dns::global())
            .build()
            .context("инициализация браузерного HTTP-клиента")?;
        let token = std::mem::take(&mut bootstrap.token);
        let calls = std::mem::take(&mut bootstrap.calls)
            .into_iter()
            .map(|call| (call.hash.clone(), call))
            .collect();
        Ok(Self {
            token,
            calls,
            client,
            call_token: Mutex::new(CallTokenSlot::new()),
            cohorts: Mutex::new(HashMap::new()),
            issued_credentials: Mutex::new(HashMap::new()),
            vk_rate: tokio::sync::Mutex::new(None),
            login_slots: Semaphore::new(OK_LOGIN_CONCURRENCY),
            stats: JoinStats::default(),
        })
    }

    #[cfg(test)]
    pub fn call_for_hash(&self, hash: &str) -> Option<&JoinCall> {
        self.calls.get(hash)
    }

    #[cfg(test)]
    pub fn call_count(&self) -> usize {
        self.calls.len()
    }

    /// TURN-credential для конкретного звонка и когорты.
    pub async fn get_credentials(
        &self,
        hash: &str,
        credential_id: usize,
    ) -> Result<TurnCredentials> {
        if !(1..=MAX_JOIN_COHORTS).contains(&credential_id) {
            bail!("VK join cohort вне диапазона: {credential_id}");
        }
        let call = self.calls.get(hash).ok_or_else(|| CallUnavailable {
            code: 0,
            message: "звонок отсутствует в VK join bootstrap".to_owned(),
        })?;
        for attempt in 1..=2 {
            let session = match self.cohort_session(credential_id, call).await {
                Ok(session) => session,
                Err(error) if error.downcast_ref::<TokenInvalid>().is_some() => {
                    self.stats.token_invalid.fetch_add(1, Ordering::Relaxed);
                    self.invalidate_after_token_error();
                    return Err(error);
                }
                Err(error) if error.downcast_ref::<CallUnavailable>().is_some() => {
                    return Err(error);
                }
                Err(error) => {
                    if attempt == 1 {
                        self.invalidate_cohort(&call.call_id, credential_id);
                        continue;
                    }
                    return Err(error);
                }
            };
            match self.request_params(&session, call).await {
                Ok(credentials) => {
                    self.note_issued(&credentials, &call.call_id, credential_id)?;
                    self.stats.params_ok.fetch_add(1, Ordering::Relaxed);
                    self.log_ready(credential_id, &call.hash, "getConversationParams");
                    return Ok(credentials);
                }
                Err(error) if error.downcast_ref::<TokenInvalid>().is_some() => {
                    self.stats.token_invalid.fetch_add(1, Ordering::Relaxed);
                    self.invalidate_after_token_error();
                    return Err(error);
                }
                Err(error) if error.downcast_ref::<CallUnavailable>().is_some() => {
                    return Err(error);
                }
                Err(error) => {
                    crate::log_error!(
                        "[VK JOIN] getConversationParams failed: {error:#}; fallback joinConversationByLink(hash)"
                    );
                }
            }
            match self.request_join(&session, call).await {
                Ok(credentials) => {
                    self.note_issued(&credentials, &call.call_id, credential_id)?;
                    self.stats.join_ok.fetch_add(1, Ordering::Relaxed);
                    self.log_ready(credential_id, &call.hash, "joinConversationByLink");
                    return Ok(credentials);
                }
                Err(error) => {
                    if error.downcast_ref::<TokenInvalid>().is_some() {
                        self.stats.token_invalid.fetch_add(1, Ordering::Relaxed);
                        self.invalidate_after_token_error();
                        return Err(error);
                    }
                    if error.downcast_ref::<CallUnavailable>().is_some() {
                        return Err(error);
                    }
                    if attempt == 2 {
                        return Err(error);
                    }
                }
            }
            // attempt == 1: OK-сессия могла истечь — сбрасываем кэш когорты
            // и повторяем со свежим логином, а не с той же session_key.
            self.invalidate_cohort(&call.call_id, credential_id);
        }
        Err(anyhow::anyhow!("VK join: не удалось получить TURN-креды"))
    }

    /// Отвергает повторный TURN-набор для **другой** когорты: одна и та же пара
    /// логин/пароль у разных когорт означает, что OK не выдал независимую сессию.
    /// Повтор той же когорты после TTL/486 допустим — иначе она застряла бы навсегда.
    fn note_issued(
        &self,
        credentials: &TurnCredentials,
        call_id: &str,
        credential_id: usize,
    ) -> Result<()> {
        let fingerprint = credential_fingerprint(credentials);
        let mut issued = lock_unpoisoned(&self.issued_credentials);
        if let Some((owner_call, owner_cohort)) = issued.get(&fingerprint)
            && (owner_call != call_id || *owner_cohort != credential_id)
        {
            // Свежая сессия может выдать уникальный набор: не оставляем когорту
            // с закэшированной session_key, которая воспроизводит тот же дубль.
            drop(issued);
            self.invalidate_cohort(call_id, credential_id);
            bail!("Auto API вернул повторный TURN-набор для когорты {credential_id}");
        }
        issued.insert(fingerprint, (call_id.to_owned(), credential_id));
        Ok(())
    }

    fn log_ready(&self, credential_id: usize, hash: &str, method: &str) {
        let short: String = hash.chars().take(8).collect();
        crate::log_error!(
            "[VK JOIN] TURN готов ({method}): звонок {short}..., когорта {credential_id}/{MAX_JOIN_COHORTS}"
        );
    }

    async fn request_params(
        &self,
        session: &ApiSession,
        call: &JoinCall,
    ) -> Result<TurnCredentials> {
        let fields = conversation_params_fields(&call.call_id, &session.session_key);
        let value = post_form(&self.client, &session.api_url, &fields, RequestSite::Ok)
            .await
            .context("vchat.getConversationParams")?;
        check_join_api_error(&value, RequestSite::Ok)?;
        parse_turn_credentials(&value).context("vchat.getConversationParams")
    }

    async fn request_join(&self, session: &ApiSession, call: &JoinCall) -> Result<TurnCredentials> {
        let value = post_form(
            &self.client,
            &session.api_url,
            &[
                ("joinLink", call.hash.as_str()),
                ("isVideo", "false"),
                ("protocolVersion", "5"),
                ("method", "vchat.joinConversationByLink"),
                ("format", "JSON"),
                ("application_key", OK_APPLICATION_KEY),
                ("session_key", session.session_key.as_str()),
            ],
            RequestSite::Ok,
        )
        .await
        .context("vchat.joinConversationByLink")?;
        check_join_api_error(&value, RequestSite::Ok)?;
        parse_turn_credentials(&value).context("vchat.joinConversationByLink")
    }

    async fn cohort_session(&self, credential_id: usize, call: &JoinCall) -> Result<ApiSession> {
        let key = (call.call_id.clone(), credential_id);
        let gate = {
            let mut cohorts = lock_unpoisoned(&self.cohorts);
            let slot = cohorts.entry(key.clone()).or_insert_with(CohortSlot::new);
            if let Some(session) = &slot.session {
                return Ok(session.clone());
            }
            Arc::clone(&slot.gate)
        };
        let _gate = gate.lock().await;
        {
            let cohorts = lock_unpoisoned(&self.cohorts);
            if let Some(session) = cohorts.get(&key).and_then(|slot| slot.session.clone()) {
                return Ok(session);
            }
        }
        let jitter = OK_LOGIN_JITTER_BASE_MS
            + rand::random::<u64>() % (OK_LOGIN_JITTER_MAX_MS - OK_LOGIN_JITTER_BASE_MS + 1);
        tokio::time::sleep(Duration::from_millis(jitter)).await;
        let _permit = self
            .login_slots
            .acquire()
            .await
            .context("ограничение одновременных OK-логинов")?;
        {
            let cohorts = lock_unpoisoned(&self.cohorts);
            if let Some(session) = cohorts.get(&key).and_then(|slot| slot.session.clone()) {
                return Ok(session);
            }
        }
        let call_token = self.call_token().await?;
        let device_id = Uuid::new_v4().to_string();
        let session = match open_account_session_with_token(
            &self.client,
            &call_token.token,
            &call_token.api_url,
            &device_id,
        )
        .await
        {
            Ok(session) => session,
            Err(error) => {
                if error.downcast_ref::<TokenInvalid>().is_some() {
                    self.invalidate_after_token_error();
                }
                return Err(error);
            }
        };
        {
            let mut cohorts = lock_unpoisoned(&self.cohorts);
            if let Some(slot) = cohorts.get_mut(&key) {
                slot.session = Some(session.clone());
            }
        }
        self.stats.ok_logins.fetch_add(1, Ordering::Relaxed);
        let short: String = call.hash.chars().take(8).collect();
        crate::log_error!("[VK JOIN] OK-сессия когорты {credential_id} ({short}...)");
        Ok(session)
    }

    async fn call_token(&self) -> Result<CallToken> {
        let gate = {
            let slot = lock_unpoisoned(&self.call_token);
            if let Some(cached) = &slot.cached {
                return Ok(cached.clone());
            }
            Arc::clone(&slot.gate)
        };
        let _gate = gate.lock().await;
        {
            let slot = lock_unpoisoned(&self.call_token);
            if let Some(cached) = &slot.cached {
                return Ok(cached.clone());
            }
        }
        let token = self.fetch_call_token().await?;
        {
            let mut slot = lock_unpoisoned(&self.call_token);
            slot.cached = Some(token.clone());
        }
        Ok(token)
    }

    async fn fetch_call_token(&self) -> Result<CallToken> {
        self.throttle_vk().await;
        let response = post_form(
            &self.client,
            &format!(
                "https://api.vk.ru/method/messages.getCallToken?v={VK_API_VERSION}&client_id={VK_APP_ID}"
            ),
            &[("env", "production"), ("access_token", self.token.as_str())],
            RequestSite::Vk,
        )
        .await
        .context("messages.getCallToken")?;
        check_join_api_error(&response, RequestSite::Vk)?;
        let response = response
            .get("response")
            .context("messages.getCallToken: нет response")?;
        let token = required_string(response, "token")?.to_owned();
        if token.len() > MAX_TOKEN_BYTES || token.chars().any(char::is_whitespace) {
            bail!("messages.getCallToken: некорректный call-token");
        }
        let api_url = validated_api_url(
            response
                .get("api_base_url")
                .and_then(Value::as_str)
                .unwrap_or(DEFAULT_OK_API),
        )?;
        self.stats.call_tokens.fetch_add(1, Ordering::Relaxed);
        crate::log_error!("[VK JOIN] messages.getCallToken OK");
        Ok(CallToken { token, api_url })
    }

    /// Общий для всех VK-запросов темп: не чаще одного старта в 350 мс.
    async fn throttle_vk(&self) {
        let mut last = self.vk_rate.lock().await;
        if let Some(previous) = *last {
            let elapsed = previous.elapsed();
            if elapsed < VK_MIN_INTERVAL {
                tokio::time::sleep(VK_MIN_INTERVAL - elapsed).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
    }

    fn invalidate_after_token_error(&self) {
        // Access token общий для всех звонков: после TokenInvalid недействительны
        // и call-token'ы, и OK-сессии всех звонков.
        lock_unpoisoned(&self.call_token).cached = None;
        lock_unpoisoned(&self.cohorts).clear();
        lock_unpoisoned(&self.issued_credentials).clear();
    }

    /// Сбрасывает только OK-сессию одной когорты: истёкшая `session_key` будет
    /// пересоздана, а call-token и другие когорты останутся в кэше.
    fn invalidate_cohort(&self, call_id: &str, credential_id: usize) {
        lock_unpoisoned(&self.cohorts).remove(&(call_id.to_owned(), credential_id));
    }

    #[cfg(test)]
    fn seed_call_token(&self, token: &str, api_url: &str) {
        lock_unpoisoned(&self.call_token).cached = Some(CallToken {
            token: token.to_owned(),
            api_url: api_url.to_owned(),
        });
    }

    #[cfg(test)]
    fn cached_call_token(&self) -> Option<(String, String)> {
        lock_unpoisoned(&self.call_token)
            .cached
            .clone()
            .map(|cached| (cached.token.clone(), cached.api_url.clone()))
    }
}

impl Drop for MultiCallBroker {
    fn drop(&mut self) {
        crate::log_error!(
            "[VK JOIN] stats: getCallToken={} ok_login={} params={} join={} token_invalid={}",
            self.stats.call_tokens.load(Ordering::Relaxed),
            self.stats.ok_logins.load(Ordering::Relaxed),
            self.stats.params_ok.load(Ordering::Relaxed),
            self.stats.join_ok.load(Ordering::Relaxed),
            self.stats.token_invalid.load(Ordering::Relaxed),
        );
        self.token.zeroize();
    }
}

fn api_error_parts(value: &Value) -> Option<(i64, String)> {
    if let Some(error) = value.get("error")
        && !error.is_null()
        && error != false
    {
        let code = error
            .get("error_code")
            .or_else(|| error.get("code"))
            .and_then(json_scalar_string)
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default();
        let message = error
            .get("error_msg")
            .or_else(|| error.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("API error")
            .to_owned();
        return Some((code, message));
    }
    if let Some(code) = value.get("error_code").and_then(json_scalar_string)
        && code != "0"
    {
        let message = value
            .get("error_msg")
            .and_then(Value::as_str)
            .unwrap_or("API error")
            .to_owned();
        return Some((code.parse::<i64>().unwrap_or_default(), message));
    }
    None
}

/// Ошибка VK/OK для join-пути: мёртвый звонок отделяется от остальных.
fn check_join_api_error(value: &Value, site: RequestSite) -> Result<()> {
    if let Some((code, message)) = api_error_parts(value)
        && !is_token_invalid_code(code)
        && is_fatal_call_error(code, &message)
    {
        return Err(CallUnavailable { code, message }.into());
    }
    check_api_error(value, site)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH_A: &str = "AbCdEfGhIjKlMnOp";
    const HASH_B: &str = "QrStUvWxYz012345";

    fn call(hash: &str, call_id: &str) -> JoinCall {
        JoinCall {
            hash: hash.to_owned(),
            call_id: call_id.to_owned(),
            join_link: format!("https://vk.ru/call/join/{hash}"),
        }
    }

    fn good_bootstrap() -> JoinBootstrap {
        JoinBootstrap {
            v: 1,
            token: "vk-access-token".to_owned(),
            generation_id: 42,
            calls: vec![call(HASH_A, "call-1"), call(HASH_B, "call-2")],
        }
    }

    fn parse_value(value: serde_json::Value) -> Result<JoinBootstrap> {
        JoinBootstrap::parse(&serde_json::to_vec(&value).unwrap())
    }

    fn good_json() -> serde_json::Value {
        serde_json::json!({
            "v": 1,
            "token": "vk-access-token",
            "generation_id": 42,
            "calls": [
                {"hash": HASH_A, "call_id": "call-1", "join_link": format!("https://vk.ru/call/join/{HASH_A}")},
                {"hash": HASH_B, "call_id": "call-2", "join_link": format!("https://vk.com/call/join/{HASH_B}/")}
            ]
        })
    }

    #[test]
    fn bootstrap_accepts_a_valid_payload() {
        let parsed = parse_value(good_json()).unwrap();
        assert_eq!(parsed.v, 1);
        assert_eq!(parsed.token, "vk-access-token");
        assert_eq!(parsed.calls.len(), 2);
        assert_eq!(parsed.hashes().count(), 2);

        let mut with_query = good_json();
        with_query["calls"][0]["join_link"] =
            serde_json::json!(format!("https://m.vk.com/call/join/{HASH_A}?from=panel"));
        assert!(parse_value(with_query).is_err());
    }

    #[test]
    fn bootstrap_rejects_wrong_version() {
        let mut value = good_json();
        value["v"] = serde_json::json!(2);
        assert!(parse_value(value).is_err());
    }

    #[test]
    fn bootstrap_rejects_empty_or_oversized_or_whitespace_token() {
        for token in [
            String::new(),
            "x".repeat(MAX_TOKEN_BYTES + 1),
            "token with space".to_owned(),
            "token\nnewline".to_owned(),
        ] {
            let mut value = good_json();
            value["token"] = serde_json::json!(token);
            assert!(parse_value(value).is_err());
        }
    }

    #[test]
    fn bootstrap_rejects_duplicate_hash_and_call_id() {
        let mut duplicate_hash = good_json();
        duplicate_hash["calls"] = serde_json::json!([
            {"hash": HASH_A, "call_id": "call-1", "join_link": format!("https://vk.ru/call/join/{HASH_A}")},
            {"hash": HASH_A, "call_id": "call-2", "join_link": format!("https://vk.ru/call/join/{HASH_A}")}
        ]);
        assert!(parse_value(duplicate_hash).is_err());

        let mut duplicate_id = good_json();
        duplicate_id["calls"] = serde_json::json!([
            {"hash": HASH_A, "call_id": "call-1", "join_link": format!("https://vk.ru/call/join/{HASH_A}")},
            {"hash": HASH_B, "call_id": "call-1", "join_link": format!("https://vk.ru/call/join/{HASH_B}")}
        ]);
        assert!(parse_value(duplicate_id).is_err());
    }

    #[test]
    fn bootstrap_rejects_bad_hash_and_join_link() {
        let mut short_hash = good_json();
        short_hash["calls"][0]["hash"] = serde_json::json!("ShortHash");
        short_hash["calls"][0]["join_link"] =
            serde_json::json!("https://vk.ru/call/join/ShortHash");
        assert!(parse_value(short_hash.clone()).is_err());

        for hash in ["AbCdEfGhIjKlMn!", "AbCdEfGhIjKlMn./"] {
            let mut value = good_json();
            value["calls"][0]["hash"] = serde_json::json!(hash);
            value["calls"][0]["join_link"] =
                serde_json::json!(format!("https://vk.ru/call/join/{hash}"));
            assert!(parse_value(value).is_err(), "{hash} must be rejected");
        }

        let mut mismatched = good_json();
        mismatched["calls"][0]["join_link"] =
            serde_json::json!("https://vk.ru/call/join/QrStUvWxYz012345");
        assert!(parse_value(mismatched).is_err());

        for link in [
            "http://vk.ru/call/join/AbCdEfGhIjKlMnOp",
            "https://evil.example/call/join/AbCdEfGhIjKlMnOp",
            "https://m.vk.evil.example/call/join/AbCdEfGhIjKlMnOp",
        ] {
            let mut value = good_json();
            value["calls"][0]["join_link"] = serde_json::json!(link);
            assert!(parse_value(value).is_err(), "{link} must be rejected");
        }
    }

    #[test]
    fn bootstrap_rejects_more_than_six_calls() {
        let calls: Vec<_> = (0..=MAX_CALLS)
            .map(|index| {
                let hash = format!("AbCdEfGhIjKlMn{index:02}");
                serde_json::json!({
                    "hash": hash,
                    "call_id": format!("call-{index}"),
                    "join_link": format!("https://vk.ru/call/join/{hash}")
                })
            })
            .collect();
        let mut value = good_json();
        value["calls"] = serde_json::json!(calls);
        assert!(parse_value(value).is_err());
    }

    #[test]
    fn bootstrap_matches_cli_hashes_as_a_set() {
        let bootstrap = good_bootstrap();
        let matching = vec![HASH_B.to_owned(), HASH_A.to_owned()];
        assert!(bootstrap.matches_hashes(&matching));
        assert!(!bootstrap.matches_hashes(&[HASH_A.to_owned()]));
        assert!(!bootstrap.matches_hashes(&[HASH_A.to_owned(), "ZzZzZzZzZzZzZzZz".to_owned()]));
        assert!(!bootstrap.matches_hashes(&[HASH_A.to_owned(), HASH_A.to_owned()]));
    }

    #[test]
    fn token_invalid_codes_are_typed() {
        for code in [4, 5, 27, 28] {
            let error = check_join_api_error(
                &serde_json::json!({
                    "error": {"error_code": code, "error_msg": "Invalid token"}
                }),
                RequestSite::Vk,
            )
            .unwrap_err();
            let invalid = error
                .downcast_ref::<TokenInvalid>()
                .expect("token codes must be typed");
            assert_eq!(invalid.code, code);
        }
        let rate = check_join_api_error(
            &serde_json::json!({
                "error": {"error_code": 6, "error_msg": "Too many requests"}
            }),
            RequestSite::Vk,
        )
        .unwrap_err();
        assert!(rate.downcast_ref::<TokenInvalid>().is_none());

        // 37 — VK "invalid parameter", не ошибка авторизации: аккаунт не паркуется.
        let invalid_parameter = check_join_api_error(
            &serde_json::json!({
                "error": {"error_code": 37, "error_msg": "Invalid parameter"}
            }),
            RequestSite::Vk,
        )
        .unwrap_err();
        assert!(invalid_parameter.downcast_ref::<TokenInvalid>().is_none());
    }

    #[test]
    fn duplicate_turn_is_rejected_only_for_another_cohort() {
        let broker = broker();
        let credentials = TurnCredentials {
            username: Arc::from("user-a"),
            password: Arc::from("secret-a"),
            server_addresses: vec![Arc::from("192.0.2.1:19302")].into(),
        };
        // Первая выдача когорте 1 звонка A — нормально.
        broker.note_issued(&credentials, "call-a", 1).unwrap();
        // Повтор той же когорты после TTL/486 — допустим, иначе она бы застряла.
        broker.note_issued(&credentials, "call-a", 1).unwrap();
        // Тот же набор другой когорте — признак общей OK-сессии.
        let error = broker.note_issued(&credentials, "call-a", 2).unwrap_err();
        assert!(format!("{error:#}").contains("повторный TURN-набор"));
        // И на другом звонке чужая когорта тоже не должна получить этот набор.
        assert!(broker.note_issued(&credentials, "call-b", 1).is_err());
    }

    #[test]
    fn ok_code_4_is_not_token_invalid() {
        let error = check_join_api_error(
            &serde_json::json!({
                "error": {"error_code": 4, "error_msg": "Failed to process the request"}
            }),
            RequestSite::Ok,
        )
        .unwrap_err();
        assert!(error.downcast_ref::<TokenInvalid>().is_none());
    }

    #[test]
    fn dead_call_is_unavailable_not_token_invalid() {
        for response in [
            serde_json::json!({"error": {"error_code": 951, "error_msg": "Call not found"}}),
            serde_json::json!({"error_code": 951, "error_msg": "Call not found"}),
        ] {
            let error = check_join_api_error(&response, RequestSite::Vk).unwrap_err();
            assert!(error.downcast_ref::<CallUnavailable>().is_some());
            assert!(error.downcast_ref::<TokenInvalid>().is_none());
        }
    }

    fn broker() -> MultiCallBroker {
        MultiCallBroker::new(good_bootstrap(), &Profile::default()).unwrap()
    }

    #[test]
    fn broker_looks_calls_up_by_hash() {
        let broker = broker();
        assert_eq!(broker.call_count(), 2);
        assert_eq!(broker.call_for_hash(HASH_A).unwrap().call_id, "call-1");
        assert_eq!(broker.call_for_hash(HASH_B).unwrap().call_id, "call-2");
        assert!(broker.call_for_hash("missing-hash").is_none());
    }

    #[test]
    fn broker_caches_and_invalidates_call_token() {
        let broker = broker();
        assert!(broker.cached_call_token().is_none());
        broker.seed_call_token("call-token", "https://api.ok.ru/fb.do");
        assert_eq!(
            broker.cached_call_token(),
            Some((
                "call-token".to_owned(),
                "https://api.ok.ru/fb.do".to_owned()
            ))
        );
        broker.invalidate_after_token_error();
        assert!(broker.cached_call_token().is_none());
    }

    #[tokio::test]
    async fn broker_rejects_unknown_hash_and_oversized_cohort_without_network() {
        let broker = broker();
        let error = broker
            .get_credentials("missing-hash", 1)
            .await
            .err()
            .expect("unknown hash must not hit the network");
        assert!(error.downcast_ref::<CallUnavailable>().is_some());

        let error = broker
            .get_credentials(HASH_A, MAX_JOIN_COHORTS + 1)
            .await
            .err()
            .expect("cohorts are bounded");
        assert!(format!("{error:#}").contains("cohort"));
    }

    #[test]
    fn debug_never_prints_the_access_token() {
        let bootstrap = good_bootstrap();
        let rendered = format!("{bootstrap:?}");
        assert!(!rendered.contains("vk-access-token"));
        assert!(rendered.contains("<скрыто>"));

        let broker = broker();
        let rendered = format!("{broker:?}");
        assert!(!rendered.contains("vk-access-token"));
    }
}
