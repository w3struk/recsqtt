use crate::model;
use crate::model::ClientGroup;
use crate::model::is_expired;
use crate::model::now;
use crate::model::random_token;
use crate::protocol;
use crate::web_panel::*;
use axum::Json;
use axum::extract::Path;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde::Serialize;

pub(crate) async fn group_clients_get(
    State(state): State<WebState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let db = state.app.db.read().await;
    if !db.groups.contains_key(&id) {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "group not found" })),
        )
            .into_response();
    }
    let host = resolve_client_host(&headers, &state).await;
    let current = now();
    let list: Vec<ClientInfo> = db
        .passwords
        .iter()
        .filter(|(_, entry)| entry.group_id == id)
        .map(|(password, entry)| {
            let client_peer_port = if entry.dtls_port == 0 {
                state.app.listen.port()
            } else {
                entry.dtls_port
            };
            let (active_sessions, live) = live_presence(&state.app.sessions, password);
            let (last_online, _) = protocol::presence_view(entry.last_online, live, current);
            // Resolve per entry: a client override must win even when other
            // members of the same group use the group token.
            let (effective_vk_token, effective_vk_user_id) = resolved_credentials(entry, &db);
            let (link, link_error) = match make_entry_link(
                &host,
                client_peer_port,
                password,
                effective_vk_token,
                effective_vk_user_id,
            ) {
                Ok(link) => (link, String::new()),
                Err(message) => (String::new(), message.to_owned()),
            };
            let (token_id, token_label, token_preview, token_source, has_group_vk_token) =
                client_token_view(entry, &db);
            ClientInfo {
                password: password.clone(),
                down: entry.down_bytes,
                up: entry.up_bytes,
                expires: entry.expires_at,
                active: !entry.is_deactivated && !is_expired(entry),
                active_sessions,
                last_online,
                presence_window_secs: protocol::PRESENCE_WINDOW_SECS,
                server_now: current,
                ports: entry.ports.clone(),
                ip: if entry.ip.is_empty() {
                    "10.66.67.3".to_string()
                } else {
                    entry.ip.clone()
                },
                name: entry.name.clone(),
                peer_port: client_peer_port,
                local_port: entry.local_port,
                group_id: entry.group_id.clone(),
                routing_rule_id: entry.routing_rule_id.clone(),
                link,
                link_error,
                has_group_vk_token,
                token_id,
                token_label,
                token_preview,
                token_source,
                sub_uuid: entry.sub_uuid.clone(),
                workers: entry.workers,
            }
        })
        .collect();
    Json(list).into_response()
}

#[derive(Serialize)]
pub(crate) struct GroupInfo {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) routing_rule_id: String,
    pub(crate) vk_token_user_id: String,
    #[serde(default)]
    pub(crate) has_group_vk_token: bool,
    pub(crate) vk_token_preview: String,
    pub(crate) token_id: String,
    pub(crate) token_label: String,
    pub(crate) token_preview: String,
    pub(crate) token_source: String,
    pub(crate) member_count: usize,
    pub(crate) up: i64,
    pub(crate) down: i64,
    pub(crate) active_sessions: usize,
    /// Group-level default worker limit; 0 means "no default" (the client's
    /// own settings apply).
    pub(crate) workers: u32,
}

/// Group-level token fields: the group always resolves from its own `token_id`
/// (there is no higher level for a group). Returns id, label, preview, source
/// and the paired owner id.
fn group_token_fields(
    group: &ClientGroup,
    db: &model::Database,
) -> (String, String, String, String, String) {
    match group
        .token_id
        .as_deref()
        .and_then(|token_id| db.vk_tokens.get(token_id))
    {
        Some(token) => (
            token.id.clone(),
            token.label.clone(),
            mask_vk_token(&token.token),
            "group".to_owned(),
            token.user_id.clone().unwrap_or_default(),
        ),
        None => (
            String::new(),
            String::new(),
            String::new(),
            "none".to_owned(),
            String::new(),
        ),
    }
}

fn group_public_json(db: &model::Database, id: &str) -> serde_json::Value {
    let group = db.groups.get(id).expect("group exists");
    let (token_id, token_label, token_preview, token_source, vk_token_user_id) =
        group_token_fields(group, db);
    serde_json::json!({
        "id": group.id.clone(),
        "name": group.name.clone(),
        "routing_rule_id": group.routing_rule_id.clone(),
        "has_group_vk_token": !token_id.is_empty(),
        "vk_token_preview": token_preview.clone(),
        "vk_token_user_id": vk_token_user_id,
        "token_id": token_id,
        "token_label": token_label,
        "token_preview": token_preview,
        "token_source": token_source,
        "workers": group.workers.unwrap_or(0),
    })
}

