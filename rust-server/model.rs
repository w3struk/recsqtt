use anyhow::{Context, Result, bail};
use base64::Engine;
use hkdf::Hkdf;
use rand::{RngCore, rngs::OsRng};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, LazyLock, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;

pub const PASSWORD_LEN: usize = 16;
pub const PASS_CHARS: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
pub const DEFAULT_AUTO_RESTART_INTERVAL_HOURS: u8 = 0;
static DATABASE_SAVE_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientGroup {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub routing_rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<u32>,
    /// Reference into `Database.vk_tokens`. The token itself is not copied onto
    /// the group: one registry entry may be shared by several groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}

/// A VK credential in the install-wide registry. `token` is write-only in the
/// API: it is stored here and embedded into links/subscriptions, never echoed.
/// Entries are unique by the `(token, user_id)` pair; the same token with a
/// different owner is a separate credential. The user id is mandatory and names
/// the entry in the panel.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct VkToken {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_as_empty")]
    pub user_id: String,
    pub token: String,
}

/// v3 exports carry `"user_id": null` for a credential without an owner. The
/// registry now requires an owner, so the import path reads null as an empty
/// string and skips the entry instead of failing the whole payload.
fn deserialize_null_as_empty<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RoutingRule {
    pub id: String,
    pub name: String,
    pub is_whitelist: bool,
    pub packages: Vec<String>,
    pub template_domains: bool,
    pub template_ips: bool,
    pub preset_apps: bool,
    pub direct_domains: Vec<String>,
    pub domains_is_whitelist: bool,
    pub ip_is_whitelist: bool,
    pub ips: Vec<String>,
}

// The preset ships enabled, so a rule deserialized from an older backup (struct-level
// `#[serde(default)]` falls back to `Self::default()`) must not silently opt out of it.
impl Default for RoutingRule {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            is_whitelist: false,
            packages: Vec::new(),
            template_domains: false,
            template_ips: false,
            preset_apps: true,
            direct_domains: Vec::new(),
            domains_is_whitelist: false,
            ip_is_whitelist: false,
            ips: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PasswordEntry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ip: String,
    pub expires_at: i64,
    pub down_bytes: i64,
    pub up_bytes: i64,
    #[serde(default, skip_serializing)]
    pub last_online: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub ports: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub is_deactivated: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// Numeric Telegram user id for the future bot integration; empty means
    /// "not linked". Additive column: old snapshots read it as empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub telegram_id: String,
    pub dtls_port: u16,
    pub wg_port: u16,
    pub local_port: u16,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub group_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub routing_rule_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sub_uuid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workers: Option<u32>,
    /// Per-client override of the group's token; `resolve` prefers it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
}

