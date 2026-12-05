use crate::log_event;
use crate::model;
use crate::model::ClientGroup;
use crate::model::PasswordEntry;
use crate::model::RoutingRule;
use crate::model::VkToken;
use crate::model::now;
use crate::web_panel::*;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde::Serialize;

/// Version 4: VK credentials live in the registry and groups/clients reference
/// an entry by `token_id`. The registry entry is named by its mandatory VK user
/// id; there is no label. The full secret is exported (the endpoint is
/// auth-gated) so a restore does not lose tokens.
#[derive(Serialize)]
pub(crate) struct ServerExportData {
    pub(crate) version: u32,
    pub(crate) exported_at: i64,
    pub(crate) dns: String,
    pub(crate) dns_provider: String,
    pub(crate) auto_restart_interval_hours: Option<u8>,
    pub(crate) vk_tokens: std::collections::BTreeMap<String, VkToken>,
    pub(crate) groups: std::collections::BTreeMap<String, ClientGroup>,
    pub(crate) routing_rules: std::collections::BTreeMap<String, RoutingRule>,
    pub(crate) clients: Vec<ExportClientEntry>,
}

/// Accepted import payload. Missing `version` means v2. Unknown or future
/// fields are ignored rather than rejected.
#[derive(Deserialize)]
pub(crate) struct ServerImportConfig {
    // Not used by the importer, but keeps the payload shape of a real export:
    // a body without it is rejected instead of importing an empty config.
    #[allow(dead_code)]
    pub(crate) exported_at: i64,
    #[serde(default = "default_import_version")]
    pub(crate) version: u32,
    #[serde(default)]
    pub(crate) dns: String,
    #[serde(default)]
    pub(crate) dns_provider: String,
    #[serde(default)]
    pub(crate) auto_restart_interval_hours: Option<u8>,
    /// v2 install-wide token; only read to seed the registry on import.
    #[serde(default)]
    pub(crate) vk_access_token: String,
    #[serde(default)]
    pub(crate) vk_access_token_user_id: String,
    #[serde(default)]
    pub(crate) vk_tokens: std::collections::BTreeMap<String, VkToken>,
    #[serde(default)]
    pub(crate) groups: std::collections::BTreeMap<String, ImportGroup>,
    #[serde(default)]
    pub(crate) routing_rules: std::collections::BTreeMap<String, RoutingRule>,
    #[serde(default)]
    pub(crate) clients: Vec<ExportClientEntry>,
}

fn default_import_version() -> u32 {
    2
}

/// Import-side group: the current shape plus the v2 legacy token alias. The
/// alias is not part of `ClientGroup` any more, so it must be captured here to
/// survive a v2 import.
#[derive(Deserialize)]
pub(crate) struct ImportGroup {
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) routing_rule_id: String,
    #[serde(default)]
    pub(crate) workers: Option<u32>,
    #[serde(default)]
    pub(crate) token_id: Option<String>,
    #[serde(default)]
    pub(crate) vk_token: Option<String>,
    #[serde(default)]
    pub(crate) vk_token_user_id: Option<String>,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct ExportClientEntry {
    pub(crate) password: String,
    pub(crate) name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(crate) telegram_id: String,
    pub(crate) expires_at: i64,
    pub(crate) down_bytes: i64,
    pub(crate) up_bytes: i64,
    #[serde(default)]
    pub(crate) ports: String,
    #[serde(default)]
    pub(crate) dtls_port: u16,
    #[serde(default)]
    pub(crate) local_port: u16,
    #[serde(default)]
    pub(crate) group_id: String,
    #[serde(default)]
    pub(crate) routing_rule_id: String,
    #[serde(default)]
    pub(crate) is_deactivated: bool,
    #[serde(default)]
    pub(crate) sub_uuid: String,
    #[serde(default)]
    pub(crate) workers: Option<u32>,
    #[serde(default)]
    pub(crate) ip: String,
    #[serde(default)]
    pub(crate) token_id: Option<String>,
}