pub(crate) async fn groups_get(State(state): State<WebState>) -> Response {
    let db = state.app.db.read().await;
    let mut list = Vec::new();
    for group in db.groups.values() {
        let mut member_count = 0;
        let mut up = 0i64;
        let mut down = 0i64;
        let mut active_sessions = 0;
        for (_pass, p_entry) in &db.passwords {
            if p_entry.group_id == group.id {
                member_count += 1;
                up += p_entry.up_bytes;
                down += p_entry.down_bytes;
                active_sessions += count_active_sessions(&state.app.sessions, _pass);
            }
        }
        let (token_id, token_label, token_preview, token_source, vk_token_user_id) =
            group_token_fields(group, &db);
        list.push(GroupInfo {
            id: group.id.clone(),
            name: group.name.clone(),
            routing_rule_id: group.routing_rule_id.clone(),
            vk_token_user_id,
            has_group_vk_token: !token_id.is_empty(),
            vk_token_preview: token_preview.clone(),
            token_id,
            token_label,
            token_preview,
            token_source,
            member_count,
            up,
            down,
            active_sessions,
            workers: group.workers.unwrap_or(0),
        });
    }
    Json(list).into_response()
}

#[derive(Deserialize)]
pub(crate) struct CreateGroupRequest {
    pub(crate) name: String,
    /// Tri-state registry reference: absent falls back to the legacy alias,
    /// `null`/`""` clears, an id assigns.
    #[serde(default, deserialize_with = "deserialize_tri_state")]
    pub(crate) vk_token_id: Option<Option<String>>,
    #[serde(default)]
    pub(crate) vk_token: Option<String>,
    #[serde(default)]
    pub(crate) vk_token_user_id: Option<String>,
    /// Group default worker limit: absent/0 means none, 3..=100 sets it.
    #[serde(default)]
    pub(crate) workers: Option<u32>,
}

/// Deserializer for `Option<Option<u32>>`: a missing field becomes `None`, an
/// explicit `null` becomes `Some(None)` and a number becomes
/// `Some(Some(value))`. This is what lets an update distinguish "leave the
/// default alone" from "clear it".
/// Legacy `vk_token` alias on one release: a non-empty token finds-or-creates a
/// registry entry and returns the change; an empty one clears the assignment;
/// an absent field is no change. Existing entries are never rotated or deleted,
/// so a shared registry record keeps serving other groups.
fn legacy_group_token_change(
    db: &mut model::Database,
    token: Option<&str>,
    user_id: Option<&str>,
    label: &str,
) -> Result<Option<Option<String>>, &'static str> {
    let Some(raw) = token else {
        return Ok(None);
    };
    let token = normalize_vk_access_token(raw)?;
    if token.is_empty() {
        return Ok(Some(None));
    }
    let user_id = match user_id {
        Some(raw) => normalize_vk_user_id(raw)?,
        None => None,
    };
    Ok(Some(Some(find_or_create_vk_token(
        db,
        &token,
        user_id.as_deref(),
        label,
    ))))
}

