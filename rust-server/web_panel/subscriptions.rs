use crate::App;
use crate::model;
use crate::web_assets::CLIENT_SUB_HTML;
use crate::web_panel::*;
use axum::Json;
use axum::extract::Extension;
use axum::extract::Path;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::response::Html;
use axum::response::IntoResponse;
use axum::response::Response;
use std::sync::Arc;

pub(crate) fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Единственное определение «подписка известна»: его используют JSON-эндпоинт,
/// стелс-фильтр plain-HTTP и ассеты страниц подписки. Одна блокировка на
/// проверку — прежние копии брали её дважды. Capability-UUID бывает только
/// клиентским: групповых подписок нет.
pub(crate) async fn known_sub_uuid(app: &App, uuid: &str) -> bool {
    let uuid = uuid.trim();
    if uuid.is_empty() {
        return false;
    }
    let db = app.db.read().await;
    db.passwords
        .values()
        .any(|entry| !entry.sub_uuid.is_empty() && entry.sub_uuid == uuid)
}

/// Базовый путь capability-страницы: ассеты подставляются абсолютно, потому
/// что панель раздаёт ссылку без завершающего слэша (`/{uuid}/sub`), и
/// относительный `../` там разрешился бы в корень.
pub(crate) fn sub_asset_base(sub_uuid: &str) -> String {
    html_escape(&format!("/{}", sub_uuid.trim()))
}

pub(crate) fn render_client_sub_html(
    client_name: &str,
    csqtt_link: &str,
    asset_base: &str,
) -> String {
    let name_esc = html_escape(client_name);
    let link_esc = html_escape(csqtt_link);
    CLIENT_SUB_HTML
        .replace("__ASSET_BASE__", asset_base)
        .replace("__CLIENT_NAME__", &name_esc)
        .replace("__CSQTT_LINK__", &link_esc)
}

pub(crate) async fn client_sub_page(
    State(state): State<WebState>,
    Path(sub_uuid): Path<String>,
    headers: HeaderMap,
    token: Option<Extension<Arc<StealthAbortController>>>,
) -> Response {
    let sub_uuid = sub_uuid.trim();
    if sub_uuid.is_empty() {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    }
    let db = state.app.db.read().await;
    let host = resolve_client_host(&headers, &state).await;

    let client_entry = db
        .passwords
        .iter()
        .find(|(_, entry)| !entry.sub_uuid.is_empty() && entry.sub_uuid == sub_uuid);
    let Some((password, entry)) = client_entry else {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    };
    let client_peer_port = if entry.dtls_port == 0 {
        state.app.listen.port()
    } else {
        entry.dtls_port
    };
    // Public pages embed the client's own token first, then its group's; there
    // is no shared fallback.
    let (group_token, group_user_id) = match resolve(entry, &db) {
        Some((token, _)) => (
            token.token.as_str(),
            token.user_id.as_deref().unwrap_or_default(),
        ),
        None => return (StatusCode::CONFLICT, SUBSCRIPTION_TOKEN_REQUIRED).into_response(),
    };
    let link = match make_entry_link(
        &host,
        client_peer_port,
        password,
        group_token,
        group_user_id,
    ) {
        Ok(link) => link,
        Err(message) => return (StatusCode::CONFLICT, message).into_response(),
    };
    let client_name = if entry.name.is_empty() {
        "Клиент".to_string()
    } else {
        entry.name.clone()
    };
    let asset_base = sub_asset_base(sub_uuid);
    Html(render_client_sub_html(&client_name, &link, &asset_base)).into_response()
}

pub(crate) async fn client_sub_json(
    State(state): State<WebState>,
    Path(sub_uuid): Path<String>,
    headers: HeaderMap,
    token: Option<Extension<Arc<StealthAbortController>>>,
) -> Response {
    let sub_uuid = sub_uuid.trim();
    if sub_uuid.is_empty() {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    }
    let db = state.app.db.read().await;
    let host = resolve_client_host(&headers, &state).await;

    let client_entry = db
        .passwords
        .iter()
        .find(|(_, entry)| !entry.sub_uuid.is_empty() && entry.sub_uuid == sub_uuid);
    let Some((password, entry)) = client_entry else {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    };
    let client_peer_port = if entry.dtls_port == 0 {
        state.app.listen.port()
    } else {
        entry.dtls_port
    };
    let (group_token, group_user_id) = match resolve(entry, &db) {
        Some((token, _)) => (
            token.token.as_str(),
            token.user_id.as_deref().unwrap_or_default(),
        ),
        None => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "ok": false, "error": SUBSCRIPTION_TOKEN_REQUIRED })),
            )
                .into_response();
        }
    };
    let link = match make_entry_link(
        &host,
        client_peer_port,
        password,
        group_token,
        group_user_id,
    ) {
        Ok(link) => link,
        Err(message) => {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({ "ok": false, "error": message })),
            )
                .into_response();
        }
    };
    let client_name = if entry.name.is_empty() {
        "Клиент".to_string()
    } else {
        entry.name.clone()
    };
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "name": client_name,
            "link": link,
            "sub_uuid": entry.sub_uuid,
        })),
    )
        .into_response()
}

pub(crate) async fn universal_sub_json(
    State(state): State<WebState>,
    Path(uuid): Path<String>,
    headers: HeaderMap,
    token: Option<Extension<Arc<StealthAbortController>>>,
) -> Response {
    let trimmed = uuid.trim();
    if trimmed.is_empty() {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    }
    if !known_sub_uuid(&state.app, trimmed).await {
        if let Some(Extension(ctrl)) = token {
            ctrl.abort();
        }
        return stealth_abort_response();
    }
    client_sub_json(State(state), Path(uuid), headers, token).await
}

pub(crate) async fn client_sub_link_regenerate(
    State(state): State<WebState>,
    Path(password): Path<String>,
) -> Response {
    let (revision, new_sub) = {
        let mut db = state.app.db.write().await;
        if let Some(entry) = db.passwords.get_mut(&password) {
            entry.sub_uuid = model::random_uuid_v4();
            let new_sub = entry.sub_uuid.clone();
            let rev = state.app.db_persistence.submit(db.clone());
            (rev, new_sub)
        } else {
            return StatusCode::NOT_FOUND.into_response();
        }
    };
    if let Err(response) = wait_for_persistence(&state, revision).await {
        return response;
    }
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "ok": true,
            "sub_uuid": new_sub
        })),
    )
        .into_response()
}