pub(crate) async fn api_export_get(State(state): State<WebState>) -> impl IntoResponse {
    let db = state.app.db.read().await;
    let clients: Vec<ExportClientEntry> = db
        .passwords
        .iter()
        .map(|(pwd, entry)| ExportClientEntry {
            password: pwd.clone(),
            name: entry.name.clone(),
            telegram_id: entry.telegram_id.clone(),
            expires_at: entry.expires_at,
            down_bytes: entry.down_bytes,
            up_bytes: entry.up_bytes,
            ports: entry.ports.clone(),
            dtls_port: entry.dtls_port,
            local_port: entry.local_port,
            group_id: entry.group_id.clone(),
            routing_rule_id: entry.routing_rule_id.clone(),
            is_deactivated: entry.is_deactivated,
            sub_uuid: entry.sub_uuid.clone(),
            workers: entry.workers,
            ip: entry.ip.clone(),
            token_id: entry.token_id.clone(),
        })
        .collect();
    let export = ServerExportData {
        version: 4,
        exported_at: now(),
        dns: db.dns.clone(),
        dns_provider: db.dns_provider.clone(),
        auto_restart_interval_hours: db.auto_restart_interval_hours,
        vk_tokens: db.vk_tokens.clone(),
        groups: db.groups.clone(),
        routing_rules: db.routing_rules.clone(),
        clients,
    };
    Json(export)
}

/// Merge one imported registry entry into the local DB. Dedupe is by
/// `(token, user_id)`: a hit reuses the local id, a new pair is inserted under
/// its exported id unless that id already belongs to a different credential.
fn merge_imported_token(
    db: &mut model::Database,
    token: &VkToken,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let Some(user_id) = model::normalize_optional_vk_user_id(&token.user_id) else {
        let source = if token.id.trim().is_empty() {
            "(без id)"
        } else {
            token.id.trim()
        };
        warnings.push(format!(
            "VK-токен {source} без корректного user id не импортирован"
        ));
        return None;
    };
    if let Some(existing) = db
        .vk_tokens
        .values()
        .find(|entry| entry.token == token.token && entry.user_id == user_id)
    {
        return Some(existing.id.clone());
    }
    let source_id = token.id.trim();
    let id = if source_id.is_empty() || db.vk_tokens.contains_key(source_id) {
        fresh_vk_token_id(db)
    } else {
        source_id.to_owned()
    };
    db.vk_tokens.insert(
        id.clone(),
        VkToken {
            id: id.clone(),
            user_id,
            token: token.token.clone(),
        },
    );
    Some(id)
}

fn remap_token_reference(
    value: Option<String>,
    id_map: &std::collections::BTreeMap<String, String>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let id = value?;
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    match id_map.get(id) {
        Some(local) => Some(local.clone()),
        None => {
            warnings.push(format!("VK-токен {id} не найден: ссылка снята"));
            None
        }
    }
}

fn legacy_group_token_id(
    db: &mut model::Database,
    group: &ImportGroup,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let token = normalize_vk_access_token(group.vk_token.as_deref().unwrap_or_default())
        .unwrap_or_default();
    if token.is_empty() {
        return None;
    }
    let user_id =
        model::normalize_optional_vk_user_id(group.vk_token_user_id.as_deref().unwrap_or_default());
    let Some(user_id) = user_id else {
        warnings.push(format!(
            "v2: VK-токен группы {} без корректного user id не импортирован",
            group.name
        ));
        return None;
    };
    Some(find_or_create_vk_token(db, &token, &user_id))
}

#[derive(Deserialize)]
pub(crate) struct ServerImportPayload {
    #[serde(default)]
    pub(crate) import_clients: Option<bool>,
    #[serde(default)]
    pub(crate) import_settings: Option<bool>,
    #[serde(default)]
    pub(crate) config: Option<serde_json::Value>,
    #[serde(flatten)]
    pub(crate) direct_config: serde_json::Map<String, serde_json::Value>,
}