pub const DEFAULT_LOCAL_PROXY_PORT: u16 = 45000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalProxyProfile {
    pub id: String,
    pub name: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl LocalProxyProfile {
    pub fn new_id() -> String {
        use rand::RngCore;
        let mut bytes = [0u8; 6];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalProxyState {
    pub active_profile_id: String,
    pub profiles: Vec<LocalProxyProfile>,
}

impl LocalProxyState {
    pub fn normalize(&mut self) {
        for profile in &mut self.profiles {
            if profile.port == 0 {
                profile.port = DEFAULT_LOCAL_PROXY_PORT;
            }
        }
        if !self.active_profile_id.is_empty()
            && !self.profiles.iter().any(|p| p.id == self.active_profile_id)
        {
            self.active_profile_id.clear();
        }
    }

    pub fn active_profile(&self) -> Option<&LocalProxyProfile> {
        if self.active_profile_id.is_empty() {
            return None;
        }
        self.profiles
            .iter()
            .find(|p| p.id == self.active_profile_id)
    }

    pub fn find_profile(&self, id: &str) -> Option<&LocalProxyProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn find_profile_mut(&mut self, id: &str) -> Option<&mut LocalProxyProfile> {
        self.profiles.iter_mut().find(|p| p.id == id)
    }

    pub fn remove_profile(&mut self, id: &str) -> bool {
        let before = self.profiles.len();
        self.profiles.retain(|p| p.id != id);
        if self.active_profile_id == id {
            self.active_profile_id.clear();
        }
        self.profiles.len() < before
    }
}

impl<'de> serde::Deserialize<'de> for LocalProxyState {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if let Some(profiles) = value.get("profiles") {
            let active_profile_id = value
                .get("active_profile_id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let profiles: Vec<LocalProxyProfile> =
                serde_json::from_value(profiles.clone()).unwrap_or_default();
            Ok(Self {
                active_profile_id,
                profiles,
            })
        } else if value.is_object() && value.get("port").is_some() {
            let enabled = value
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let port = value
                .get("port")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_LOCAL_PROXY_PORT as u64) as u16;
            let username = value
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let password = value
                .get("password")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_owned();
            let id = LocalProxyProfile::new_id();
            let profile = LocalProxyProfile {
                id: id.clone(),
                name: format!("SOCKS5 :{port}"),
                port: if port == 0 {
                    DEFAULT_LOCAL_PROXY_PORT
                } else {
                    port
                },
                username,
                password,
            };
            Ok(Self {
                active_profile_id: if enabled { id } else { String::new() },
                profiles: vec![profile],
            })
        } else {
            Ok(Self::default())
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Database {
    pub dns: String,
    #[serde(default)]
    pub dns_provider: String,
    #[serde(default)]
    pub auto_restart_interval_hours: Option<u8>,
    pub admin_id: String,
    pub bot_token: String,
    #[serde(default)]
    pub vk_tokens: BTreeMap<String, VkToken>,
    #[serde(default, alias = "slots")]
    pub passwords: BTreeMap<String, PasswordEntry>,
    pub web_sessions: BTreeMap<String, i64>,
    pub logging_active: Option<bool>,
    #[serde(default)]
    pub local_proxy: LocalProxyState,
    #[serde(default)]
    pub groups: BTreeMap<String, ClientGroup>,
    #[serde(default)]
    pub routing_rules: BTreeMap<String, RoutingRule>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TrafficCounters {
    pub up_bytes: i64,
    pub down_bytes: i64,
    pub last_online: i64,
}

#[derive(Debug, Default)]
pub struct TrafficSnapshot {
    pub passwords: BTreeMap<String, TrafficCounters>,
}

impl TrafficSnapshot {
    fn merge_from(&mut self, mut newer: Self) {
        self.passwords.append(&mut newer.passwords);
    }

    fn is_empty(&self) -> bool {
        self.passwords.is_empty()
    }
}

impl Database {
    pub fn auto_restart_interval_hours(&self) -> u8 {
        self.auto_restart_interval_hours
            .unwrap_or(DEFAULT_AUTO_RESTART_INTERVAL_HOURS)
    }

    pub fn set_auto_restart_interval_hours(&mut self, hours: u8) {
        self.auto_restart_interval_hours = Some(hours);
    }

    pub fn repair_stale_password_bindings(&mut self) -> Vec<String> {
        let mut repairs = Vec::new();
        let mut old_keys: Vec<String> = self.passwords.keys().cloned().collect();
        old_keys.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        for key in old_keys {
            let tag = secret_tag(&key);
            let needs_new_key = key.trim().is_empty();
            let mut entry = self.passwords.remove(&key).unwrap();
            let new_key = if needs_new_key {
                let mut candidate = random_password();
                while self.passwords.contains_key(&candidate) {
                    candidate = random_password();
                }
                repairs.push(format!("password tag={tag} rekeyed"));
                candidate
            } else {
                key.clone()
            };
            if entry.ip.is_empty()
                && let Some(next_ip) = get_next_ip(self)
            {
                entry.ip = next_ip;
                repairs.push(format!("password tag={tag} ip assigned"));
            }
            if entry.sub_uuid.trim().is_empty() {
                entry.sub_uuid = random_uuid_v4();
                repairs.push(format!("password tag={tag} sub_uuid regenerated"));
            }
            self.passwords.insert(new_key, entry);
        }
        repairs
    }

    pub fn resolve_routing_rule<'a>(&'a self, password: &str) -> Option<&'a RoutingRule> {
        if let Some(entry) = self.passwords.get(password) {
            if !entry.routing_rule_id.is_empty()
                && let Some(rule) = self.routing_rules.get(&entry.routing_rule_id)
            {
                return Some(rule);
            }
            if !entry.group_id.is_empty()
                && let Some(group) = self.groups.get(&entry.group_id)
                && !group.routing_rule_id.is_empty()
                && let Some(rule) = self.routing_rules.get(&group.routing_rule_id)
            {
                return Some(rule);
            }
        }
        None
    }

    pub fn resolve_worker_limit(&self, password: &str) -> Option<u32> {
        if let Some(entry) = self.passwords.get(password) {
            if let Some(w) = entry.workers
                && (3..=100).contains(&w)
            {
                return Some(w);
            }
            if !entry.group_id.is_empty()
                && let Some(group) = self.groups.get(&entry.group_id)
                && let Some(w) = group.workers
                && (3..=100).contains(&w)
            {
                return Some(w);
            }
        }
        None
    }
}

#[derive(Clone)]
pub struct DatabasePersistence {
    inner: Arc<DatabasePersistenceInner>,
}

struct DatabasePersistenceInner {
    config_dir: PathBuf,
    state: Mutex<DatabasePersistenceState>,
    queue_ready: Condvar,
    notify: tokio::sync::Notify,
}

#[derive(Default)]
struct DatabasePersistenceState {
    queue: PersistenceQueue,
    last_error: Option<String>,
}

#[derive(Debug)]
enum PersistenceUpdate {
    Snapshot(Box<Database>),
    Traffic(TrafficSnapshot),
}

#[derive(Default)]
struct PersistenceQueue {
    next_revision: u64,
    processed_revision: u64,
    successful_revision: u64,
    pending: VecDeque<(u64, PersistenceUpdate)>,
    worker_running: bool,
}

impl PersistenceQueue {
    fn next_revision(&mut self) -> u64 {
        self.next_revision = self.next_revision.saturating_add(1);
        self.next_revision
    }

    fn submit_snapshot(&mut self, snapshot: Database) -> (u64, bool) {
        let revision = self.next_revision();
        self.pending.clear();
        self.pending
            .push_back((revision, PersistenceUpdate::Snapshot(Box::new(snapshot))));
        let start_worker = !self.worker_running;
        self.worker_running = true;
        (revision, start_worker)
    }

    fn submit_traffic(&mut self, traffic: TrafficSnapshot) -> (u64, bool) {
        let revision = self.next_revision();
        if let Some((pending_revision, PersistenceUpdate::Traffic(pending))) =
            self.pending.back_mut()
        {
            pending.merge_from(traffic);
            *pending_revision = revision;
        } else {
            self.pending
                .push_back((revision, PersistenceUpdate::Traffic(traffic)));
        }
        let start_worker = !self.worker_running;
        self.worker_running = true;
        (revision, start_worker)
    }

    fn take_pending(&mut self) -> Option<(u64, PersistenceUpdate)> {
        self.pending.pop_front()
    }

    fn complete(&mut self, revision: u64, successful: bool) {
        if revision >= self.processed_revision {
            self.processed_revision = revision;
        }
        if successful && revision >= self.successful_revision {
            self.successful_revision = revision;
        }
    }
}

impl DatabasePersistence {
    pub fn new(config_dir: PathBuf) -> Result<Self> {
        let inner = Arc::new(DatabasePersistenceInner {
            config_dir,
            state: Mutex::new(DatabasePersistenceState::default()),
            queue_ready: Condvar::new(),
            notify: tokio::sync::Notify::new(),
        });
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("csqtt-db-writer".to_owned())
            .spawn(move || database_persistence_worker(worker))
            .context("start database persistence worker")?;
        Ok(Self { inner })
    }

    pub fn submit(&self, snapshot: Database) -> u64 {
        let (revision, _) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.queue.submit_snapshot(snapshot)
        };
        self.inner.queue_ready.notify_one();
        revision
    }

    pub fn submit_traffic(&self, traffic: TrafficSnapshot) -> u64 {
        if traffic.is_empty() {
            return 0;
        }
        let (revision, _) = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.queue.submit_traffic(traffic)
        };
        self.inner.queue_ready.notify_one();
        revision
    }

    #[cfg(test)]
    pub fn next_revision_for_test(&self) -> u64 {
        self.inner
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .queue
            .next_revision
    }

    pub async fn wait(&self, revision: u64) -> Result<()> {
        loop {
            let notified = self.inner.notify.notified();
            let outcome = {
                let state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.queue.successful_revision >= revision {
                    Some(Ok(()))
                } else if state.queue.processed_revision >= revision {
                    Some(Err(anyhow::anyhow!(
                        "{}",
                        state
                            .last_error
                            .as_deref()
                            .unwrap_or("database persistence failed")
                    )))
                } else {
                    None
                }
            };
            if let Some(outcome) = outcome {
                return outcome;
            }
            notified.await;
        }
    }
}

fn database_persistence_worker(inner: Arc<DatabasePersistenceInner>) {
    let mut connection = None;
    loop {
        let (revision, update) = {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while state.queue.pending.is_empty() {
                state = inner
                    .queue_ready
                    .wait(state)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            state.queue.take_pending().expect("pending database update")
        };
        let result = persist_database_update(&inner.config_dir, &mut connection, update);
        let error = result.err().map(|error| format!("{error:#}"));
        if error.is_some() {
            connection = None;
        }
        {
            let mut state = inner
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            state.queue.complete(revision, error.is_none());
            if let Some(error) = error {
                state.last_error = Some(error);
            } else if state.queue.successful_revision >= revision {
                state.last_error = None;
            }
        }
        inner.notify.notify_waiters();
    }
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

static CACHED_NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[inline(always)]
pub fn cached_now() -> u64 {
    let cached = CACHED_NOW.load(std::sync::atomic::Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    refresh_cached_now()
}

pub fn refresh_cached_now() -> u64 {
    let ts = now() as u64;
    CACHED_NOW.store(ts, std::sync::atomic::Ordering::Relaxed);
    ts
}

pub fn random_password() -> String {
    let mut out = String::with_capacity(PASSWORD_LEN);
    let mut byte = [0u8; 1];
    while out.len() < PASSWORD_LEN {
        OsRng.fill_bytes(&mut byte);
        let value = usize::from(byte[0]);
        if value < 256 - 256 % PASS_CHARS.len() {
            out.push(PASS_CHARS[value % PASS_CHARS.len()] as char);
        }
    }
    out
}

pub fn secret_eq(left: &str, right: &str) -> bool {
    bool::from(left.as_bytes().ct_eq(right.as_bytes()))
}

pub fn secret_tag(secret: &str) -> String {
    Sha256::digest(secret.as_bytes())[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn random_token(size: usize) -> String {
    let mut data = vec![0u8; size];
    OsRng.fill_bytes(&mut data);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(data)
}

pub fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

pub fn generate_unique_client_name<I, S>(existing_names: I) -> String
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let set: std::collections::HashSet<String> = existing_names
        .into_iter()
        .map(|s| s.as_ref().trim().to_lowercase())
        .collect();
    for _ in 0..1000 {
        let mut b = [0u8; 2];
        OsRng.fill_bytes(&mut b);
        let num = 100 + (u16::from_le_bytes(b) % 900);
        let candidate = format!("Клиент{num}");
        if !set.contains(&candidate.to_lowercase()) {
            return candidate;
        }
    }
    let mut b = [0u8; 4];
    OsRng.fill_bytes(&mut b);
    let num = 1000 + (u32::from_le_bytes(b) % 900000);
    format!("Клиент{num}")
}

pub fn is_client_name_taken<I, S>(existing_names: I, new_name: &str) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let norm = new_name.trim().to_lowercase();
    if norm.is_empty() {
        return false;
    }
    existing_names
        .into_iter()
        .any(|s| s.as_ref().trim().to_lowercase() == norm)
}

pub fn existing_client_names_in_scope(
    db: &Database,
    group_id: &str,
    exclude_password: Option<&str>,
) -> Vec<String> {
    let gid = group_id.trim();
    db.passwords
        .iter()
        .filter_map(|(pass, entry)| {
            if Some(pass.as_str()) == exclude_password {
                return None;
            }
            if entry.group_id.trim() == gid {
                Some(entry.name.clone())
            } else {
                None
            }
        })
        .collect()
}

pub fn derive_wrap_key(password: &str) -> Result<[u8; 32]> {
    if password.is_empty() {
        bail!("empty password");
    }
    let hk = Hkdf::<Sha256>::new(Some(b"CSQTT-WRAP-v1"), password.as_bytes());
    let mut key = [0u8; 32];
    hk.expand(b"rtp-obfs/chacha20poly1305", &mut key)
        .map_err(|_| anyhow::anyhow!("HKDF expansion failed"))?;
    Ok(key)
}

pub fn is_expired(entry: &PasswordEntry) -> bool {
    entry.expires_at != 0 && now() > entry.expires_at
}

pub const SCHEMA_VERSION: i64 = 4;

// The address an IMPORTED client gets: its own only when it is in this server's pool and no client already has it —
// an export merged into a server with clients (or two clients of one export on one address) gave two clients one
// tunnel address, and each broke the other's traffic. Clients are inserted one by one, so earlier ones in the same
// import count as taken.
// Is `ip` an address of this server's client pool (.2–.250 of 10.66.67.0/24, as get_next_ip hands out)? One from
// elsewhere — another server's export, a store copied between servers — is not a usable address here.
pub fn ip_in_pool(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|a| a.octets()[..3] == [10, 66, 67] && (2..=250).contains(&a.octets()[3]))
}

pub fn import_ip(db: &Database, ip: &str) -> String {
    if ip_in_pool(ip) && !db.passwords.values().any(|entry| entry.ip == ip) {
        return ip.to_owned();
    }
    get_next_ip(db).unwrap_or_default()
}

pub fn get_next_ip(db: &Database) -> Option<String> {
    let mut buf = String::with_capacity(16);
    for i in 2..=250u8 {
        buf.clear();
        use std::fmt::Write;
        let _ = write!(buf, "10.66.67.{i}");
        let is_used = db.passwords.values().any(|d| d.ip == buf);
        if !is_used {
            return Some(buf);
        }
    }
    None
}

pub fn resolve_session_ip(db: &Database, session_password: &str) -> Option<String> {
    db.passwords.get(session_password).and_then(|entry| {
        if !entry.ip.is_empty() {
            Some(entry.ip.clone())
        } else {
            None
        }
    })
}

const DATABASE_FILE: &str = "csqtt.db";
/// JSON databases written by releases older than the SQLite schema. They are
/// never imported any more, but startup must not silently start over while one
/// is still around.
const RETIRED_DATABASE_FILES: [&str; 2] = ["passwords.json", "passwords.json.imported"];

const DATABASE_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS passwords (
    password       TEXT PRIMARY KEY,
    ip             TEXT    NOT NULL DEFAULT '',
    expires_at     INTEGER NOT NULL DEFAULT 0,
    down_bytes     INTEGER NOT NULL DEFAULT 0,
    up_bytes       INTEGER NOT NULL DEFAULT 0,
    last_online    INTEGER NOT NULL DEFAULT 0,
    ports          TEXT    NOT NULL DEFAULT '',
    is_deactivated INTEGER NOT NULL DEFAULT 0,
    name           TEXT    NOT NULL DEFAULT '',
    telegram_id    TEXT    NOT NULL DEFAULT '',
    dtls_port      INTEGER NOT NULL DEFAULT 0,
    wg_port        INTEGER NOT NULL DEFAULT 0,
    local_port     INTEGER NOT NULL DEFAULT 0,
    group_id       TEXT    NOT NULL DEFAULT '',
    routing_rule_id TEXT   NOT NULL DEFAULT '',
    sub_uuid       TEXT    NOT NULL DEFAULT '',
    workers        INTEGER,
    token_id       TEXT
);
CREATE TABLE IF NOT EXISTS local_proxy_profiles (
    id         TEXT PRIMARY KEY,
    sort_order INTEGER NOT NULL,
    name       TEXT    NOT NULL,
    port       INTEGER NOT NULL,
    username   TEXT    NOT NULL DEFAULT '',
    password   TEXT    NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS local_proxy_state (
    id                INTEGER PRIMARY KEY CHECK (id = 1),
    active_profile_id TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS client_groups (
    id              TEXT PRIMARY KEY,
    name            TEXT NOT NULL,
    routing_rule_id TEXT NOT NULL DEFAULT '',
    sub_uuid        TEXT NOT NULL DEFAULT '',
    workers         INTEGER,
    vk_token        TEXT,
    vk_token_user_id TEXT,
    token_id        TEXT
);
CREATE TABLE IF NOT EXISTS vk_tokens (
    id      TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    token   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS routing_rules (
    id                   TEXT PRIMARY KEY,
    name                 TEXT NOT NULL,
    is_whitelist         INTEGER NOT NULL DEFAULT 0,
    packages_json        TEXT NOT NULL DEFAULT '[]',
    template_domains     INTEGER NOT NULL DEFAULT 0,
    template_ips         INTEGER NOT NULL DEFAULT 0,
    preset_apps          INTEGER NOT NULL DEFAULT 1,
    direct_domains       TEXT NOT NULL DEFAULT '[]',
    domains_is_whitelist INTEGER NOT NULL DEFAULT 0,
    ip_is_whitelist      INTEGER NOT NULL DEFAULT 0,
    ips_json             TEXT NOT NULL DEFAULT '[]'
);
";

fn open_read_only(path: &Path) -> Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("open {} read-only", path.display()))
}

fn table_exists(connection: &Connection, table: &str) -> Result<bool> {
    let count: i64 = connection
        .query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )
        .with_context(|| format!("check table {table}"))?;
    Ok(count > 0)
}

fn meta_value(connection: &Connection, key: &str) -> Result<Option<String>> {
    connection
        .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()
        .with_context(|| format!("read meta {key}"))
}

fn open_database_connection(config_dir: &Path) -> Result<Connection> {
    fs::create_dir_all(config_dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(config_dir, fs::Permissions::from_mode(0o700))?;
    }
    let path = config_dir.join(DATABASE_FILE);
    let connection = Connection::open(&path).with_context(|| format!("open {}", path.display()))?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .context("enable WAL journal mode")?;
    connection
        .pragma_update(None, "synchronous", "FULL")
        .context("set synchronous FULL")?;
    connection
        .execute_batch(DATABASE_SCHEMA)
        .with_context(|| format!("schema {}", path.display()))?;
    // Task 7 retired the single-row `counters` table: the owner is an ordinary
    // client now. Drop it here so existing databases lose it exactly once.
    connection
        .execute_batch("DROP TABLE IF EXISTS counters")
        .with_context(|| format!("drop retired counters table in {}", path.display()))?;
    ensure_password_columns(&connection)?;
    ensure_routing_rule_columns(&connection)?;
    ensure_client_group_columns(&connection)?;
    ensure_vk_registry(&connection)?;
    ensure_vk_registry_schema(&connection)?;
    Ok(connection)
}

fn ensure_client_group_columns(connection: &Connection) -> Result<()> {
    let mut statement = connection
        .prepare("PRAGMA table_info(client_groups)")
        .context("prepare client_groups schema check")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .context("read client_groups schema")?
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("collect client_groups schema")?;
    if !columns.iter().any(|column| column == "workers") {
        connection
            .execute("ALTER TABLE client_groups ADD COLUMN workers INTEGER", [])
            .context("add workers column")?;
    }
    if !columns.iter().any(|column| column == "vk_token") {
        connection
            .execute("ALTER TABLE client_groups ADD COLUMN vk_token TEXT", [])
            .context("add vk_token column")?;
    }
    if !columns.iter().any(|column| column == "vk_token_user_id") {
        connection
            .execute(
                "ALTER TABLE client_groups ADD COLUMN vk_token_user_id TEXT",
                [],
            )
            .context("add vk_token_user_id column")?;
    }
    Ok(())
}

fn ensure_vk_registry(connection: &Connection) -> Result<()> {
    if meta_value(connection, "vk_registry_migrated")?.as_deref() == Some("1") {
        return Ok(());
    }
    let transaction = connection
        .unchecked_transaction()
        .context("begin vk registry transaction")?;
    transaction
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS vk_tokens (
                id      TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                token   TEXT NOT NULL
            );",
        )
        .context("create vk_tokens table")?;
    ensure_column(&transaction, "passwords", "token_id", "TEXT")?;
    ensure_column(&transaction, "client_groups", "token_id", "TEXT")?;

    let global_token = meta_value(&transaction, "vk_access_token")?.unwrap_or_default();
    let global_user_id = meta_value(&transaction, "vk_access_token_user_id")?.unwrap_or_default();
    let global_token = global_token.trim();
    let global_user_id = normalize_optional_vk_user_id(&global_user_id);

    let mut entries: Vec<VkToken> = Vec::new();
    let mut ownerless_legacy = 0usize;
    let global_id = match (global_token.is_empty(), global_user_id.as_deref()) {
        (false, Some(user_id)) => Some(vk_migration_entry(&mut entries, global_token, user_id)),
        (false, None) => {
            ownerless_legacy += 1;
            None
        }
        (true, _) => None,
    };

    let mut group_tokens: Vec<(String, String)> = Vec::new();
    let mut group_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
    {
        let mut select = transaction
            .prepare("SELECT id, vk_token, vk_token_user_id FROM client_groups")
            .context("prepare legacy group token select")?;
        let mut rows = select.query([]).context("read legacy group tokens")?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0).context("read legacy group id")?;
            group_ids.insert(id.clone());
            let token: Option<String> = row.get(1).ok().flatten();
            let user_id: Option<String> = row.get(2).ok().flatten();
            let token = token.unwrap_or_default();
            let token = token.trim();
            let assigned = if token.is_empty() {
                global_id.clone()
            } else {
                match normalize_optional_vk_user_id(user_id.as_deref().unwrap_or_default()) {
                    Some(user_id) => Some(vk_migration_entry(&mut entries, token, &user_id)),
                    None => {
                        ownerless_legacy += 1;
                        None
                    }
                }
            };
            if let Some(token_id) = assigned {
                group_tokens.push((id, token_id));
            }
        }
    }
    if ownerless_legacy > 0 {
        bail!(
            "в legacy-базе {ownerless_legacy} VK-токенов без корректного user id: \
             обновитесь до 2.5.4, заполните user id в панели и повторите обновление"
        );
    }
    let mut client_tokens: Vec<(String, String)> = Vec::new();
    if let Some(global_id) = global_id.as_deref() {
        let mut select = transaction
            .prepare("SELECT password, group_id FROM passwords")
            .context("prepare legacy client group select")?;
        let mut rows = select.query([]).context("read legacy client groups")?;
        while let Some(row) = rows.next()? {
            let password: String = row.get(0).context("read legacy client password")?;
            let group_id: String = row.get(1).unwrap_or_default();
            if group_id.trim().is_empty() || !group_ids.contains(group_id.trim()) {
                client_tokens.push((password, global_id.to_owned()));
            }
        }
    }
    {
        let mut insert = transaction
            .prepare("INSERT INTO vk_tokens (id, user_id, token) VALUES (?1, ?2, ?3)")
            .context("prepare vk_tokens migration insert")?;
        for entry in &entries {
            insert
                .execute(rusqlite::params![entry.id, entry.user_id, entry.token])
                .context("write migrated vk token")?;
        }
    }
    for (id, token_id) in &group_tokens {
        transaction
            .execute(
                "UPDATE client_groups SET token_id = ?2 WHERE id = ?1",
                rusqlite::params![id, token_id],
            )
            .with_context(|| format!("assign migrated token to group {id}"))?;
    }
    for (password, token_id) in &client_tokens {
        transaction
            .execute(
                "UPDATE passwords SET token_id = ?2 WHERE password = ?1",
                rusqlite::params![password, token_id],
            )
            .with_context(|| format!("assign migrated token to client {}", secret_tag(password)))?;
    }
    let schema_version = SCHEMA_VERSION.to_string();
    for (key, value) in [
        ("vk_registry_migrated", "1"),
        ("schema_version", schema_version.as_str()),
    ] {
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![key, value],
            )
            .context("write vk registry migration marker")?;
    }
    transaction
        .commit()
        .context("commit vk registry transaction")?;
    Ok(())
}

