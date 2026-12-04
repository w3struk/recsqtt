use super::*;

async fn json_body(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[tokio::test]
async fn registry_crud_never_returns_the_secret() {
    let fixture = Fixture::new(Database::default()).await;

    let response = fixture
        .request(
            "POST",
            "/api/vk-tokens",
            br#"{"user_id":"123","token":"vk1.abcdefghijklmnop"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let created: Value = serde_json::from_slice(&body).unwrap();
    let id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["user_id"], "123");
    assert_eq!(created["preview"], "vk1.ab…mnop");
    assert!(created.get("label").is_none(), "{created}");
    assert!(created.get("token").is_none(), "{created}");
    assert!(!String::from_utf8_lossy(&body).contains("abcdefghijklmnop"));

    let response = fixture.request("GET", "/api/vk-tokens", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = json_body(response).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], id);
    assert!(list[0].get("token").is_none());

    // Omitted token and owner keep both values; the entry never loses its uid.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/vk-tokens/{id}"),
            br#"{"user_id":"456"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    {
        let db = fixture.app.db.read().await;
        assert_eq!(db.vk_tokens[&id].user_id, "456");
        assert_eq!(db.vk_tokens[&id].token, "vk1.abcdefghijklmnop");
    }

    let response = fixture
        .request(
            "PUT",
            &format!("/api/vk-tokens/{id}"),
            br#"{"token":"vk1.rotatedsecretvalue"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json_body(response).await;
    assert_eq!(updated["user_id"], "456");
    {
        let db = fixture.app.db.read().await;
        assert_eq!(db.vk_tokens[&id].token, "vk1.rotatedsecretvalue");
        assert_eq!(db.vk_tokens[&id].user_id, "456");
    }

    // An owner cannot be cleared: the registry has no ownerless entries.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/vk-tokens/{id}"),
            br#"{"user_id":null}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let response = fixture
        .request(
            "PUT",
            &format!("/api/vk-tokens/{id}"),
            br#"{"user_id":""}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(fixture.app.db.read().await.vk_tokens[&id].user_id, "456");
}

#[tokio::test]
async fn deleting_a_registry_entry_clears_group_and_client_references() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_ref".to_owned(),
        model::VkToken {
            id: "vkt_ref".to_owned(),
            user_id: "1".to_owned(),
            token: "vk1.referencedsecret".to_owned(),
        },
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "G".to_owned(),
            token_id: Some("vkt_ref".to_owned()),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "client1".to_owned(),
        PasswordEntry {
            token_id: Some("vkt_ref".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    let response = fixture
        .request("DELETE", "/api/vk-tokens/vkt_ref", Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let db = fixture.app.db.read().await;
    assert!(!db.vk_tokens.contains_key("vkt_ref"));
    assert_eq!(db.groups["g1"].token_id, None);
    assert_eq!(db.passwords["client1"].token_id, None);
}

#[tokio::test]
async fn creating_a_duplicate_pair_is_rejected() {
    let fixture = Fixture::new(Database::default()).await;
    let body = br#"{"user_id":"100","token":"vk1.pairtoken"}"#.to_vec();
    let response = fixture
        .request("POST", "/api/vk-tokens", body.clone())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture.request("POST", "/api/vk-tokens", body).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(fixture.app.db.read().await.vk_tokens.len(), 1);

    // The same token with another owner is a separate entry.
    let response = fixture
        .request(
            "POST",
            "/api/vk-tokens",
            br#"{"user_id":"200","token":"vk1.pairtoken"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(fixture.app.db.read().await.vk_tokens.len(), 2);
}

#[tokio::test]
async fn creating_a_token_requires_an_owner_and_a_secret() {
    let fixture = Fixture::new(Database::default()).await;
    for body in [
        br#"{"token":"vk1.xlongsecret"}"#.to_vec(),
        br#"{"user_id":null,"token":"vk1.xlongsecret"}"#.to_vec(),
        br#"{"user_id":"","token":"vk1.xlongsecret"}"#.to_vec(),
        br#"{"user_id":"123","token":""}"#.to_vec(),
        br#"{"user_id":"123","token":"bad token"}"#.to_vec(),
        br#"{"user_id":"12a","token":"vk1.xlongsecret"}"#.to_vec(),
        br#"{"user_id":"123456789012345678901","token":"vk1.xlongsecret"}"#.to_vec(),
    ] {
        let response = fixture.request("POST", "/api/vk-tokens", body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(fixture.app.db.read().await.vk_tokens.is_empty());
}

#[tokio::test]
async fn links_resolve_per_client_and_batch_vk_is_gone() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_group".to_owned(),
        model::VkToken {
            id: "vkt_group".to_owned(),
            user_id: "700".to_owned(),
            token: "vk1.group-link".to_owned(),
        },
    );
    db.vk_tokens.insert(
        "vkt_client".to_owned(),
        model::VkToken {
            id: "vkt_client".to_owned(),
            user_id: "800".to_owned(),
            token: "vk1.client-link".to_owned(),
        },
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "G".to_owned(),
            token_id: Some("vkt_group".to_owned()),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "group-member".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "override-member".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            token_id: Some("vkt_client".to_owned()),
            ..Default::default()
        },
    );
    db.passwords
        .insert("tokenless".to_owned(), PasswordEntry::default());
    let fixture = Fixture::new(db).await;

    let response = fixture.request("GET", "/api/links", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let list = json_body(response).await;
    let by_password = |password: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|item| item["password"] == password)
            .unwrap()
            .clone()
    };
    let group_item = by_password("group-member");
    let group_payload =
        crate::web_panel::decrypt_csqtt_link(group_item["link"].as_str().unwrap()).unwrap();
    assert!(
        group_payload.contains("&token=vk1.group-link"),
        "{group_payload}"
    );
    let override_item = by_password("override-member");
    let override_payload =
        crate::web_panel::decrypt_csqtt_link(override_item["link"].as_str().unwrap()).unwrap();
    assert!(
        override_payload.contains("&token=vk1.client-link"),
        "{override_payload}"
    );
    assert!(
        override_payload.contains("&user_id=800"),
        "{override_payload}"
    );
    let tokenless = by_password("tokenless");
    assert_eq!(tokenless["link"], "");
    assert_eq!(tokenless["link_error"], crate::web_panel::VK_TOKEN_MISSING);

    let response = fixture
        .request(
            "POST",
            "/api/links/batch-vk",
            br#"{"vk_token":"vk1.batch","vk_token_user_id":"1"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::GONE);
    assert_eq!(
        String::from_utf8_lossy(&to_bytes(response.into_body(), usize::MAX).await.unwrap()),
        crate::web_panel::VK_REGISTRY_HINT
    );
    assert_eq!(fixture.app.db.read().await.vk_tokens.len(), 2);
}

#[tokio::test]
async fn public_subscription_uses_client_then_group_and_409_without_any() {
    let mut db = Database::default();
    for (id, secret) in [
        ("vkt_group", "vk1.public-group"),
        ("vkt_client", "vk1.public-client"),
        ("vkt_shared", "vk1.public-shared"),
    ] {
        db.vk_tokens.insert(
            id.to_owned(),
            model::VkToken {
                id: id.to_owned(),
                user_id: "42".to_owned(),
                token: secret.to_owned(),
            },
        );
    }
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "G".to_owned(),
            token_id: Some("vkt_group".to_owned()),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "group-only".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            sub_uuid: "sub-group".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "client-override".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            token_id: Some("vkt_client".to_owned()),
            sub_uuid: "sub-client".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "shared-assigned".to_owned(),
        PasswordEntry {
            // A shared entry is publishable when explicitly assigned, even
            // with no group at all.
            token_id: Some("vkt_shared".to_owned()),
            sub_uuid: "sub-shared".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "no-token".to_owned(),
        PasswordEntry {
            sub_uuid: "sub-none".to_owned(),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    for (uuid, expected) in [
        ("sub-group", "&token=vk1.public-group"),
        ("sub-client", "&token=vk1.public-client"),
        ("sub-shared", "&token=vk1.public-shared"),
    ] {
        let response = fixture
            .request("GET", &format!("/{uuid}/json"), Vec::new())
            .await;
        assert_eq!(response.status(), StatusCode::OK, "{uuid}");
        let value = json_body(response).await;
        let payload = crate::web_panel::decrypt_csqtt_link(value["link"].as_str().unwrap())
            .expect("link decrypts");
        assert!(payload.contains(expected), "{uuid}: {payload}");
    }

    let response = fixture.request("GET", "/sub-none/json", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let value = json_body(response).await;
    assert_eq!(
        value["error"],
        crate::web_panel::SUBSCRIPTION_TOKEN_REQUIRED
    );
}