pub(crate) async fn groups_create(
    State(state): State<WebState>,
    Json(request): Json<CreateGroupRequest>,
) -> Response {
    let name = request.name.trim().to_owned();
    if name.is_empty() || name.len() > 64 {
        return (StatusCode::BAD_REQUEST, "invalid group name").into_response();
    }
    let workers = match validate_workers(request.workers) {
        Ok(workers) => workers,
        Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };
    let id = format!("grp_{}", random_token(8));
    let (revision, response) = {
        let mut db = state.app.db.write().await;
        let explicit = match normalize_token_reference(request.vk_token_id.clone(), &db) {
            Ok(requested) => requested,
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        };
        let token_id = match explicit {
            Some(requested) => requested,
            None => match legacy_group_token_change(
                &mut db,
                request.vk_token.as_deref(),
                request.vk_token_user_id.as_deref(),
                &name,
            ) {
                Ok(change) => change.flatten(),
                Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
            },
        };
        db.groups.insert(
            id.clone(),
            ClientGroup {
                id: id.clone(),
                name,
                routing_rule_id: String::new(),
                workers,
                token_id,
            },
        );
        let response = group_public_json(&db, &id);
        (state.app.db_persistence.submit(db.clone()), response)
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    Json(response).into_response()
}

#[derive(Deserialize)]
pub(crate) struct UpdateGroupRequest {
    pub(crate) name: Option<String>,
    pub(crate) routing_rule_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_state")]
    pub(crate) vk_token_id: Option<Option<String>>,
    #[serde(default)]
    pub(crate) vk_token: Option<String>,
    #[serde(default)]
    pub(crate) vk_token_user_id: Option<String>,
    /// Tri-state group default worker limit: absent keeps the current default,
    /// `null`/0 clears it, 3..=100 sets it.
    #[serde(default, deserialize_with = "deserialize_tri_state")]
    pub(crate) workers: Option<Option<u32>>,
}

pub(crate) async fn groups_update(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateGroupRequest>,
) -> Response {
    if let Some(name) = request.name.as_deref() {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            return (StatusCode::BAD_REQUEST, "invalid group name").into_response();
        }
    }
    // A name-only or token-only update must not clear the default: `None` here
    // means "keep", `Some(None)` means "clear", `Some(Some(w))` means "set".
    let next_workers = match request.workers {
        None => None,
        Some(requested) => match validate_workers(requested) {
            Ok(workers) => Some(workers),
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        },
    };
    let (revision, affected) = {
        let mut db = state.app.db.write().await;
        // Снимок «до» строится по ПРЕЖНЕМУ значению привязки: после мутации
        // группа уже не указывает на старое правило, и union собрать было бы
        // нечем. Отдельного прохода по клиентам ради этого не делаем —
        // пересохранение имени или лимита воркеров никого не будит.
        let Some(previous_rule_id) = db
            .groups
            .get(&id)
            .map(|group| group.routing_rule_id.clone())
        else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let next_rule_id = request.routing_rule_id.clone();
        let binding_changed = next_rule_id
            .as_ref()
            .is_some_and(|next| next != &previous_rule_id);
        let before = if binding_changed {
            group_affected_passwords(&db, &id)
        } else {
            Vec::new()
        };
        let label = request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .or_else(|| db.groups.get(&id).map(|group| group.name.clone()))
            .unwrap_or_else(|| "VK-токен группы".to_owned());
        let explicit = match normalize_token_reference(request.vk_token_id.clone(), &db) {
            Ok(requested) => requested,
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        };
        let next_token_id = match explicit {
            Some(requested) => Some(requested),
            None => match legacy_group_token_change(
                &mut db,
                request.vk_token.as_deref(),
                request.vk_token_user_id.as_deref(),
                &label,
            ) {
                Ok(change) => change,
                Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
            },
        };

        {
            // Группа уже проверена выше под тем же write-lock; ветка страхует
            // будущие правки, которые могут удалить её между проверками.
            let Some(group) = db.groups.get_mut(&id) else {
                return StatusCode::NOT_FOUND.into_response();
            };
            if let Some(name) = request.name {
                let n = name.trim();
                if n.is_empty() || n.len() > 64 {
                    return (StatusCode::BAD_REQUEST, "invalid group name").into_response();
                }
                group.name = n.to_string();
            }
            if let Some(r_id) = request.routing_rule_id {
                group.routing_rule_id = r_id;
            }
            if let Some(next) = next_token_id {
                group.token_id = next;
            }
            if let Some(workers) = next_workers {
                group.workers = workers;
            }
        }
        // Union «до» и «после»: участники группы попадают в оба набора (их
        // ожидание определяется членством), а main — только в «до», потому что
        // после снятия привязки его правило уже не совпадает с групповым. Без
        // «до» main остался бы живым туннелем со снятым правилом.
        let affected = if binding_changed {
            merge_affected_passwords(&before, &group_affected_passwords(&db, &id))
        } else {
            Vec::new()
        };
        (state.app.db_persistence.submit(db.clone()), affected)
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    notify_routing_changed_or_log(&state, &affected).await;
    let _ = crate::protocol::broadcast_tunnel_configuration(&state.app).await;
    StatusCode::OK.into_response()
}

pub(crate) async fn groups_delete(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Response {
    let (revision, deleted_passwords) = {
        let mut db = state.app.db.write().await;
        if db.groups.remove(&id).is_none() {
            return StatusCode::NOT_FOUND.into_response();
        }
        let mut deleted = Vec::new();
        db.passwords.retain(|pwd, entry| {
            if entry.group_id == id {
                deleted.push(pwd.clone());
                false
            } else {
                true
            }
        });
        for pwd in &deleted {
            state.app.derived_keys.remove(pwd);
        }
        let rev = state.app.db_persistence.submit(db.clone());
        (rev, deleted)
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    // Уведомление о смене правила здесь не нужно и не могло бы сработать:
    // участники группы удаляются вместе с ней, а `drop_password_sessions`
    // уничтожает ровно те сессии, которым notice был бы адресован. Выживших
    // клиентов, чьё разрешённое правило изменилось бы, нет: через группу
    // резолвятся только её участники (все удалены). Удалённые клиенты при
    // переподключении не пройдут аутентификацию; остальные получат актуальное
    // решение обычным `GETCONF`. Тот же случай, что `client_unbind`/`client_delete`.
    for pwd in &deleted_passwords {
        crate::protocol::drop_password_sessions(&state.app, pwd).await;
    }
    if let Err(message) = refresh_credentials_report(&state).await {
        let warning = format!("saved but reload failed: {message}");
        return (StatusCode::OK, [("x-csqtt-reload-error", warning)], "saved").into_response();
    }
    StatusCode::OK.into_response()
}