pub(crate) async fn api_import_post(
    State(state): State<WebState>,
    Json(payload): Json<ServerImportPayload>,
) -> Response {
    let config_value = match payload.config {
        Some(config) => config,
        None => serde_json::Value::Object(payload.direct_config),
    };
    let Ok(export) = serde_json::from_value::<ServerImportConfig>(config_value) else {
        return (StatusCode::BAD_REQUEST, "invalid or empty config").into_response();
    };
    let do_clients = payload.import_clients.unwrap_or(true);
    let do_settings = payload.import_settings.unwrap_or(true);
    let mut added_clients = 0usize;
    let mut applied_dns = None;
    let mut applied_interval = None;

    for (rid, rule) in &export.routing_rules {
        if let Err(message) = crate::protocol::validate_routing_rule(rule) {
            log_event(
                &state.app,
                "WARN",
                "import",
                &format!("routing rule {rid} rejected: {message}"),
            );
            return (StatusCode::BAD_REQUEST, format!("правило {rid}: {message}")).into_response();
        }
    }

    let is_v3 = export.version >= 3;
    let (revision, warnings) = {
        let mut db = state.app.db.write().await;
        let mut warnings: Vec<String> = Vec::new();
        if !do_clients && !is_v3 && !export.vk_access_token.trim().is_empty() {
            warnings.push("v2: VK-токен не импортирован без import_clients".to_owned());
        }
        if do_clients {
            // Registry first: groups and clients reference it by id.
            let mut id_map: std::collections::BTreeMap<String, String> = Default::default();
            if is_v3 {
                for token in export.vk_tokens.values() {
                    let Some(local_id) = merge_imported_token(&mut db, token, &mut warnings) else {
                        continue;
                    };
                    let source_id = token.id.trim();
                    if !source_id.is_empty() {
                        id_map.insert(source_id.to_owned(), local_id);
                    }
                }
            }
            let legacy_global_id = if is_v3 || export.vk_access_token.trim().is_empty() {
                None
            } else if let Some(user_id) =
                model::normalize_optional_vk_user_id(&export.vk_access_token_user_id)
            {
                Some(find_or_create_vk_token(
                    &mut db,
                    export.vk_access_token.trim(),
                    &user_id,
                ))
            } else {
                warnings.push("v2: VK-токен без корректного user id не импортирован".to_owned());
                None
            };

            for (gid, group) in export.groups {
                let token_id = if is_v3 {
                    remap_token_reference(group.token_id, &id_map, &mut warnings)
                } else {
                    legacy_group_token_id(&mut db, &group, &mut warnings)
                        .or_else(|| legacy_global_id.clone())
                };
                let id = if group.id.trim().is_empty() {
                    gid.clone()
                } else {
                    group.id
                };
                db.groups.entry(gid).or_insert(ClientGroup {
                    id,
                    name: group.name,
                    routing_rule_id: group.routing_rule_id,
                    workers: group.workers,
                    token_id,
                });
            }

            for c in export.clients {
                if db.passwords.contains_key(&c.password) {
                    continue;
                }
                let token_id = if is_v3 {
                    remap_token_reference(c.token_id, &id_map, &mut warnings)
                } else {
                    let group_has_token = !c.group_id.trim().is_empty()
                        && db
                            .groups
                            .get(c.group_id.trim())
                            .and_then(|group| group.token_id.as_ref())
                            .is_some();
                    if group_has_token {
                        None
                    } else {
                        legacy_global_id.clone()
                    }
                };
                let sub_uuid = if c.sub_uuid.trim().is_empty() {
                    model::random_uuid_v4()
                } else {
                    c.sub_uuid
                };
                let ip = model::import_ip(&db, &c.ip);
                let client_name = if c.name.trim().is_empty()
                    || model::is_client_name_taken(
                        model::existing_client_names_in_scope(&db, &c.group_id, None),
                        &c.name,
                    ) {
                    model::generate_unique_client_name(model::existing_client_names_in_scope(
                        &db,
                        &c.group_id,
                        None,
                    ))
                } else {
                    c.name
                };
                db.passwords.insert(
                    c.password.clone(),
                    PasswordEntry {
                        ip,
                        expires_at: c.expires_at,
                        down_bytes: c.down_bytes,
                        up_bytes: c.up_bytes,
                        last_online: 0,
                        ports: c.ports,
                        is_deactivated: c.is_deactivated,
                        name: client_name,
                        telegram_id: c.telegram_id,
                        dtls_port: c.dtls_port,
                        wg_port: 0,
                        local_port: c.local_port,
                        group_id: c.group_id,
                        routing_rule_id: c.routing_rule_id,
                        sub_uuid,
                        workers: c.workers.filter(|&w| (3..=100).contains(&w)),
                        token_id,
                    },
                );
                added_clients += 1;
            }
            for (rid, r) in export.routing_rules {
                db.routing_rules.entry(rid).or_insert(r);
            }
        }
        if do_settings {
            if !export.dns.is_empty() {
                let (dns, dns_provider) =
                    normalize_dns_selection(&export.dns, &export.dns_provider);
                applied_dns = (db.dns != dns).then(|| dns.clone());
                db.dns = dns;
                db.dns_provider = dns_provider;
            }
            if let Some(hours) = export.auto_restart_interval_hours {
                db.set_auto_restart_interval_hours(hours);
                applied_interval = Some(hours);
            }
        }
        (state.app.db_persistence.submit(db.clone()), warnings)
    };

    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    if let Some(dns) = applied_dns {
        *state.app.dns.write().await = dns;
        let _ = crate::protocol::broadcast_tunnel_configuration(&state.app).await;
    }
    if let Some(hours) = applied_interval {
        state.app.auto_restart_interval_tx.send_replace(hours);
    }
    let _ = refresh_credentials_report(&state).await;

    Json(serde_json::json!({
        "ok": true,
        "added_clients": added_clients,
        "settings_imported": do_settings,
        "warnings": warnings,
    }))
    .into_response()
}