/// Upgrades a schema-3 `vk_tokens` table (which still had `label`) to the
/// schema-4 shape. The guard is the actual table shape, so the rebuild is
/// idempotent and a snapshot save cannot stamp schema 4 over the old table.
fn ensure_vk_registry_schema(connection: &Connection) -> Result<()> {
    let has_label = {
        let mut statement = connection
            .prepare("PRAGMA table_info(vk_tokens)")
            .context("prepare vk_tokens schema check")?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))
            .context("read vk_tokens schema")?
            .collect::<std::result::Result<Vec<_>, _>>()
            .context("collect vk_tokens schema")?;
        columns.iter().any(|column| column == "label")
    };
    if !has_label {
        return Ok(());
    }
    let transaction = connection
        .unchecked_transaction()
        .context("begin vk registry schema transaction")?;
    let invalid_owner: i64 = transaction
        .query_row(
            "SELECT COUNT(*) FROM vk_tokens
             WHERE user_id IS NULL
                OR TRIM(user_id) = ''
                OR LENGTH(TRIM(user_id)) > 20
                OR TRIM(user_id) GLOB '*[^0-9]*'",
            [],
            |row| row.get(0),
        )
        .context("count vk tokens without a valid user id")?;
    if invalid_owner > 0 {
        bail!(
            "в реестре VK-токенов {invalid_owner} записей без корректного user id: \
             заполните их на версии 2.5.4 или удалите эти записи из vk_tokens и \
             повторите обновление"
        );
    }
    transaction
        .execute_batch(
            "DROP TABLE IF EXISTS vk_tokens_v4;
            CREATE TABLE vk_tokens_v4 (
                id      TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                token   TEXT NOT NULL
            );
            INSERT INTO vk_tokens_v4 (id, user_id, token)
                SELECT id, TRIM(user_id), token FROM vk_tokens;
            DROP TABLE vk_tokens;
            ALTER TABLE vk_tokens_v4 RENAME TO vk_tokens;",
        )
        .context("rebuild vk_tokens without label")?;
    let schema_version = SCHEMA_VERSION.to_string();
    transaction
        .execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![schema_version],
        )
        .context("write schema version after vk registry rebuild")?;
    transaction
        .commit()
        .context("commit vk registry schema transaction")?;
    Ok(())
}

fn ensure_column(
    connection: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut statement = connection
        .prepare(&format!("PRAGMA table_info({table})"))
        .with_context(|| format!("prepare {table} schema check"))?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .with_context(|| format!("read {table} schema"))?
        .collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("collect {table} schema"))?;
    if !columns.iter().any(|existing| existing == column) {
        connection
            .execute(
                &format!("ALTER TABLE {table} ADD COLUMN {column} {definition}"),
                [],
            )
            .with_context(|| format!("add {table}.{column} column"))?;
    }
    Ok(())
}

/// Legacy v2 fields and imports may carry an empty or malformed owner. The
/// registry only accepts 1–20 digits, so anything else is treated as "not set"
/// and the caller skips that credential instead of creating an ownerless entry.
pub(crate) fn normalize_optional_vk_user_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()
        && trimmed.len() <= 20
        && trimmed.bytes().all(|byte| byte.is_ascii_digit()))
    .then(|| trimmed.to_owned())
}

fn vk_migration_entry(entries: &mut Vec<VkToken>, token: &str, user_id: &str) -> String {
    if let Some(existing) = entries
        .iter()
        .find(|entry| entry.token == token && entry.user_id == user_id)
    {
        return existing.id.clone();
    }
    let mut id = format!("vkt_{}", random_token(8));
    while entries.iter().any(|entry| entry.id == id) {
        id = format!("vkt_{}", random_token(8));
    }
    entries.push(VkToken {
        id: id.clone(),
        user_id: user_id.to_owned(),
        token: token.to_owned(),
    });
    id
}

fn ensure_routing_rule_columns(connection: &Connection) -> Result<()> {
    let mut statement = connection
        .prepare("PRAGMA table_info(routing_rules)")
        .context("prepare routing_rules schema check")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .context("read routing_rules schema")?
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("collect routing_rules schema")?;
    if !columns
        .iter()
        .any(|column| column == "domains_is_whitelist")
    {
        connection
            .execute(
                "ALTER TABLE routing_rules ADD COLUMN domains_is_whitelist INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .context("add domains_is_whitelist column")?;
    }
    if !columns.iter().any(|column| column == "ip_is_whitelist") {
        connection
            .execute(
                "ALTER TABLE routing_rules ADD COLUMN ip_is_whitelist INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .context("add ip_is_whitelist column")?;
    }
    if !columns.iter().any(|column| column == "ips_json") {
        connection
            .execute(
                "ALTER TABLE routing_rules ADD COLUMN ips_json TEXT NOT NULL DEFAULT '[]'",
                [],
            )
            .context("add ips_json column")?;
    }
    if !columns.iter().any(|column| column == "preset_apps") {
        connection
            .execute(
                "ALTER TABLE routing_rules ADD COLUMN preset_apps INTEGER NOT NULL DEFAULT 1",
                [],
            )
            .context("add preset_apps column")?;
    }
    if !columns.iter().any(|column| column == "template_ips") {
        connection
            .execute(
                "ALTER TABLE routing_rules ADD COLUMN template_ips INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .context("add template_ips column")?;
    }
    Ok(())
}

fn ensure_password_columns(connection: &Connection) -> Result<()> {
    let mut statement = connection
        .prepare("PRAGMA table_info(passwords)")
        .context("prepare password schema check")?;
    let columns = statement
        .query_map([], |row| row.get::<_, String>(1))
        .context("read password schema")?
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("collect password schema")?;
    if !columns.iter().any(|column| column == "ip") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN ip TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("add ip column")?;
    }
    if !columns.iter().any(|column| column == "group_id") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN group_id TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("add group_id column")?;
    }
    if !columns.iter().any(|column| column == "routing_rule_id") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN routing_rule_id TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("add routing_rule_id column")?;
    }
    if !columns.iter().any(|column| column == "sub_uuid") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN sub_uuid TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("add sub_uuid column")?;
    }
    if !columns.iter().any(|column| column == "workers") {
        connection
            .execute("ALTER TABLE passwords ADD COLUMN workers INTEGER", [])
            .context("add workers column")?;
    }
    if !columns.iter().any(|column| column == "last_online") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN last_online INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .context("add last_online column")?;
    }
    if !columns.iter().any(|column| column == "telegram_id") {
        connection
            .execute(
                "ALTER TABLE passwords ADD COLUMN telegram_id TEXT NOT NULL DEFAULT ''",
                [],
            )
            .context("add telegram_id column")?;
    }
    Ok(())
}

fn existing_row_keys(transaction: &rusqlite::Transaction<'_>, select: &str) -> Result<Vec<String>> {
    let mut statement = transaction
        .prepare(select)
        .with_context(|| format!("prepare {select}"))?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .with_context(|| format!("query {select}"))?;
    rows.collect::<std::result::Result<Vec<_>, _>>()
        .with_context(|| format!("read {select}"))
}

