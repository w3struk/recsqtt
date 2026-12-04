use crate::model;
use crate::web_panel::*;
use axum::Json;
use axum::extract::Path;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Deserialize;
use serde::Deserializer;

/// Every VK link and subscription needs an effective token: there is no direct
/// mode. The client's own registry entry wins, then its group's; having neither
/// is an error.
pub(crate) const VK_TOKEN_MISSING: &str = "нужен VK-токен клиента или группы";

/// The install-wide token was replaced by the registry; callers that still try
/// to set it are pointed at the new location instead of a silent no-op.
pub(crate) const VK_REGISTRY_HINT: &str =
    "VK-токен больше не задаётся глобально: используйте реестр токенов";

/// A public subscription embeds only a token that is explicitly assigned to
/// the client or its group. There is no shared fallback, so the same message as
/// the link builder is used.
pub(crate) const SUBSCRIPTION_TOKEN_REQUIRED: &str = VK_TOKEN_MISSING;

/// Which level supplied the effective token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenSource {
    Client,
    Group,
}

impl TokenSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Client => "client",
            Self::Group => "group",
        }
    }
}

pub(crate) fn normalize_vk_access_token(raw: &str) -> Result<String, &'static str> {
    let token = raw.trim();
    if token.is_empty() {
        return Ok(String::new());
    }
    if token.len() > 4096 || token.chars().any(char::is_whitespace) {
        return Err("VK token is too long or contains whitespace");
    }
    Ok(token.to_owned())
}

/// A VK user id is entered by hand in the panel: digits only, 1 to 20 of them.
/// Empty input is valid and means "not set"; it is not an error.
pub(crate) fn normalize_vk_user_id(raw: &str) -> Result<Option<String>, &'static str> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 20 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err("VK user id must be 1 to 20 digits");
    }
    Ok(Some(value.to_owned()))
}

/// Deserializer for `Option<Option<String>>`: a missing field becomes `None`,
/// an explicit `null` becomes `Some(None)` and a string becomes
/// `Some(Some(value))`. This is what lets an update distinguish "leave the
/// assignment alone" from "clear it".
pub(crate) fn deserialize_tri_state<'de, D, T>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Normalizes a tri-state token reference: absent means keep, `null`/`""` means
/// clear, anything else must name an existing registry entry.
pub(crate) fn normalize_token_reference(
    requested: Option<Option<String>>,
    db: &model::Database,
) -> Result<Option<Option<String>>, &'static str> {
    let Some(value) = requested else {
        return Ok(None);
    };
    let Some(value) = value else {
        return Ok(Some(None));
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(Some(None));
    }
    if !db.vk_tokens.contains_key(value) {
        return Err("VK-токен не найден в реестре");
    }
    Ok(Some(Some(value.to_owned())))
}

/// Effective token for a stored client: its own `token_id` first, then its
/// group's. Dangling references fall through to the group rather than failing
/// the whole link.
pub(crate) fn resolve<'a>(
    entry: &model::PasswordEntry,
    db: &'a model::Database,
) -> Option<(&'a model::VkToken, TokenSource)> {
    if let Some(token_id) = entry.token_id.as_deref()
        && !token_id.trim().is_empty()
        && let Some(token) = db.vk_tokens.get(token_id)
    {
        return Some((token, TokenSource::Client));
    }
    let group_id = entry.group_id.trim();
    if !group_id.is_empty()
        && let Some(group) = db.groups.get(group_id)
        && let Some(token_id) = group.token_id.as_deref()
        && !token_id.trim().is_empty()
        && let Some(token) = db.vk_tokens.get(token_id)
    {
        return Some((token, TokenSource::Group));
    }
    None
}

/// Token and owner a link must carry for a stored client. Empty strings mean
/// `resolve` found nothing; `make_client_link` turns that into the missing-token
/// error.
pub(crate) fn resolved_credentials<'a>(
    entry: &model::PasswordEntry,
    db: &'a model::Database,
) -> (&'a str, &'a str) {
    match resolve(entry, db) {
        Some((token, _)) => (
            token.token.as_str(),
            token.user_id.as_deref().unwrap_or_default(),
        ),
        None => ("", ""),
    }
}

/// Find-or-create helper used by legacy group aliases, transfers and the API.
/// Dedupe is by the `(token, user_id)` pair: the same string with another owner
/// is a separate entry. Returns the registry id.
pub(crate) fn find_or_create_vk_token(
    db: &mut model::Database,
    token: &str,
    user_id: Option<&str>,
    label: &str,
) -> String {
    let user_id = user_id.map(str::trim).filter(|value| !value.is_empty());
    if let Some(existing) = db
        .vk_tokens
        .values()
        .find(|entry| entry.token == token && entry.user_id.as_deref() == user_id)
    {
        return existing.id.clone();
    }
    let id = fresh_vk_token_id(db);
    db.vk_tokens.insert(
        id.clone(),
        model::VkToken {
            id: id.clone(),
            label: if label.trim().is_empty() {
                "VK-токен".to_owned()
            } else {
                label.trim().to_owned()
            },
            user_id: user_id.map(str::to_owned),
            token: token.to_owned(),
        },
    );
    id
}

pub(crate) fn fresh_vk_token_id(db: &model::Database) -> String {
    loop {
        let id = format!("vkt_{}", model::random_token(8));
        if !db.vk_tokens.contains_key(&id) {
            return id;
        }
    }
}

fn token_public_json(token: &model::VkToken) -> serde_json::Value {
    serde_json::json!({
        "id": token.id.clone(),
        "label": token.label.clone(),
        "user_id": token.user_id.clone(),
        "preview": mask_vk_token(&token.token),
    })
}

