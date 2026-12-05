use super::*;

#[tokio::test]
async fn clients_list_includes_owner_as_regular_client() {
    let mut db = Database::default();
    db.passwords.insert(
        "OwnerMainPass123".to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            name: "Владелец".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    let clients = list.as_array().unwrap();
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0]["password"], "OwnerMainPass123");
    assert_eq!(clients[0]["name"], "Владелец");
    assert_eq!(clients[0]["ip"], "10.66.67.2");
    assert_eq!(clients[0]["active"], true);
}

#[tokio::test]
async fn clients_list_does_not_invent_dot3_for_empty_ip() {
    let mut db = Database::default();
    db.passwords.insert(
        "EmptyIpClient12".to_owned(),
        PasswordEntry {
            name: "Без адреса".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    // Fixture repairs empty addresses on startup; clear it afterwards to
    // observe what the panel does with a genuinely empty entry.
    fixture
        .app
        .db
        .write()
        .await
        .passwords
        .get_mut("EmptyIpClient12")
        .unwrap()
        .ip
        .clear();
    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["ip"], "");
}

#[tokio::test]
async fn clients_get_with_empty_database_returns_empty_list() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list, json!([]));

    fixture.app.db.write().await.vk_tokens.insert(
        "vkt_any".to_owned(),
        model::VkToken {
            id: "vkt_any".to_owned(),
            user_id: "1".to_owned(),
            token: "vk1.any-token".to_owned(),
        },
    );
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({
                "name": "Первый",
                "days": 0,
                "vk_token_id": "vkt_any",
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "Первый");
}