fn write_database_snapshot(connection: &mut Connection, db: &Database) -> Result<()> {
    let transaction = connection
        .transaction()
        .context("begin database transaction")?;
    let auto_restart_interval_hours = db.auto_restart_interval_hours().to_string();
    let schema_version = SCHEMA_VERSION.to_string();
    for (key, value) in [
        ("schema_version", schema_version.as_str()),
        ("dns", db.dns.as_str()),
        ("dns_provider", db.dns_provider.as_str()),
        (
            "auto_restart_interval_hours",
            auto_restart_interval_hours.as_str(),
        ),
        ("admin_id", db.admin_id.as_str()),
        ("bot_token", db.bot_token.as_str()),
    ] {
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![key, value],
            )
            .context("write meta")?;
    }
    if let Some(active) = db.logging_active {
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ('logging_active', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![if active { "1" } else { "0" }],
            )
            .context("write logging_active")?;
    } else {
        transaction
            .execute("DELETE FROM meta WHERE key = 'logging_active'", [])
            .context("clear logging_active")?;
    }
    for password in existing_row_keys(&transaction, "SELECT password FROM passwords")? {
        if !db.passwords.contains_key(&password) {
            transaction
                .execute(
                    "DELETE FROM passwords WHERE password = ?1",
                    rusqlite::params![password],
                )
                .with_context(|| format!("remove password {}", secret_tag(&password)))?;
        }
    }
    for group_id in existing_row_keys(&transaction, "SELECT id FROM client_groups")? {
        if !db.groups.contains_key(&group_id) {
            transaction
                .execute(
                    "DELETE FROM client_groups WHERE id = ?1",
                    rusqlite::params![group_id],
                )
                .with_context(|| format!("remove group {group_id}"))?;
        }
    }
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO client_groups (id, name, routing_rule_id, workers, token_id)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    routing_rule_id = excluded.routing_rule_id,
                    workers = excluded.workers,
                    token_id = excluded.token_id",
            )
            .context("prepare client_groups insert")?;
        for group in db.groups.values() {
            insert
                .execute(rusqlite::params![
                    group.id,
                    group.name,
                    group.routing_rule_id,
                    group.workers.map(|w| w as i64),
                    group.token_id.as_deref(),
                ])
                .with_context(|| format!("write group {}", group.id))?;
        }
    }
    for token_id in existing_row_keys(&transaction, "SELECT id FROM vk_tokens")? {
        if !db.vk_tokens.contains_key(&token_id) {
            transaction
                .execute(
                    "DELETE FROM vk_tokens WHERE id = ?1",
                    rusqlite::params![token_id],
                )
                .with_context(|| format!("remove vk token {token_id}"))?;
        }
    }
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO vk_tokens (id, user_id, token)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(id) DO UPDATE SET
                    user_id = excluded.user_id,
                    token = excluded.token",
            )
            .context("prepare vk_tokens insert")?;
        for token in db.vk_tokens.values() {
            insert
                .execute(rusqlite::params![token.id, token.user_id, token.token])
                .with_context(|| format!("write vk token {}", token.id))?;
        }
    }
    for rule_id in existing_row_keys(&transaction, "SELECT id FROM routing_rules")? {
        if !db.routing_rules.contains_key(&rule_id) {
            transaction
                .execute(
                    "DELETE FROM routing_rules WHERE id = ?1",
                    rusqlite::params![rule_id],
                )
                .with_context(|| format!("remove routing rule {rule_id}"))?;
        }
    }
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO routing_rules (
                    id, name, is_whitelist, packages_json, template_domains, template_ips,
                    direct_domains, domains_is_whitelist, ip_is_whitelist, ips_json, preset_apps
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(id) DO UPDATE SET
                    name = excluded.name,
                    is_whitelist = excluded.is_whitelist,
                    packages_json = excluded.packages_json,
                    template_domains = excluded.template_domains,
                    template_ips = excluded.template_ips,
                    direct_domains = excluded.direct_domains,
                    domains_is_whitelist = excluded.domains_is_whitelist,
                    ip_is_whitelist = excluded.ip_is_whitelist,
                    ips_json = excluded.ips_json,
                    preset_apps = excluded.preset_apps",
            )
            .context("prepare routing_rules insert")?;
        for rule in db.routing_rules.values() {
            let pkgs = serde_json::to_string(&rule.packages).unwrap_or_else(|_| "[]".to_string());
            let domains =
                serde_json::to_string(&rule.direct_domains).unwrap_or_else(|_| "[]".to_string());
            let ips = serde_json::to_string(&rule.ips).unwrap_or_else(|_| "[]".to_string());
            insert
                .execute(rusqlite::params![
                    rule.id,
                    rule.name,
                    i64::from(rule.is_whitelist),
                    pkgs,
                    i64::from(rule.template_domains),
                    i64::from(rule.template_ips),
                    domains,
                    i64::from(rule.domains_is_whitelist),
                    i64::from(rule.ip_is_whitelist),
                    ips,
                    i64::from(rule.preset_apps),
                ])
                .with_context(|| format!("write routing rule {}", rule.id))?;
        }
    }
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO passwords (
                    password, ip, expires_at, down_bytes, up_bytes,
                    ports, is_deactivated, name,
                    dtls_port, wg_port, local_port, group_id, routing_rule_id, sub_uuid, workers,
                    last_online, token_id, telegram_id
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                ON CONFLICT(password) DO UPDATE SET
                    ip = excluded.ip,
                    expires_at = excluded.expires_at,
                    down_bytes = excluded.down_bytes,
                    up_bytes = excluded.up_bytes,
                    last_online = MAX(passwords.last_online, excluded.last_online),
                    ports = excluded.ports,
                    is_deactivated = excluded.is_deactivated,
                    name = excluded.name,
                    dtls_port = excluded.dtls_port,
                    wg_port = excluded.wg_port,
                    local_port = excluded.local_port,
                    group_id = excluded.group_id,
                    routing_rule_id = excluded.routing_rule_id,
                    sub_uuid = excluded.sub_uuid,
                    workers = excluded.workers,
                    token_id = excluded.token_id,
                    telegram_id = excluded.telegram_id",
            )
            .context("prepare passwords insert")?;
        for (password, entry) in &db.passwords {
            insert
                .execute(rusqlite::params![
                    password,
                    entry.ip,
                    entry.expires_at,
                    entry.down_bytes,
                    entry.up_bytes,
                    entry.ports,
                    i64::from(entry.is_deactivated),
                    entry.name,
                    entry.dtls_port,
                    entry.wg_port,
                    entry.local_port,
                    entry.group_id,
                    entry.routing_rule_id,
                    entry.sub_uuid,
                    entry.workers.map(|w| w as i64),
                    entry.last_online,
                    entry.token_id.as_deref(),
                    entry.telegram_id,
                ])
                .with_context(|| format!("write password {}", secret_tag(password)))?;
        }
    }
    for profile_id in existing_row_keys(&transaction, "SELECT id FROM local_proxy_profiles")? {
        if !db
            .local_proxy
            .profiles
            .iter()
            .any(|profile| profile.id == profile_id)
        {
            transaction
                .execute(
                    "DELETE FROM local_proxy_profiles WHERE id = ?1",
                    rusqlite::params![profile_id],
                )
                .with_context(|| format!("remove local proxy profile {profile_id}"))?;
        }
    }
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO local_proxy_profiles (id, sort_order, name, port, username, password)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(id) DO UPDATE SET
                    sort_order = excluded.sort_order,
                    name = excluded.name,
                    port = excluded.port,
                    username = excluded.username,
                    password = excluded.password",
            )
            .context("prepare local proxy profiles insert")?;
        for (sort_order, profile) in db.local_proxy.profiles.iter().enumerate() {
            insert
                .execute(rusqlite::params![
                    profile.id,
                    sort_order as i64,
                    profile.name,
                    profile.port,
                    profile.username,
                    profile.password,
                ])
                .context("write local proxy profile")?;
        }
    }
    transaction
        .execute(
            "INSERT INTO local_proxy_state (id, active_profile_id) VALUES (1, ?1)
             ON CONFLICT(id) DO UPDATE SET active_profile_id = excluded.active_profile_id",
            rusqlite::params![db.local_proxy.active_profile_id],
        )
        .context("write local proxy state")?;
    transaction
        .commit()
        .context("commit database transaction")?;
    Ok(())
}

fn read_database_snapshot(config_dir: &Path) -> Result<Database> {
    let connection = open_database_connection(config_dir)?;
    let mut db = Database::default();
    {
        let mut meta = connection
            .prepare("SELECT key, value FROM meta")
            .context("prepare meta select")?;
        let mut rows = meta.query([]).context("read meta")?;
        while let Some(row) = rows.next()? {
            let key: String = row.get(0).context("read meta key")?;
            let value: String = row.get(1).context("read meta value")?;
            match key.as_str() {
                "dns" => db.dns = value,
                "dns_provider" => db.dns_provider = value,
                "auto_restart_interval_hours" => {
                    if let Ok(hours) = value.parse::<u8>() {
                        db.auto_restart_interval_hours = Some(hours);
                    }
                }
                "admin_id" => db.admin_id = value,
                "bot_token" => db.bot_token = value,
                "logging_active" => db.logging_active = Some(value == "1"),
                _ => {}
            }
        }
    }
    {
        let mut select = connection
            .prepare(
                "SELECT password, ip, expires_at, down_bytes, up_bytes,
                        ports, is_deactivated, name,
                        dtls_port, wg_port, local_port, group_id, routing_rule_id, sub_uuid, workers,
                        last_online, token_id, telegram_id
                 FROM passwords",
            )
            .context("prepare passwords select")?;
        let mut rows = select.query([]).context("read passwords")?;
        while let Some(row) = rows.next()? {
            let password: String = row.get(0).context("read password key")?;
            let ip: String = row.get(1).unwrap_or_default();
            let sub_uuid: String = row.get(13).unwrap_or_default();
            let workers: Option<u32> = row
                .get::<_, Option<i64>>(14)
                .ok()
                .flatten()
                .and_then(|w| (3..=100).contains(&w).then_some(w as u32));
            let entry = PasswordEntry {
                ip,
                expires_at: row.get(2).context("read password expires_at")?,
                down_bytes: row.get(3).context("read password down_bytes")?,
                up_bytes: row.get(4).context("read password up_bytes")?,
                last_online: row.get::<_, i64>(15).unwrap_or(0),
                ports: row.get(5).context("read password ports")?,
                is_deactivated: row
                    .get::<_, i64>(6)
                    .context("read password is_deactivated")?
                    != 0,
                name: row.get(7).context("read password name")?,
                dtls_port: row.get(8).context("read password dtls_port")?,
                wg_port: row.get(9).context("read password wg_port")?,
                local_port: row.get(10).context("read password local_port")?,
                group_id: row.get(11).unwrap_or_default(),
                routing_rule_id: row.get(12).unwrap_or_default(),
                sub_uuid,
                workers,
                token_id: row.get::<_, Option<String>>(16).ok().flatten(),
                telegram_id: row.get::<_, String>(17).unwrap_or_default(),
            };
            db.passwords.insert(password, entry);
        }
        let mut names_by_group: std::collections::HashMap<
            String,
            std::collections::HashSet<String>,
        > = std::collections::HashMap::new();
        for entry in db.passwords.values_mut() {
            let group_key = entry.group_id.trim().to_string();
            let group_names = names_by_group.entry(group_key).or_default();
            let trimmed = entry.name.trim();
            if trimmed.is_empty() || group_names.contains(&trimmed.to_lowercase()) {
                let new_name = generate_unique_client_name(group_names.iter().map(|s| s.as_str()));
                group_names.insert(new_name.to_lowercase());
                entry.name = new_name;
            } else {
                group_names.insert(trimmed.to_lowercase());
                entry.name = trimmed.to_string();
            }
        }
    }
    {
        let mut select = connection
            .prepare("SELECT id, name, routing_rule_id, workers, token_id FROM client_groups")
            .context("prepare client_groups select")?;
        let mut rows = select.query([]).context("read client_groups")?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0).context("read group id")?;
            let name: String = row.get(1).context("read group name")?;
            let routing_rule_id: String = row.get(2).unwrap_or_default();
            let workers: Option<u32> = row
                .get::<_, Option<i64>>(3)
                .ok()
                .flatten()
                .and_then(|w| (3..=100).contains(&w).then_some(w as u32));
            let token_id: Option<String> = row.get(4).ok().flatten();
            db.groups.insert(
                id.clone(),
                ClientGroup {
                    id,
                    name,
                    routing_rule_id,
                    workers,
                    token_id,
                },
            );
        }
    }
    {
        let mut select = connection
            .prepare("SELECT id, user_id, token FROM vk_tokens")
            .context("prepare vk_tokens select")?;
        let mut rows = select.query([]).context("read vk_tokens")?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0).context("read vk token id")?;
            db.vk_tokens.insert(
                id.clone(),
                VkToken {
                    id,
                    user_id: row.get(1).unwrap_or_default(),
                    token: row.get(2).unwrap_or_default(),
                },
            );
        }
    }
    {
        let mut select = connection
            .prepare(
                "SELECT id, name, is_whitelist, packages_json, template_domains, direct_domains,
                        domains_is_whitelist, ip_is_whitelist, ips_json, preset_apps, template_ips
                 FROM routing_rules",
            )
            .context("prepare routing_rules select")?;
        let mut rows = select.query([]).context("read routing_rules")?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0).context("read rule id")?;
            let name: String = row.get(1).context("read rule name")?;
            let is_whitelist: bool = row.get::<_, i64>(2).context("read rule is_whitelist")? != 0;
            let pkgs_str: String = row.get(3).unwrap_or_default();
            let template_domains: bool = row.get::<_, i64>(4).unwrap_or(0) != 0;
            let domains_str: String = row.get(5).unwrap_or_default();
            let domains_is_whitelist: bool = row.get::<_, i64>(6).unwrap_or(0) != 0;
            let ip_is_whitelist: bool = row.get::<_, i64>(7).unwrap_or(0) != 0;
            let ips_str: String = row.get(8).unwrap_or_default();
            let preset_apps: bool = row.get::<_, i64>(9).unwrap_or(1) != 0;
            let template_ips: bool = row.get::<_, i64>(10).unwrap_or(0) != 0;
            let packages: Vec<String> = serde_json::from_str(&pkgs_str).unwrap_or_default();
            let direct_domains: Vec<String> =
                serde_json::from_str(&domains_str).unwrap_or_default();
            let ips: Vec<String> = serde_json::from_str(&ips_str).unwrap_or_default();
            db.routing_rules.insert(
                id.clone(),
                RoutingRule {
                    id,
                    name,
                    is_whitelist,
                    packages,
                    template_domains,
                    template_ips,
                    preset_apps,
                    direct_domains,
                    domains_is_whitelist,
                    ip_is_whitelist,
                    ips,
                },
            );
        }
    }
    {
        let mut select = connection
            .prepare(
                "SELECT id, name, port, username, password
                 FROM local_proxy_profiles ORDER BY sort_order",
            )
            .context("prepare local proxy profiles select")?;
        let mut rows = select.query([]).context("read local proxy profiles")?;
        while let Some(row) = rows.next()? {
            db.local_proxy.profiles.push(LocalProxyProfile {
                id: row.get(0).context("read profile id")?,
                name: row.get(1).context("read profile name")?,
                port: row.get(2).context("read profile port")?,
                username: row.get(3).context("read profile username")?,
                password: row.get(4).context("read profile password")?,
            });
        }
    }
    if let Ok(active_profile_id) = connection.query_row(
        "SELECT active_profile_id FROM local_proxy_state WHERE id = 1",
        [],
        |row| row.get::<_, String>(0),
    ) {
        db.local_proxy.active_profile_id = active_profile_id;
    }
    db.local_proxy.normalize();
    db.bot_token.clear();
    db.admin_id.clear();
    Ok(db)
}