#[derive(Deserialize)]
pub(crate) struct CreateVkTokenRequest {
    #[serde(default)]
    pub(crate) label: String,
    pub(crate) token: String,
    #[serde(default)]
    pub(crate) user_id: Option<String>,
}

pub(crate) async fn vk_tokens_get(State(state): State<WebState>) -> Response {
    let db = state.app.db.read().await;
    let list: Vec<serde_json::Value> = db.vk_tokens.values().map(token_public_json).collect();
    Json(list).into_response()
}

pub(crate) async fn vk_tokens_create(
    State(state): State<WebState>,
    Json(request): Json<CreateVkTokenRequest>,
) -> Response {
    let label = request.label.trim();
    if label.is_empty() || label.chars().count() > 64 {
        return (StatusCode::BAD_REQUEST, "invalid token label").into_response();
    }
    let token = match normalize_vk_access_token(&request.token) {
        Ok(token) if !token.is_empty() => token,
        Ok(_) => return (StatusCode::BAD_REQUEST, "VK token is required").into_response(),
        Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
    };
    let user_id = match request.user_id.as_deref() {
        Some(raw) => match normalize_vk_user_id(raw) {
            Ok(value) => value,
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        },
        None => None,
    };
    let (revision, response) = {
        let mut db = state.app.db.write().await;
        if db
            .vk_tokens
            .values()
            .any(|entry| entry.token == token && entry.user_id == user_id)
        {
            return (StatusCode::CONFLICT, "VK token already exists").into_response();
        }
        let id = fresh_vk_token_id(&db);
        db.vk_tokens.insert(
            id.clone(),
            model::VkToken {
                id: id.clone(),
                label: label.to_owned(),
                user_id,
                token,
            },
        );
        let response = token_public_json(db.vk_tokens.get(&id).expect("inserted vk token"));
        (state.app.db_persistence.submit(db.clone()), response)
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    Json(response).into_response()
}

#[derive(Deserialize)]
pub(crate) struct UpdateVkTokenRequest {
    #[serde(default)]
    pub(crate) label: Option<String>,
    #[serde(default)]
    pub(crate) token: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_state")]
    pub(crate) user_id: Option<Option<String>>,
}

pub(crate) async fn vk_tokens_update(
    State(state): State<WebState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateVkTokenRequest>,
) -> Response {
    let requested_token = match request.token.as_deref() {
        Some(raw) => {
            let token = match normalize_vk_access_token(raw) {
                Ok(token) => token,
                Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
            };
            if token.is_empty() {
                return (StatusCode::BAD_REQUEST, "VK token is required").into_response();
            }
            Some(token)
        }
        None => None,
    };
    let requested_user_id = match request.user_id {
        Some(Some(raw)) => match normalize_vk_user_id(&raw) {
            Ok(value) => Some(value),
            Err(message) => return (StatusCode::BAD_REQUEST, message).into_response(),
        },
        Some(None) => Some(None),
        None => None,
    };
    let label = match request.label {
        Some(label) => {
            let label = label.trim().to_owned();
            if label.is_empty() || label.chars().count() > 64 {
                return (StatusCode::BAD_REQUEST, "invalid token label").into_response();
            }
            Some(label)
        }
        None => None,
    };
    let (revision, response) = {
        let mut db = state.app.db.write().await;
        let Some(existing) = db.vk_tokens.get(&id) else {
            return StatusCode::NOT_FOUND.into_response();
        };
        let next_token = requested_token.unwrap_or_else(|| existing.token.clone());
        let next_user_id = if existing.token != next_token {
            // A new secret without an explicit owner clears the old one.
            requested_user_id.clone().unwrap_or(None)
        } else {
            requested_user_id
                .clone()
                .unwrap_or_else(|| existing.user_id.clone())
        };
        let next_label = label.unwrap_or_else(|| existing.label.clone());
        let duplicate = db.vk_tokens.values().any(|entry| {
            entry.id != id && entry.token == next_token && entry.user_id == next_user_id
        });
        if duplicate {
            return (StatusCode::CONFLICT, "VK token already exists").into_response();
        }
        let token = db.vk_tokens.get_mut(&id).expect("checked vk token");
        token.label = next_label;
        token.token = next_token;
        token.user_id = next_user_id;
        let response = token_public_json(db.vk_tokens.get(&id).expect("updated vk token"));
        (state.app.db_persistence.submit(db.clone()), response)
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    Json(response).into_response()
}

pub(crate) async fn vk_tokens_delete(
    State(state): State<WebState>,
    Path(id): Path<String>,
) -> Response {
    let revision = {
        let mut db = state.app.db.write().await;
        if db.vk_tokens.remove(&id).is_none() {
            return StatusCode::NOT_FOUND.into_response();
        }
        for group in db.groups.values_mut() {
            if group.token_id.as_deref() == Some(id.as_str()) {
                group.token_id = None;
            }
        }
        for entry in db.passwords.values_mut() {
            if entry.token_id.as_deref() == Some(id.as_str()) {
                entry.token_id = None;
            }
        }
        state.app.db_persistence.submit(db.clone())
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    Json(serde_json::json!({ "ok": true })).into_response()
}

/// Shows only the edges of a token: the full token never leaves the DB.
pub(crate) fn mask_vk_token(token: &str) -> String {
    let chars: Vec<char> = token.chars().collect();
    if chars.len() <= 12 {
        return "…".to_owned();
    }
    let head: String = chars[..6].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use super::mask_vk_token;

    #[test]
    fn mask_keeps_only_the_edges() {
        assert_eq!(mask_vk_token("vk1.abcdefghijklmnop"), "vk1.ab…mnop");
        assert_eq!(mask_vk_token("short"), "…");
        assert_eq!(mask_vk_token(""), "…");
    }
}