#[tokio::test]
async fn owner_is_mutable_through_regular_handlers() {
    const OWNER: &str = "OwnerMainPass123";
    let mut db = Database::default();
    db.passwords.insert(
        "OwnerMainPass123".to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            name: "Владелец".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let original_sub = fixture.app.db.read().await.passwords[OWNER]
        .sub_uuid
        .clone();

    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{OWNER}"),
            serde_json::to_vec(&json!({
                "name": "Владелец",
                "days": 30,
                "workers": 0,
                "group_id": "",
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    for path in [
        format!("/api/clients/{OWNER}/toggle"),
        format!("/api/clients/{OWNER}/reset-traffic"),
        format!("/api/clients/{OWNER}/unbind"),
    ] {
        let response = fixture.request("POST", &path, Vec::new()).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{OWNER}/extend"),
            br#"{"days":30}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{OWNER}/sub-link/regenerate"),
            Vec::new(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = fixture
        .request("POST", "/api/groups", br#"{"name":"Owner group"}"#.to_vec())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    let response = fixture
        .request(
            "POST",
            "/api/clients/batch-group",
            serde_json::to_vec(&json!({
                "passwords": [OWNER],
                "group_id": group_id,
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = fixture
        .request(
            "POST",
            "/api/routing-rules",
            serde_json::to_vec(&json!({
                "name": "Owner rule",
                "assigned_clients": [OWNER],
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let rule: Value = serde_json::from_slice(&body).unwrap();
    let rule_id = rule["id"].as_str().unwrap().to_owned();

    for (path, body) in [
        (
            "/api/clients/batch-toggle",
            serde_json::to_vec(&json!({"passwords": [OWNER], "active": true})).unwrap(),
        ),
        (
            "/api/clients/batch-extend",
            serde_json::to_vec(&json!({"passwords": [OWNER], "days": 1})).unwrap(),
        ),
        (
            "/api/clients/batch-reset-traffic",
            serde_json::to_vec(&json!({"passwords": [OWNER]})).unwrap(),
        ),
    ] {
        let response = fixture.request("POST", path, body).await;
        assert_eq!(response.status(), StatusCode::OK, "{path}");
    }

    let db = fixture.app.db.read().await;
    let entry = &db.passwords[OWNER];
    assert_eq!(entry.name, "Владелец");
    assert_eq!(entry.group_id, group_id);
    assert_eq!(entry.routing_rule_id, rule_id);
    assert!(entry.expires_at > model::now());
    assert_ne!(entry.sub_uuid, original_sub);
    assert!(!entry.is_deactivated);
}

#[tokio::test]
async fn deactivated_owner_is_inactive_in_panel_and_denied_in_tunnel() {
    const OWNER: &str = "OwnerMainPass123";
    let mut db = Database::default();
    db.passwords.insert(
        "OwnerMainPass123".to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            name: "Владелец".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let session = crate::protocol::Session::new(
        7,
        "127.0.0.1:40000".parse().unwrap(),
        OWNER,
        1,
        "owner-session-salt",
        false,
        fixture.app.stream_debug_active.clone(),
        model::now() as u64,
    );
    fixture.app.sessions.insert(session.id, session);

    let response = fixture
        .request("POST", &format!("/api/clients/{OWNER}/toggle"), Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // Deactivation resolves through the ordinary `passwords` entry, so the
    // tunnel teardown drops the owner's live session just like a client's.
    assert!(fixture.app.sessions.is_empty());

    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["password"], OWNER);
    assert_eq!(list[0]["active"], false);

    let response = fixture
        .request("GET", &format!("/api/clients/{OWNER}"), Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let info: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(info["active"], false);
}

#[tokio::test]
async fn clients_create_without_any_vk_token_is_a_visible_error() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({"name": "Без токена", "days": 0})).unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        String::from_utf8_lossy(&body),
        crate::web_panel::VK_TOKEN_MISSING
    );
    assert!(
        fixture.app.db.read().await.passwords.is_empty(),
        "a tokenless client must not be created"
    );
}

#[tokio::test]
async fn client_update_saves_metadata_without_a_token_and_reports_link_error() {
    const CLIENT: &str = "UpdateWithoutToken1";
    let mut db = Database::default();
    db.passwords.insert(
        CLIENT.to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            name: "Старое имя".to_owned(),
            ..Default::default()
        },
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "Группа без токена".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            serde_json::to_vec(&json!({
                "name": "Новое имя",
                "days": 5,
                "workers": 4,
                "peer_port": 46001,
                "local_port": 1234,
                "group_id": "g1",
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let updated: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(updated["ok"], true);
    assert_eq!(updated["link"], "");
    assert_eq!(updated["link_error"], crate::web_panel::VK_TOKEN_MISSING);

    // The edit is not lost just because the link cannot be built.
    let db = fixture.app.db.read().await;
    let entry = &db.passwords[CLIENT];
    assert_eq!(entry.name, "Новое имя");
    assert_eq!(entry.group_id, "g1");
    assert_eq!(entry.dtls_port, 46001);
    assert_eq!(entry.local_port, 1234);
    assert_eq!(entry.workers, Some(4));
    assert!(entry.expires_at > model::now());
}

#[tokio::test]
async fn clients_create_links_with_the_group_token_and_no_global_one() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_g1".to_owned(),
        model::VkToken {
            id: "vkt_g1".to_owned(),
            user_id: "777".to_owned(),
            token: "vk1.group-token".to_owned(),
        },
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "Группа".to_owned(),
            token_id: Some("vkt_g1".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({"name": "Групповой", "days": 0, "group_id": "g1"})).unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let created: Value = serde_json::from_slice(&body).unwrap();
    let link = created["link"].as_str().unwrap();
    let payload = crate::web_panel::decrypt_csqtt_link(link).expect("link must decrypt");
    assert!(payload.contains("&token=vk1.group-token"));
    assert!(payload.contains("&user_id=777"));

    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["link_error"], "");
    assert!(
        !list[0]["link"].as_str().unwrap().is_empty(),
        "a link with the group token must be present"
    );
}

fn registry_fixture() -> Database {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_group".to_owned(),
        model::VkToken {
            id: "vkt_group".to_owned(),
            user_id: "777".to_owned(),
            token: "vk1.group-token".to_owned(),
        },
    );
    db.vk_tokens.insert(
        "vkt_client".to_owned(),
        model::VkToken {
            id: "vkt_client".to_owned(),
            user_id: "888".to_owned(),
            token: "vk1.client-token".to_owned(),
        },
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "Группа".to_owned(),
            token_id: Some("vkt_group".to_owned()),
            ..Default::default()
        },
    );
    db
}

#[tokio::test]
async fn client_create_assigns_a_registry_token_and_links_with_it() {
    let fixture = Fixture::new(registry_fixture()).await;
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({
                "name": "С своим токеном",
                "days": 0,
                "group_id": "g1",
                "vk_token_id": "vkt_client",
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let created: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(created["vk_token_id"], "vkt_client");
    let link = created["link"].as_str().unwrap();
    let payload = crate::web_panel::decrypt_csqtt_link(link).expect("link decrypts");
    assert!(payload.contains("&token=vk1.client-token"), "{payload}");
    assert!(payload.contains("&user_id=888"), "{payload}");

    let db = fixture.app.db.read().await;
    let entry = db
        .passwords
        .values()
        .find(|entry| entry.name == "С своим токеном")
        .expect("client created");
    assert_eq!(entry.token_id.as_deref(), Some("vkt_client"));
}

#[tokio::test]
async fn client_update_token_id_is_tri_state() {
    const CLIENT: &str = "TriStateClient01";
    let mut db = registry_fixture();
    db.passwords.insert(
        CLIENT.to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            group_id: "g1".to_owned(),
            token_id: Some("vkt_client".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    // omitted: keep the client override
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            serde_json::to_vec(&json!({"name": "T", "days": 0})).unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture.app.db.read().await.passwords[CLIENT]
            .token_id
            .as_deref(),
        Some("vkt_client")
    );

    // null: clear it, so the group token becomes effective again
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            br#"{"name":"T","days":0,"vk_token_id":null}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(fixture.app.db.read().await.passwords[CLIENT].token_id, None);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let updated: Value = serde_json::from_slice(&body).unwrap();
    let payload = crate::web_panel::decrypt_csqtt_link(updated["link"].as_str().unwrap())
        .expect("link decrypts");
    assert!(payload.contains("&token=vk1.group-token"), "{payload}");

    // a non-empty id assigns again
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            br#"{"name":"T","days":0,"vk_token_id":"vkt_client"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture.app.db.read().await.passwords[CLIENT]
            .token_id
            .as_deref(),
        Some("vkt_client")
    );
}

#[tokio::test]
async fn client_update_rejects_an_unknown_token_id() {
    const CLIENT: &str = "UnknownToken01";
    let mut db = registry_fixture();
    db.passwords.insert(
        CLIENT.to_owned(),
        PasswordEntry {
            ip: "10.66.67.2".to_owned(),
            group_id: "g1".to_owned(),
            token_id: Some("vkt_client".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            br#"{"name":"T","days":0,"vk_token_id":"vkt_missing"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        fixture.app.db.read().await.passwords[CLIENT]
            .token_id
            .as_deref(),
        Some("vkt_client")
    );
}

#[tokio::test]
async fn clients_store_telegram_id_on_create_and_update() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_tg".to_owned(),
        model::VkToken {
            id: "vkt_tg".to_owned(),
            user_id: "777".to_owned(),
            token: "vk1.telegram".to_owned(),
        },
    );
    let fixture = Fixture::new(db).await;

    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({
                "name": "С телеграмом",
                "days": 0,
                "vk_token_id": "vkt_tg",
                "telegram_id": "123456789"
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let created: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(created["telegram_id"], "123456789");
    let password = created["password"].as_str().unwrap().to_owned();

    let response = fixture.request("GET", "/api/clients", Vec::new()).await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["telegram_id"], "123456789");

    let response = fixture.request("GET", "/api/export", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let export: Value = serde_json::from_slice(&body).unwrap();
    let exported = export["clients"]
        .as_array()
        .unwrap()
        .iter()
        .find(|client| client["password"].as_str() == Some(password.as_str()))
        .expect("exported client");
    assert_eq!(exported["telegram_id"], "123456789");

    let target = Fixture::new(Database::default()).await;
    let response = target
        .request("POST", "/api/import", serde_json::to_vec(&export).unwrap())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        target.app.db.read().await.passwords[&password].telegram_id,
        "123456789"
    );

    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{password}"),
            serde_json::to_vec(&json!({
                "name": "С телеграмом",
                "days": 0,
                "telegram_id": "987654321"
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture
        .request("GET", &format!("/api/clients/{password}"), Vec::new())
        .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let client: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(client["telegram_id"], "987654321");

    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{password}"),
            serde_json::to_vec(&json!({
                "name": "С телеграмом",
                "days": 0,
                "telegram_id": ""
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture
        .request("GET", &format!("/api/clients/{password}"), Vec::new())
        .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let client: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(client["telegram_id"], "");
}

#[tokio::test]
async fn clients_reject_non_numeric_telegram_id() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_tg".to_owned(),
        model::VkToken {
            id: "vkt_tg".to_owned(),
            user_id: "777".to_owned(),
            token: "vk1.telegram".to_owned(),
        },
    );
    let fixture = Fixture::new(db).await;
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({
                "name": "Плохой id",
                "days": 0,
                "vk_token_id": "vkt_tg",
                "telegram_id": "12a"
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(String::from_utf8_lossy(&body).contains("только цифры"));
    assert!(fixture.app.db.read().await.passwords.is_empty());
}

#[tokio::test]
async fn clients_update_rejects_non_numeric_telegram_id() {
    const CLIENT: &str = "TelegramGuard01";
    let mut db = Database::default();
    db.passwords.insert(
        CLIENT.to_owned(),
        PasswordEntry {
            name: "Клиент".to_owned(),
            telegram_id: "111".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;
    let response = fixture
        .request(
            "POST",
            &format!("/api/clients/{CLIENT}"),
            serde_json::to_vec(&json!({
                "name": "Клиент",
                "days": 0,
                "telegram_id": "12a"
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        fixture.app.db.read().await.passwords[CLIENT].telegram_id,
        "111"
    );
}