pub fn load_database(config_dir: &Path) -> Result<Database> {
    let _guard = DATABASE_SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !config_dir.join(DATABASE_FILE).exists() {
        return Ok(Database::default());
    }
    let mut db = read_database_snapshot(config_dir)?;
    repair_loaded_database(config_dir, &mut db)?;
    Ok(db)
}

/// Refuses to start on a database this release cannot read. Must run before
/// `load_database` and before anything else opens the writer connection.
///
/// Supported: no database at all (fresh install), `schema_version=2` (migrated
/// to the VK registry by `ensure_vk_registry`), `schema_version=3` (upgraded to
/// the label-free registry by `ensure_vk_registry_schema`) and
/// `schema_version=4`.
/// A database with a different or missing version, an unreadable one, or the
/// retired JSON files without a database are all rejected. Retired JSON files
/// next to a supported database are harmless leftovers: warn and leave them be.
pub fn ensure_supported_database(config_dir: &Path) -> Result<()> {
    let database = config_dir.join(DATABASE_FILE);
    let retired: Vec<&str> = RETIRED_DATABASE_FILES
        .iter()
        .copied()
        .filter(|name| config_dir.join(name).exists())
        .collect();
    if !database.exists() {
        if !retired.is_empty() {
            bail!(
                "обнаружена база старого формата ({}), но {DATABASE_FILE} отсутствует. \
                 Сначала обновитесь до 2.5.2 командой `install.sh --force`, затем установите \
                 текущую версию: данные старой базы не будут импортированы этой сборкой",
                retired.join(", ")
            );
        }
        return Ok(());
    }
    match read_schema_version(config_dir) {
        Ok(Some(version)) if version == 2 || version == 3 || version == SCHEMA_VERSION => {}
        Ok(Some(version)) => bail!(
            "неподдерживаемая версия базы данных: schema_version={version}, требуется \
             {SCHEMA_VERSION}. Сначала обновитесь до 2.5.2 командой `install.sh --force`, \
             затем установите текущую версию"
        ),
        Ok(None) => bail!(
            "в {DATABASE_FILE} нет schema_version={SCHEMA_VERSION}: база создана старой \
             версией. Сначала обновитесь до 2.5.2 командой `install.sh --force`, затем \
             установите текущую версию"
        ),
        Err(error) => bail!(
            "не удалось прочитать версию {DATABASE_FILE}: {error:#}. Сначала обновитесь до \
             2.5.2 командой `install.sh --force`, затем установите текущую версию"
        ),
    }
    if !retired.is_empty() {
        eprintln!(
            "[DB] WARN ignoring retired JSON database file(s) {}; {DATABASE_FILE} is authoritative",
            retired.join(", ")
        );
    }
    Ok(())
}

/// Reads `meta.schema_version` without opening the writer connection used by
/// `load_database`. Startup calls this *before* loading: the first save always
/// writes the current schema version, so a version read afterwards cannot tell
/// a fresh install from an upgraded one.
pub fn read_schema_version(config_dir: &Path) -> Result<Option<i64>> {
    let path = config_dir.join(DATABASE_FILE);
    if !path.exists() {
        return Ok(None);
    }
    let connection = open_read_only(&path)?;
    if !table_exists(&connection, "meta")? {
        return Ok(None);
    }
    Ok(meta_value(&connection, "schema_version")?.and_then(|value| value.parse::<i64>().ok()))
}

fn repair_loaded_database(config_dir: &Path, db: &mut Database) -> Result<()> {
    let repairs = db.repair_stale_password_bindings();
    if repairs.is_empty() {
        return Ok(());
    }
    let mut connection = open_database_connection(config_dir)?;
    write_database_snapshot(&mut connection, db)?;
    const LOG_LIMIT: usize = 16;
    let shown = repairs
        .iter()
        .take(LOG_LIMIT)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("; ");
    let hidden = repairs.len().saturating_sub(LOG_LIMIT);
    let suffix = if hidden > 0 {
        format!(" (+{hidden} more)")
    } else {
        String::new()
    };
    eprintln!(
        "[DB] WARN repaired {} stale password binding change(s) in {DATABASE_FILE}: {shown}{suffix}",
        repairs.len()
    );
    Ok(())
}

fn persist_database_update(
    config_dir: &Path,
    connection: &mut Option<Connection>,
    update: PersistenceUpdate,
) -> Result<()> {
    let _guard = DATABASE_SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if connection.is_none() {
        *connection = Some(open_database_connection(config_dir)?);
    }
    let connection = connection
        .as_mut()
        .expect("database connection initialized");
    match update {
        PersistenceUpdate::Snapshot(snapshot) => write_database_snapshot(connection, &snapshot),
        PersistenceUpdate::Traffic(traffic) => write_traffic(connection, &traffic),
    }
}

pub fn save_database(config_dir: &Path, db: &Database) -> Result<()> {
    let _guard = DATABASE_SAVE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut connection = open_database_connection(config_dir)?;
    write_database_snapshot(&mut connection, db)
}

fn write_traffic(connection: &mut Connection, traffic: &TrafficSnapshot) -> Result<()> {
    if traffic.is_empty() {
        return Ok(());
    }
    let transaction = connection
        .transaction()
        .context("begin traffic persistence transaction")?;

    for (password, counters) in &traffic.passwords {
        transaction
            .execute(
                "UPDATE passwords
                 SET up_bytes = ?2, down_bytes = ?3,
                     last_online = MAX(last_online, ?4)
                 WHERE password = ?1",
                rusqlite::params![
                    password,
                    counters.up_bytes,
                    counters.down_bytes,
                    counters.last_online
                ],
            )
            .with_context(|| format!("write traffic for password {}", secret_tag(password)))?;
    }
    transaction
        .commit()
        .context("commit traffic persistence transaction")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn import_never_hands_out_a_taken_address() {
        let mut db = Database::default();
        let entry = |ip: &str| PasswordEntry {
            ip: ip.to_owned(),
            ..Default::default()
        };
        db.passwords.insert("existing".into(), entry("10.66.67.3"));
        // a free in-pool address is kept
        assert_eq!(super::import_ip(&db, "10.66.67.40"), "10.66.67.40");
        // a taken one, or one from another subnet, gets the next free address (.2 is in the pool now)
        assert_eq!(super::import_ip(&db, "10.66.67.3"), "10.66.67.2");
        assert_eq!(super::import_ip(&db, "10.66.68.9"), "10.66.67.2");
        // an earlier client of the same import counts as taken
        db.passwords
            .insert("imported-1".into(), entry("10.66.67.2"));
        assert_eq!(super::import_ip(&db, "10.66.67.2"), "10.66.67.4");
    }

    #[test]
    fn telegram_id_survives_a_snapshot_roundtrip() {
        let directory = temp_dir("telegram-id-roundtrip");
        let mut db = Database::default();
        db.passwords.insert(
            "telegram-client".to_owned(),
            PasswordEntry {
                name: "Клиент".to_owned(),
                telegram_id: "123456789".to_owned(),
                ..Default::default()
            },
        );
        save_database(&directory, &db).unwrap();
        let loaded = load_database(&directory).unwrap();
        assert_eq!(loaded.passwords["telegram-client"].telegram_id, "123456789");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn existing_schema_four_database_gains_telegram_id() {
        let directory = temp_dir("telegram-id-migration");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            // Mimic a 2.5.4 database: schema 4, passwords without telegram_id.
            connection
                .execute_batch(
                    "ALTER TABLE passwords DROP COLUMN telegram_id;
                     INSERT INTO meta (key, value) VALUES ('schema_version', '4');
                     INSERT INTO passwords (password, ip, name)
                         VALUES ('legacy-client', '10.66.67.2', 'Клиент');",
                )
                .unwrap();
        }
        let mut db = load_database(&directory).unwrap();
        assert_eq!(db.passwords["legacy-client"].telegram_id, "");
        db.passwords.get_mut("legacy-client").unwrap().telegram_id = "123456789".to_owned();
        save_database(&directory, &db).unwrap();
        let loaded = load_database(&directory).unwrap();
        assert_eq!(loaded.passwords["legacy-client"].telegram_id, "123456789");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ip_in_pool_is_this_servers_pool_only() {
        // stock config (no --tun-addr): 10.66.67.2–.250
        assert!(super::ip_in_pool("10.66.67.2") && super::ip_in_pool("10.66.67.250"));
        for bad in [
            "",
            "10.66.67.1",
            "10.66.67.251",
            "10.66.68.3",
            "fd66:67::3",
            "junk",
        ] {
            assert!(!super::ip_in_pool(bad), "{bad}");
        }
    }

    use super::{
        Database, DatabasePersistence, PasswordEntry, PersistenceQueue, PersistenceUpdate,
        RoutingRule, TrafficCounters, TrafficSnapshot, load_database, read_schema_version,
        save_database,
    };
    use std::path::Path;

    fn seed_schema_version(dir: &Path, version: i64) {
        std::fs::create_dir_all(dir).unwrap();
        let conn = rusqlite::Connection::open(dir.join("csqtt.db")).unwrap();
        conn.execute_batch(super::DATABASE_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO meta(key,value) VALUES('schema_version',?1)",
            [version.to_string()],
        )
        .unwrap();
    }

    #[test]
    fn read_schema_version_returns_none_without_meta() {
        let dir = temp_dir("schema-version-no-meta");
        assert_eq!(read_schema_version(&dir).unwrap(), None);
        let conn = rusqlite::Connection::open(dir.join("csqtt.db")).unwrap();
        conn.execute_batch("CREATE TABLE passwords (password TEXT PRIMARY KEY);")
            .unwrap();
        drop(conn);
        assert_eq!(read_schema_version(&dir).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_schema_version_returns_two() {
        let dir = temp_dir("schema-version-two");
        seed_schema_version(&dir, 2);
        assert_eq!(read_schema_version(&dir).unwrap(), Some(2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_accepts_schema_three() {
        let dir = temp_dir("support-schema-three");
        seed_schema_version(&dir, 3);
        super::ensure_supported_database(&dir).unwrap();
        assert_eq!(read_schema_version(&dir).unwrap(), Some(3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_accepts_fresh_install() {
        let dir = temp_dir("support-fresh-install");
        super::ensure_supported_database(&dir).unwrap();
        assert!(!dir.join("csqtt.db").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_accepts_schema_two_with_retired_json_leftovers() {
        let dir = temp_dir("support-schema-two-leftovers");
        seed_schema_version(&dir, 2);
        let retired = dir.join("passwords.json");
        let retired_imported = dir.join("passwords.json.imported");
        let old_backup = dir.join("csqtt.db.pre-owner-migration");
        std::fs::write(&retired, b"{}").unwrap();
        std::fs::write(&retired_imported, b"{}").unwrap();
        std::fs::write(&old_backup, b"old backup").unwrap();
        super::ensure_supported_database(&dir).unwrap();
        assert_eq!(read_schema_version(&dir).unwrap(), Some(2));
        assert!(
            retired.exists(),
            "retired files are reported, never removed"
        );
        assert!(retired_imported.exists());
        assert_eq!(std::fs::read(&old_backup).unwrap(), b"old backup");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_rejects_old_schema_version() {
        let dir = temp_dir("support-old-schema");
        seed_schema_version(&dir, 1);
        let error = super::ensure_supported_database(&dir)
            .expect_err("schema_version=1 must be refused")
            .to_string();
        assert!(error.contains("schema_version=1"), "{error}");
        assert!(error.contains("install.sh --force"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_rejects_missing_schema_version_without_writing() {
        let dir = temp_dir("support-no-schema-version");
        {
            let conn = rusqlite::Connection::open(dir.join("csqtt.db")).unwrap();
            conn.execute_batch(super::DATABASE_SCHEMA).unwrap();
        }
        let before = std::fs::read(dir.join("csqtt.db")).unwrap();
        let error = super::ensure_supported_database(&dir)
            .expect_err("a database without schema_version must be refused")
            .to_string();
        assert!(error.contains("schema_version=4"), "{error}");
        assert!(error.contains("install.sh --force"), "{error}");
        assert_eq!(
            std::fs::read(dir.join("csqtt.db")).unwrap(),
            before,
            "the refusal must not touch the database"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_rejects_retired_json_without_database() {
        let dir = temp_dir("support-json-only");
        let retired = dir.join("passwords.json");
        std::fs::write(&retired, br#"{"main_password":"OldOwnerPass1"}"#).unwrap();
        let error = super::ensure_supported_database(&dir)
            .expect_err("a JSON-only install must be refused")
            .to_string();
        assert!(error.contains("passwords.json"), "{error}");
        assert!(error.contains("install.sh --force"), "{error}");
        assert!(!dir.join("csqtt.db").exists());
        assert!(retired.exists(), "user data must survive the refusal");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_supported_database_rejects_unreadable_database() {
        let dir = temp_dir("support-unreadable");
        std::fs::write(dir.join("csqtt.db"), b"not a sqlite database").unwrap();
        let error = super::ensure_supported_database(&dir)
            .expect_err("an unreadable database must be refused")
            .to_string();
        assert!(error.contains("install.sh --force"), "{error}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_database_has_no_clients() {
        let dir = temp_dir("fresh-database-no-clients");
        save_database(&dir, &Database::default()).unwrap();
        let db = load_database(&dir).unwrap();
        assert!(db.passwords.is_empty());
        assert!(!dir.join("csqtt.db.pre-owner-migration").exists());
    }

    #[test]
    fn repair_assigns_first_client_dot2() {
        let mut db = Database::default();
        db.passwords.insert(
            "first-client-pw".to_owned(),
            PasswordEntry {
                ip: String::new(),
                ..PasswordEntry::default()
            },
        );
        db.repair_stale_password_bindings();
        assert_eq!(db.passwords["first-client-pw"].ip, "10.66.67.2");
    }

    #[test]
    fn repair_leaves_no_empty_client_ip() {
        let mut db = Database::default();
        for key in ["client-a", "client-b", "client-c"] {
            db.passwords.insert(
                key.to_owned(),
                PasswordEntry {
                    ip: String::new(),
                    ..PasswordEntry::default()
                },
            );
        }
        db.repair_stale_password_bindings();
        let mut ips = std::collections::HashSet::new();
        for (password, entry) in &db.passwords {
            assert!(!entry.ip.is_empty(), "{password} has no IP");
            assert!(ips.insert(entry.ip.clone()), "duplicate IP {}", entry.ip);
        }
    }

    #[test]
    fn import_keeps_owner_dot2() {
        let mut db = Database::default();
        assert_eq!(super::import_ip(&db, "10.66.67.2"), "10.66.67.2");
        db.passwords.insert(
            "OwnerPass1234567".to_owned(),
            PasswordEntry {
                ip: "10.66.67.2".to_owned(),
                ..PasswordEntry::default()
            },
        );
        assert_eq!(super::import_ip(&db, "10.66.67.2"), "10.66.67.3");
    }

    #[test]
    fn dns_survives_database_restart() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-dns-test-{unique}"));
        let database = Database {
            dns: "9.9.9.9,149.112.112.112".to_owned(),
            dns_provider: "custom".to_owned(),
            ..Database::default()
        };

        save_database(&directory, &database).expect("save database");
        let restored = load_database(&directory).expect("load database");

        assert_eq!(restored.dns, database.dns);
        assert_eq!(restored.dns_provider, database.dns_provider);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn fresh_schema_defaults_preset_apps_to_enabled() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
        connection
            .execute(
                "INSERT INTO routing_rules (id, name) VALUES ('r1', 'x')",
                [],
            )
            .unwrap();

        let preset_apps: i64 = connection
            .query_row(
                "SELECT preset_apps FROM routing_rules WHERE id = 'r1'",
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(preset_apps, 1);
    }

    #[test]
    fn migration_enables_preset_for_existing_rules() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-preset-migration-test-{unique}"));
        std::fs::create_dir_all(&directory).unwrap();
        // the schema as it shipped before preset_apps existed
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE routing_rules (
                    id                   TEXT PRIMARY KEY,
                    name                 TEXT NOT NULL,
                    is_whitelist         INTEGER NOT NULL DEFAULT 0,
                    packages_json        TEXT NOT NULL DEFAULT '[]',
                    template_domains     INTEGER NOT NULL DEFAULT 0,
                    direct_domains       TEXT NOT NULL DEFAULT '[]',
                    domains_is_whitelist INTEGER NOT NULL DEFAULT 0,
                    ip_is_whitelist      INTEGER NOT NULL DEFAULT 0,
                    ips_json             TEXT NOT NULL DEFAULT '[]'
                );
                INSERT INTO routing_rules (
                    id, name, is_whitelist, packages_json, template_domains, direct_domains,
                    domains_is_whitelist, ip_is_whitelist, ips_json
                ) VALUES ('r1', 'legacy rule', 0, '[]', 0, '[]', 0, 0, '[]');",
            )
            .unwrap();
        drop(connection);

        let restored = load_database(&directory).expect("load old database");

        assert!(
            restored.routing_rules["r1"].preset_apps,
            "the migration must silently enable the preset on an existing rule"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn template_ips_is_added_to_a_database_that_predates_it() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("csqtt-template-ips-migration-test-{unique}"));
        std::fs::create_dir_all(&directory).unwrap();
        // the schema as it shipped before template_ips existed
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE routing_rules (
                    id                   TEXT PRIMARY KEY,
                    name                 TEXT NOT NULL,
                    is_whitelist         INTEGER NOT NULL DEFAULT 0,
                    packages_json        TEXT NOT NULL DEFAULT '[]',
                    template_domains     INTEGER NOT NULL DEFAULT 0,
                    preset_apps          INTEGER NOT NULL DEFAULT 1,
                    direct_domains       TEXT NOT NULL DEFAULT '[]',
                    domains_is_whitelist INTEGER NOT NULL DEFAULT 0,
                    ip_is_whitelist      INTEGER NOT NULL DEFAULT 0,
                    ips_json             TEXT NOT NULL DEFAULT '[]'
                );
                INSERT INTO routing_rules (
                    id, name, is_whitelist, packages_json, template_domains, preset_apps,
                    direct_domains, domains_is_whitelist, ip_is_whitelist, ips_json
                ) VALUES ('r1', 'legacy rule', 0, '[]', 0, 1, '[]', 0, 0, '[]');",
            )
            .unwrap();
        drop(connection);

        let restored = load_database(&directory).expect("load old database");

        assert!(!restored.routing_rules["r1"].template_ips);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn preset_flag_round_trips_through_save_and_load() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-preset-roundtrip-test-{unique}"));
        let rule = |id: &str, preset_apps: bool| RoutingRule {
            id: id.to_owned(),
            name: format!("rule {id}"),
            preset_apps,
            template_ips: false,
            ..RoutingRule::default()
        };
        let mut database = Database::default();
        database
            .routing_rules
            .insert("r1".to_owned(), rule("r1", false));
        // both flags are set explicitly, so the pair proves the column is written and read back
        database
            .routing_rules
            .insert("r2".to_owned(), rule("r2", true));

        save_database(&directory, &database).expect("save database");
        let restored = load_database(&directory).expect("load database");

        assert!(!restored.routing_rules["r1"].preset_apps);
        assert!(restored.routing_rules["r2"].preset_apps);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_token_reads_legacy_null_owner_as_empty() {
        let token: super::VkToken =
            serde_json::from_str(r#"{"id":"vkt_1","label":"Old","user_id":null,"token":"vk1.t"}"#)
                .unwrap();
        assert_eq!(token.user_id, "");
        assert_eq!(token.token, "vk1.t");
        let missing: super::VkToken =
            serde_json::from_str(r#"{"id":"vkt_1","token":"vk1.t"}"#).unwrap();
        assert_eq!(missing.user_id, "");
    }

    #[test]
    fn default_rule_has_preset_enabled() {
        assert!(RoutingRule::default().preset_apps);
    }

    #[test]
    fn json_rule_without_preset_flag_defaults_to_enabled() {
        // the backup import path: a rule serialized before the flag existed
        let rule: RoutingRule = serde_json::from_str(r#"{"id":"r1","name":"x"}"#).unwrap();
        assert!(rule.preset_apps);
    }

    #[test]
    fn vk_registry_and_references_survive_database_restart() {
        let directory = temp_dir("csqtt-vk-registry-roundtrip");
        let mut database = Database::default();
        database.vk_tokens.insert(
            "vkt_shared".to_owned(),
            super::VkToken {
                id: "vkt_shared".to_owned(),
                user_id: "100200300".to_owned(),
                token: "vk1.shared-token".to_owned(),
            },
        );
        database.groups.insert(
            "g1".to_owned(),
            super::ClientGroup {
                id: "g1".to_owned(),
                name: "Group".to_owned(),
                token_id: Some("vkt_shared".to_owned()),
                ..Default::default()
            },
        );
        database.passwords.insert(
            "client-password1".to_owned(),
            PasswordEntry {
                name: "client".to_owned(),
                token_id: Some("vkt_shared".to_owned()),
                ..PasswordEntry::default()
            },
        );

        save_database(&directory, &database).expect("save database");
        let restored = load_database(&directory).expect("load database");

        assert_eq!(restored.vk_tokens["vkt_shared"].token, "vk1.shared-token");
        assert_eq!(restored.vk_tokens["vkt_shared"].user_id, "100200300");
        assert_eq!(
            restored.groups["g1"].token_id.as_deref(),
            Some("vkt_shared")
        );
        assert_eq!(
            restored.passwords["client-password1"].token_id.as_deref(),
            Some("vkt_shared")
        );
        assert_eq!(restored.passwords["client-password1"].name, "client");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn client_group_serializes_token_id_and_ignores_legacy_fields() {
        let group = super::ClientGroup {
            id: "g1".to_owned(),
            name: "Group".to_owned(),
            token_id: Some("vkt_1".to_owned()),
            ..Default::default()
        };
        let encoded = serde_json::to_string(&group).unwrap();
        assert!(encoded.contains("\"token_id\":\"vkt_1\""));
        let decoded: super::ClientGroup = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.token_id.as_deref(), Some("vkt_1"));

        // a v2 export still carries the old alias; it is simply ignored here
        let legacy: super::ClientGroup =
            serde_json::from_str(r#"{"id":"g1","name":"Group","vk_token":"vk1.t"}"#).unwrap();
        assert_eq!(legacy.token_id, None);
    }

    #[test]
    fn vk_registry_migration_assigns_and_dedupes_legacy_tokens() {
        let directory = temp_dir("csqtt-vk-registry-migration");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO meta (key, value) VALUES ('schema_version', '2');
                     INSERT INTO meta (key, value) VALUES ('vk_access_token', 'vk1.global');
                     INSERT INTO meta (key, value)
                         VALUES ('vk_access_token_user_id', '100');
                     INSERT INTO client_groups (id, name) VALUES ('g_global', 'No token');
                     INSERT INTO client_groups (id, name, vk_token, vk_token_user_id)
                         VALUES ('g_group', 'Own token', 'vk1.group', '200');
                     INSERT INTO client_groups (id, name, vk_token, vk_token_user_id)
                         VALUES ('g_same', 'Same as global', 'vk1.global', '100');
                     INSERT INTO passwords (password, name, group_id)
                         VALUES ('root-client', 'Root', '');
                     INSERT INTO passwords (password, name, group_id)
                         VALUES ('group-client', 'Member', 'g_global');",
                )
                .unwrap();
        }

        let db = load_database(&directory).expect("load v2 database");

        // one entry per (token, user_id): the global pair is reused by g_same.
        assert_eq!(db.vk_tokens.len(), 2, "{:?}", db.vk_tokens);
        let global = db
            .vk_tokens
            .values()
            .find(|token| token.token == "vk1.global")
            .expect("global entry");
        assert_eq!(global.user_id, "100");
        let group = db
            .vk_tokens
            .values()
            .find(|token| token.token == "vk1.group")
            .expect("group entry");
        assert_eq!(group.user_id, "200");

        assert_eq!(
            db.groups["g_global"].token_id.as_deref(),
            Some(global.id.as_str()),
            "a group without a token inherits the global entry"
        );
        assert_eq!(
            db.groups["g_group"].token_id.as_deref(),
            Some(group.id.as_str())
        );
        assert_eq!(
            db.groups["g_same"].token_id.as_deref(),
            Some(global.id.as_str()),
            "the same (token, user_id) pair must reuse the existing entry"
        );
        assert_eq!(
            db.passwords["root-client"].token_id.as_deref(),
            Some(global.id.as_str()),
            "a client without a group inherits the global entry"
        );
        assert_eq!(
            db.passwords["group-client"].token_id, None,
            "a client in a group inherits through the group, not directly"
        );

        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        let migrated: String = connection
            .query_row(
                "SELECT value FROM meta WHERE key = 'vk_registry_migrated'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(migrated, "1");
        let version: String = connection
            .query_row(
                "SELECT value FROM meta WHERE key = 'schema_version'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(version, "4");
        drop(connection);

        // The meta guard, not the legacy columns, makes the migration idempotent.
        let reloaded = load_database(&directory).expect("reload migrated database");
        assert_eq!(reloaded.vk_tokens.len(), 2);
        assert_eq!(
            reloaded.groups["g_group"].token_id.as_deref(),
            Some(group.id.as_str())
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_registry_migration_ignores_an_empty_global_token() {
        let directory = temp_dir("csqtt-vk-registry-empty-global");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO meta (key, value) VALUES ('schema_version', '2');
                     INSERT INTO client_groups (id, name) VALUES ('g1', 'Empty');
                     INSERT INTO passwords (password, name, group_id)
                         VALUES ('root-client', 'Root', '');",
                )
                .unwrap();
        }
        let db = load_database(&directory).expect("load v2 database");
        assert!(db.vk_tokens.is_empty());
        assert_eq!(db.groups["g1"].token_id, None);
        assert_eq!(db.passwords["root-client"].token_id, None);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_registry_migration_rejects_an_ownerless_legacy_token() {
        let directory = temp_dir("csqtt-vk-registry-ownerless-v2");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO meta (key, value) VALUES ('schema_version', '2');
                     INSERT INTO meta (key, value) VALUES ('vk_access_token', 'vk1.legacy');
                     INSERT INTO client_groups (id, name) VALUES ('g1', 'Group');",
                )
                .unwrap();
        }
        let error = load_database(&directory)
            .expect_err("an ownerless legacy token must stop the v2 migration")
            .to_string();
        assert!(error.contains("без корректного user id"), "{error}");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        let version = super::meta_value(&connection, "schema_version").unwrap();
        assert_eq!(version.as_deref(), Some("2"));
        assert_eq!(
            super::meta_value(&connection, "vk_registry_migrated").unwrap(),
            None
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_registry_schema_four_rejects_a_non_digit_owner() {
        let directory = temp_dir("csqtt-vk-registry-v4-invalid-owner");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "DROP TABLE vk_tokens;
                     CREATE TABLE vk_tokens (
                         id      TEXT PRIMARY KEY,
                         label   TEXT NOT NULL,
                         user_id TEXT,
                         token   TEXT NOT NULL
                     );
                     INSERT INTO vk_tokens (id, label, user_id, token)
                         VALUES ('vkt_old', 'Старый', '12a', 'vk1.old');
                     INSERT INTO meta (key, value) VALUES ('schema_version', '3');
                     INSERT INTO meta (key, value)
                         VALUES ('vk_registry_migrated', '1');",
                )
                .unwrap();
        }
        let error = load_database(&directory)
            .expect_err("a non-digit owner must stop the upgrade")
            .to_string();
        assert!(error.contains("без корректного user id"), "{error}");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        assert!(
            columns_of(&connection, "vk_tokens")
                .iter()
                .any(|column| column == "label")
        );
        let version = super::meta_value(&connection, "schema_version").unwrap();
        assert_eq!(version.as_deref(), Some("3"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_registry_schema_four_drops_label_and_keeps_entries() {
        let directory = temp_dir("csqtt-vk-registry-v4");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "DROP TABLE vk_tokens;
                     CREATE TABLE vk_tokens (
                         id      TEXT PRIMARY KEY,
                         label   TEXT NOT NULL,
                         user_id TEXT,
                         token   TEXT NOT NULL
                     );
                     INSERT INTO vk_tokens (id, label, user_id, token)
                         VALUES ('vkt_old', 'Общий', '100', 'vk1.old');
                     INSERT INTO meta (key, value) VALUES ('schema_version', '3');
                     INSERT INTO meta (key, value)
                         VALUES ('vk_registry_migrated', '1');",
                )
                .unwrap();
        }
        super::ensure_supported_database(&directory).expect("schema 3 stays supported");
        let db = load_database(&directory).expect("load schema 3 database");
        assert_eq!(db.vk_tokens["vkt_old"].user_id, "100");
        assert_eq!(db.vk_tokens["vkt_old"].token, "vk1.old");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        assert!(
            !columns_of(&connection, "vk_tokens")
                .iter()
                .any(|column| column == "label")
        );
        let version = super::meta_value(&connection, "schema_version").unwrap();
        assert_eq!(version.as_deref(), Some("4"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn vk_registry_schema_four_refuses_an_ownerless_entry() {
        let directory = temp_dir("csqtt-vk-registry-v4-ownerless");
        {
            let connection =
                rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
            connection.execute_batch(super::DATABASE_SCHEMA).unwrap();
            connection
                .execute_batch(
                    "DROP TABLE vk_tokens;
                     CREATE TABLE vk_tokens (
                         id      TEXT PRIMARY KEY,
                         label   TEXT NOT NULL,
                         user_id TEXT,
                         token   TEXT NOT NULL
                     );
                     INSERT INTO vk_tokens (id, label, user_id, token)
                         VALUES ('vkt_old', 'Старый', NULL, 'vk1.old');
                     INSERT INTO meta (key, value) VALUES ('schema_version', '3');
                     INSERT INTO meta (key, value)
                         VALUES ('vk_registry_migrated', '1');",
                )
                .unwrap();
        }
        let error = load_database(&directory)
            .expect_err("an ownerless registry entry must stop the upgrade")
            .to_string();
        assert!(error.contains("без корректного user id"), "{error}");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        assert!(
            columns_of(&connection, "vk_tokens")
                .iter()
                .any(|column| column == "label")
        );
        let version = super::meta_value(&connection, "schema_version").unwrap();
        assert_eq!(
            version.as_deref(),
            Some("3"),
            "a refused upgrade must not stamp schema 4"
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn auto_restart_interval_defaults_to_disabled_and_persists_disabled() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-auto-restart-test-{unique}"));

        let database = Database::default();
        assert_eq!(database.auto_restart_interval_hours(), 0);
        save_database(&directory, &database).expect("save default interval");

        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        connection
            .execute(
                "DELETE FROM meta WHERE key = 'auto_restart_interval_hours'",
                [],
            )
            .unwrap();
        drop(connection);
        let mut restored = load_database(&directory).expect("load old sqlite database");
        assert_eq!(restored.auto_restart_interval_hours(), 0);

        restored.set_auto_restart_interval_hours(0);
        save_database(&directory, &restored).expect("save disabled interval");
        let disabled = load_database(&directory).expect("load disabled interval");
        assert_eq!(disabled.auto_restart_interval_hours(), 0);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn load_repairs_stale_passwords_and_assigns_ip() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-binding-repair-{unique}"));
        let mut database = Database::default();
        database.passwords.insert(
            "old8pass".to_owned(),
            PasswordEntry {
                ip: "".to_owned(),
                ..PasswordEntry::default()
            },
        );
        save_database(&directory, &database).unwrap();

        let restored = load_database(&directory).unwrap();
        assert!(restored.passwords.contains_key("old8pass"));
        let entry = &restored.passwords["old8pass"];
        assert_eq!(entry.ip, "10.66.67.2");

        let reloaded = load_database(&directory).unwrap();
        assert_eq!(reloaded.passwords["old8pass"].ip, "10.66.67.2");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn persistence_queue_coalesces_traffic_and_ignores_late_completion() {
        let mut queue = PersistenceQueue::default();
        let mut first = TrafficSnapshot::default();
        first.passwords.insert(
            "first".to_owned(),
            TrafficCounters {
                up_bytes: 1,
                down_bytes: 2,
                last_online: 0,
            },
        );
        let (first_revision, start_first) = queue.submit_traffic(first);
        assert!(start_first);
        let mut second = TrafficSnapshot::default();
        second.passwords.insert(
            "second".to_owned(),
            TrafficCounters {
                up_bytes: 3,
                down_bytes: 4,
                last_online: 0,
            },
        );
        let (second_revision, start_second) = queue.submit_traffic(second);
        assert!(!start_second);
        assert!(second_revision > first_revision);
        let Some((pending_revision, PersistenceUpdate::Traffic(pending))) = queue.take_pending()
        else {
            panic!("expected a merged traffic operation");
        };
        assert_eq!(pending_revision, second_revision);
        assert_eq!(pending.passwords["first"].up_bytes, 1);
        assert_eq!(pending.passwords["second"].down_bytes, 4);

        queue.complete(second_revision, true);
        queue.complete(first_revision, false);
        assert_eq!(queue.processed_revision, second_revision);
        assert_eq!(queue.successful_revision, second_revision);
    }

    #[test]
    fn persistence_snapshot_supersedes_queued_traffic() {
        let mut queue = PersistenceQueue::default();
        let (traffic_revision, _) = queue.submit_traffic(TrafficSnapshot::default());
        let (snapshot_revision, _) = queue.submit_snapshot(Database {
            dns: "snapshot".to_owned(),
            ..Database::default()
        });
        assert!(snapshot_revision > traffic_revision);
        let Some((revision, PersistenceUpdate::Snapshot(snapshot))) = queue.take_pending() else {
            panic!("expected latest database snapshot");
        };
        assert_eq!(revision, snapshot_revision);
        assert_eq!(snapshot.dns, "snapshot");
    }

    #[tokio::test]
    async fn database_persistence_finishes_with_latest_coalesced_snapshot() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-persistence-test-{unique}"));
        let persistence = DatabasePersistence::new(directory.clone()).unwrap();
        let mut final_revision = 0;
        for mutation in 1..=512 {
            final_revision = persistence.submit(Database {
                dns: format!("dns-{mutation}"),
                ..Database::default()
            });
        }
        persistence.wait(final_revision).await.unwrap();
        let restored = load_database(&directory).unwrap();
        assert_eq!(restored.dns, "dns-512");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn traffic_persistence_updates_only_changed_counter_rows() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-traffic-test-{unique}"));
        let mut database = Database::default();
        database.passwords.insert(
            "client-password1".to_owned(),
            PasswordEntry {
                ip: "10.66.67.3".to_owned(),
                up_bytes: 3,
                down_bytes: 4,
                ..PasswordEntry::default()
            },
        );
        save_database(&directory, &database).unwrap();

        let persistence = DatabasePersistence::new(directory.clone()).unwrap();
        let mut traffic = TrafficSnapshot::default();
        traffic.passwords.insert(
            "client-password1".to_owned(),
            TrafficCounters {
                up_bytes: 103,
                down_bytes: 104,
                last_online: 0,
            },
        );
        let revision = persistence.submit_traffic(traffic);
        persistence.wait(revision).await.unwrap();

        let restored = load_database(&directory).unwrap();
        let password = restored.passwords.get("client-password1").unwrap();
        assert_eq!((password.up_bytes, password.down_bytes), (103, 104));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_database_mutations_persist_the_highest_revision() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("csqtt-persistence-stress-test-{unique}"));
        let persistence = DatabasePersistence::new(directory.clone()).unwrap();
        let database = std::sync::Arc::new(tokio::sync::Mutex::new(Database::default()));
        let final_revision = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..16 {
            let database = database.clone();
            let persistence = persistence.clone();
            let final_revision = final_revision.clone();
            tasks.spawn(async move {
                for _ in 0..256 {
                    let mut database = database.lock().await;
                    let current = database.dns.parse::<u32>().unwrap_or(0);
                    database.dns = current.saturating_add(1).to_string();
                    let revision = persistence.submit(database.clone());
                    final_revision.fetch_max(revision, std::sync::atomic::Ordering::AcqRel);
                }
            });
        }
        while let Some(result) = tasks.join_next().await {
            result.unwrap();
        }
        let final_revision = final_revision.load(std::sync::atomic::Ordering::Acquire);
        persistence.wait(final_revision).await.unwrap();
        let restored = load_database(&directory).unwrap();
        assert_eq!(restored.dns, "4096");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn client_group_token_reference_persists_across_restarts() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-group-vk-test-{unique}"));
        let persistence = DatabasePersistence::new(directory.clone()).unwrap();
        let mut db = Database::default();
        let group_id = "group-123".to_string();
        db.vk_tokens.insert(
            "vkt_group".to_owned(),
            super::VkToken {
                id: "vkt_group".to_owned(),
                user_id: "100200300".to_owned(),
                token: "vk1.a.group_custom_token".to_owned(),
            },
        );
        db.groups.insert(
            group_id.clone(),
            super::ClientGroup {
                id: group_id.clone(),
                name: "Test Group".to_string(),
                workers: Some(99),
                token_id: Some("vkt_group".to_owned()),
                routing_rule_id: String::new(),
            },
        );
        let revision = persistence.submit(db);
        persistence.wait(revision).await.unwrap();

        let restored = load_database(&directory).unwrap();
        let restored_group = restored.groups.get(&group_id).expect("group should exist");
        assert_eq!(restored_group.name, "Test Group");
        assert_eq!(restored_group.workers, Some(99));
        assert_eq!(restored_group.token_id.as_deref(), Some("vkt_group"));
        assert_eq!(
            restored.vk_tokens["vkt_group"].token,
            "vk1.a.group_custom_token"
        );
        assert_eq!(restored.vk_tokens["vkt_group"].user_id, "100200300");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn test_client_name_uniqueness_and_scope_isolation() {
        let mut db = Database::default();
        db.passwords.insert(
            "pass-root".to_string(),
            PasswordEntry {
                name: "Клиент100".to_string(),
                group_id: "".to_string(),
                ..PasswordEntry::default()
            },
        );
        db.passwords.insert(
            "pass-g1".to_string(),
            PasswordEntry {
                name: "Клиент100".to_string(),
                group_id: "group-1".to_string(),
                ..PasswordEntry::default()
            },
        );
        db.passwords.insert(
            "pass-g2".to_string(),
            PasswordEntry {
                name: "Клиент100".to_string(),
                group_id: "group-2".to_string(),
                ..PasswordEntry::default()
            },
        );

        let root_names = super::existing_client_names_in_scope(&db, "", None);
        assert!(super::is_client_name_taken(&root_names, "Клиент100"));
        assert!(super::is_client_name_taken(&root_names, "клиент100"));
        assert!(!super::is_client_name_taken(&root_names, "Клиент101"));

        let g1_names = super::existing_client_names_in_scope(&db, "group-1", None);
        assert!(super::is_client_name_taken(&g1_names, "Клиент100"));
        let g1_names_excl = super::existing_client_names_in_scope(&db, "group-1", Some("pass-g1"));
        assert!(!super::is_client_name_taken(&g1_names_excl, "Клиент100"));

        let gen_name = super::generate_unique_client_name(&root_names);
        assert!(gen_name.starts_with("Клиент"));
        assert_ne!(gen_name, "Клиент100");
    }

    #[test]
    fn test_random_password_format_and_entropy() {
        use std::collections::HashSet;

        let mut seen = HashSet::new();
        for _ in 0..100 {
            let pass = super::random_password();
            assert_eq!(pass.len(), super::PASSWORD_LEN);
            assert!(pass.chars().all(|c| super::PASS_CHARS.contains(&(c as u8))));
            seen.insert(pass);
        }
        assert_eq!(seen.len(), 100);
    }

    #[test]
    fn repair_migrates_passwords_and_assigns_ip() {
        let mut db = super::Database::default();
        db.passwords
            .insert("legacy-slot-pw".to_owned(), super::PasswordEntry::default());
        db.passwords
            .insert("".to_owned(), super::PasswordEntry::default());

        assert!(!db.repair_stale_password_bindings().is_empty());

        let legacy_entry = db.passwords.get("legacy-slot-pw").unwrap();
        assert_eq!(legacy_entry.ip, "10.66.67.2");
        assert!(!legacy_entry.sub_uuid.is_empty());

        let (_, slot_entry) = db
            .passwords
            .iter()
            .find(|(k, _)| k.len() == super::PASSWORD_LEN && *k != "legacy-slot-pw")
            .unwrap();
        assert_eq!(slot_entry.ip, "10.66.67.3");
        assert!(!slot_entry.sub_uuid.is_empty());

        assert!(db.repair_stale_password_bindings().is_empty());
    }

    #[tokio::test]
    async fn test_password_and_ip_database_persistence() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("csqtt-pass-ip-test-{unique}"));
        let persistence = super::DatabasePersistence::new(directory.clone()).unwrap();
        let mut db = super::Database::default();
        db.passwords.insert(
            "slot123456789012".to_string(),
            super::PasswordEntry {
                name: "Клиент555".to_string(),
                ip: "10.66.67.55".to_string(),
                ..super::PasswordEntry::default()
            },
        );
        let revision = persistence.submit(db);
        persistence.wait(revision).await.unwrap();

        let restored = super::load_database(&directory).unwrap();
        let slot = restored
            .passwords
            .get("slot123456789012")
            .expect("slot must exist");
        assert_eq!(slot.ip, "10.66.67.55");
        let _ = std::fs::remove_dir_all(directory);
    }

    fn temp_dir(prefix: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("{prefix}-{unique}"));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn columns_of(connection: &rusqlite::Connection, table: &str) -> Vec<String> {
        let mut statement = connection
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        statement
            .query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .collect::<std::result::Result<Vec<_>, _>>()
            .unwrap()
    }

    #[test]
    fn old_sqlite_schema_gains_presence_columns_with_zero_defaults() {
        let directory = temp_dir("csqtt-presence-migration");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE counters (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     main_up_bytes INTEGER NOT NULL DEFAULT 0,
                     main_down_bytes INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE passwords (
                     password TEXT PRIMARY KEY,
                     ip TEXT NOT NULL DEFAULT '',
                     expires_at INTEGER NOT NULL DEFAULT 0,
                     down_bytes INTEGER NOT NULL DEFAULT 0,
                     up_bytes INTEGER NOT NULL DEFAULT 0,
                     vk_hash TEXT NOT NULL DEFAULT '',
                     ports TEXT NOT NULL DEFAULT '',
                     is_deactivated INTEGER NOT NULL DEFAULT 0,
                     name TEXT NOT NULL DEFAULT '',
                     vk_hashes TEXT NOT NULL DEFAULT '',
                     vk_token_enabled INTEGER NOT NULL DEFAULT 0,
                     dtls_port INTEGER NOT NULL DEFAULT 0,
                     wg_port INTEGER NOT NULL DEFAULT 0,
                     local_port INTEGER NOT NULL DEFAULT 0,
                     group_id TEXT NOT NULL DEFAULT '',
                     routing_rule_id TEXT NOT NULL DEFAULT '',
                     sub_uuid TEXT NOT NULL DEFAULT '',
                     workers INTEGER
                 );
                 INSERT INTO counters (id, main_up_bytes, main_down_bytes) VALUES (1, 10, 20);
                 INSERT INTO passwords (password, ip, name) VALUES ('oldclientpass001', '10.66.67.3', 'Old');",
            )
            .unwrap();
        drop(connection);

        let db = super::load_database(&directory).unwrap();
        assert_eq!(db.passwords["oldclientpass001"].last_online, 0);

        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        assert!(
            columns_of(&connection, "passwords")
                .iter()
                .any(|column| column == "last_online")
        );
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn counters_table_is_gone_after_upgrade() {
        let directory = temp_dir("csqtt-counters-dropped");
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 CREATE TABLE counters (
                     id INTEGER PRIMARY KEY CHECK (id = 1),
                     main_up_bytes INTEGER NOT NULL DEFAULT 0,
                     main_down_bytes INTEGER NOT NULL DEFAULT 0
                 );
                 CREATE TABLE passwords (
                     password TEXT PRIMARY KEY,
                     ip TEXT NOT NULL DEFAULT '',
                     expires_at INTEGER NOT NULL DEFAULT 0,
                     down_bytes INTEGER NOT NULL DEFAULT 0,
                     up_bytes INTEGER NOT NULL DEFAULT 0,
                     last_online INTEGER NOT NULL DEFAULT 0,
                     vk_hash TEXT NOT NULL DEFAULT '',
                     ports TEXT NOT NULL DEFAULT '',
                     is_deactivated INTEGER NOT NULL DEFAULT 0,
                     name TEXT NOT NULL DEFAULT '',
                     vk_hashes TEXT NOT NULL DEFAULT '',
                     vk_token_enabled INTEGER NOT NULL DEFAULT 0,
                     dtls_port INTEGER NOT NULL DEFAULT 0,
                     wg_port INTEGER NOT NULL DEFAULT 0,
                     local_port INTEGER NOT NULL DEFAULT 0,
                     group_id TEXT NOT NULL DEFAULT '',
                     routing_rule_id TEXT NOT NULL DEFAULT '',
                     sub_uuid TEXT NOT NULL DEFAULT '',
                     workers INTEGER
                 );
                 INSERT INTO counters (id, main_up_bytes, main_down_bytes) VALUES (1, 0, 0);
                 INSERT INTO passwords (password, ip, name, last_online) VALUES ('oldclientpass002', '10.66.67.4', 'Old', 123);",
            )
            .unwrap();
        drop(connection);

        let db = super::load_database(&directory).unwrap();
        assert_eq!(db.passwords["oldclientpass002"].last_online, 123);
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        let counters_tables: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'counters'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(counters_tables, 0, "counters must be dropped on upgrade");
        drop(connection);

        let reloaded = super::load_database(&directory).unwrap();
        assert_eq!(reloaded.passwords["oldclientpass002"].last_online, 123);
        let connection = rusqlite::Connection::open(directory.join(super::DATABASE_FILE)).unwrap();
        let counters_tables: i64 = connection
            .query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'counters'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(counters_tables, 0, "reload must not bring counters back");
        let _ = std::fs::remove_dir_all(directory);
    }

    #[tokio::test]
    async fn traffic_persistence_never_lowers_last_online() {
        let directory = temp_dir("csqtt-presence-monotonic");
        let persistence = super::DatabasePersistence::new(directory.clone()).unwrap();
        let mut db = super::Database::default();
        db.passwords.insert(
            "client1234567890".to_owned(),
            super::PasswordEntry {
                ip: "10.66.67.3".to_owned(),
                name: "Client".to_owned(),
                ..super::PasswordEntry::default()
            },
        );
        let revision = persistence.submit(db);
        persistence.wait(revision).await.unwrap();

        let mut fresh = super::TrafficSnapshot::default();
        fresh.passwords.insert(
            "client1234567890".to_owned(),
            super::TrafficCounters {
                up_bytes: 0,
                down_bytes: 0,
                last_online: 300,
            },
        );
        let revision = persistence.submit_traffic(fresh);
        persistence.wait(revision).await.unwrap();

        let mut stale = super::TrafficSnapshot::default();
        stale.passwords.insert(
            "client1234567890".to_owned(),
            super::TrafficCounters {
                up_bytes: 0,
                down_bytes: 0,
                last_online: 100,
            },
        );
        let revision = persistence.submit_traffic(stale);
        persistence.wait(revision).await.unwrap();

        let restored = super::load_database(&directory).unwrap();
        assert_eq!(restored.passwords["client1234567890"].last_online, 300);

        let mut stale_snapshot = restored.clone();
        stale_snapshot
            .passwords
            .get_mut("client1234567890")
            .unwrap()
            .last_online = 50;
        super::save_database(&directory, &stale_snapshot).unwrap();
        let reloaded = super::load_database(&directory).unwrap();
        assert_eq!(reloaded.passwords["client1234567890"].last_online, 300);
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn presence_timestamps_are_not_serialized() {
        let entry = super::PasswordEntry {
            last_online: 123,
            ..super::PasswordEntry::default()
        };
        let value = serde_json::to_value(&entry).unwrap();
        assert!(value.get("last_online").is_none());
    }
}
