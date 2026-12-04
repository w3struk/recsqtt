use super::*;

fn registry_token(id: &str, token: &str, user_id: Option<&str>) -> model::VkToken {
    model::VkToken {
        id: id.to_owned(),
        label: id.to_owned(),
        user_id: user_id.map(str::to_owned),
        token: token.to_owned(),
    }
}

#[tokio::test]
async fn group_create_accepts_a_legacy_vk_token_as_a_registry_entry() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"Group","vk_token":"vk1.group","vk_token_user_id":"111222"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["has_group_vk_token"], true);
    assert_eq!(group["token_source"], "group");
    assert_eq!(group["vk_token_user_id"], "111222");
    assert_eq!(group["token_preview"], "…");
    let token_id = group["token_id"].as_str().unwrap().to_owned();
    assert!(!token_id.is_empty());
    assert!(
        group.get("vk_token").is_none(),
        "the token must never be echoed: {group}"
    );
    assert!(
        !String::from_utf8_lossy(&body).contains("vk1.group"),
        "the secret must not appear in the response"
    );

    let db = fixture.app.db.read().await;
    assert_eq!(
        db.groups[&group_id].token_id.as_deref(),
        Some(token_id.as_str())
    );
    let stored = &db.vk_tokens[&token_id];
    assert_eq!(stored.token, "vk1.group");
    assert_eq!(stored.user_id.as_deref(), Some("111222"));
}

#[tokio::test]
async fn group_create_accepts_a_registry_token_id() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_x".to_owned(),
        registry_token("vkt_x", "vk1.some", None),
    );
    let fixture = Fixture::new(db).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"Registry","vk_token_id":"vkt_x"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["token_id"], "vkt_x");
    assert_eq!(group["has_group_vk_token"], true);
    assert_eq!(
        fixture.app.db.read().await.groups[&group_id]
            .token_id
            .as_deref(),
        Some("vkt_x")
    );
}

#[tokio::test]
async fn group_create_without_a_token_ignores_the_user_id() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            serde_json::to_vec(&json!({"name": "Без токена", "vk_token_user_id": "111222"}))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(group["has_group_vk_token"], false);
    assert_eq!(group["token_id"], "");
    assert_eq!(group["token_source"], "none");
    assert_eq!(group["vk_token_user_id"], "");
}

#[tokio::test]
async fn group_update_legacy_alias_finds_or_creates_and_clears() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request("POST", "/api/groups", br#"{"name":"Sub group"}"#.to_vec())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["has_group_vk_token"], false);

    // A client cannot be created before the group has an effective token.
    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({"name": "client", "days": 0, "group_id": group_id.clone()}))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token":"vk1.group","vk_token_user_id":"777"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let first_token_id = {
        let db = fixture.app.db.read().await;
        let token_id = db.groups[&group_id]
            .token_id
            .clone()
            .expect("group token assigned");
        assert_eq!(db.vk_tokens[&token_id].token, "vk1.group");
        assert_eq!(db.vk_tokens[&token_id].user_id.as_deref(), Some("777"));
        token_id
    };

    // Sending the same pair again reuses the entry instead of rotating it.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token":"vk1.group","vk_token_user_id":"777"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    {
        let db = fixture.app.db.read().await;
        assert_eq!(
            db.groups[&group_id].token_id.as_deref(),
            Some(first_token_id.as_str())
        );
        assert_eq!(db.vk_tokens.len(), 1);
    }

    let response = fixture
        .request(
            "POST",
            "/api/clients",
            serde_json::to_vec(&json!({"name": "client", "days": 0, "group_id": group_id.clone()}))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let client: Value = serde_json::from_slice(&body).unwrap();
    let client_sub_uuid = client["sub_uuid"].as_str().unwrap().to_owned();

    let response = fixture
        .request("GET", &format!("/{client_sub_uuid}/sub"), Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // An empty legacy token clears the assignment only; the entry stays.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token":"","vk_token_user_id":""}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    {
        let db = fixture.app.db.read().await;
        assert_eq!(db.groups[&group_id].token_id, None);
        assert!(
            db.vk_tokens.contains_key(&first_token_id),
            "clearing must not delete the shared entry"
        );
    }

    let response = fixture.request("GET", "/api/groups", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["has_group_vk_token"], false);
    assert_eq!(list[0]["vk_token_preview"], "");

    let response = fixture
        .request("GET", &format!("/{client_sub_uuid}/sub"), Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(
        String::from_utf8_lossy(&to_bytes(response.into_body(), usize::MAX).await.unwrap()),
        crate::web_panel::SUBSCRIPTION_TOKEN_REQUIRED
    );
}

#[tokio::test]
async fn shared_group_entry_is_not_rotated_or_deleted() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_shared".to_owned(),
        registry_token("vkt_shared", "vk1.shared", Some("900")),
    );
    db.groups.insert(
        "g_shared".to_owned(),
        model::ClientGroup {
            id: "g_shared".to_owned(),
            name: "Shared".to_owned(),
            token_id: Some("vkt_shared".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    let response = fixture
        .request("POST", "/api/groups", br#"{"name":"Other"}"#.to_vec())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let other: Value = serde_json::from_slice(&body).unwrap();
    let other_id = other["id"].as_str().unwrap().to_owned();

    // Assign the shared entry, then clear it. The entry must survive for the
    // group it originally belonged to.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{other_id}"),
            br#"{"vk_token_id":"vkt_shared"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture.app.db.read().await.groups[&other_id]
            .token_id
            .as_deref(),
        Some("vkt_shared")
    );
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{other_id}"),
            br#"{"vk_token_id":""}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    {
        let db = fixture.app.db.read().await;
        assert_eq!(db.groups[&other_id].token_id, None);
        assert_eq!(
            db.groups["g_shared"].token_id.as_deref(),
            Some("vkt_shared")
        );
        assert_eq!(db.vk_tokens["vkt_shared"].token, "vk1.shared");
    }
}

#[tokio::test]
async fn invalid_legacy_user_id_is_rejected_without_partial_write() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request("POST", "/api/groups", br#"{"name":"G"}"#.to_vec())
        .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();

    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token":"vk1.new","vk_token_user_id":"12a45"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let db = fixture.app.db.read().await;
    assert_eq!(db.groups[&group_id].token_id, None);
    assert!(db.vk_tokens.is_empty());
}

#[tokio::test]
async fn group_create_sets_the_default_worker_limit() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"Workers","workers":35}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["workers"], 35);
    assert_eq!(
        fixture.app.db.read().await.groups[&group_id].workers,
        Some(35)
    );

    let response = fixture.request("GET", "/api/groups", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["workers"], 35);

    // 0 is the same as "no default", both on input and in the response.
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"No default","workers":0}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["workers"], 0);
    assert_eq!(fixture.app.db.read().await.groups[&group_id].workers, None);

    // An absent field is also "no default".
    let response = fixture
        .request("POST", "/api/groups", br#"{"name":"Absent"}"#.to_vec())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(group["workers"], 0);
}

#[tokio::test]
async fn group_update_workers_is_tri_state() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"Tri","workers":24}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    async fn stored_workers(fixture: &Fixture, group_id: &str) -> Option<u32> {
        fixture.app.db.read().await.groups[group_id].workers
    }

    // Name-only update keeps the default.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"name":"Renamed"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, Some(24));
    {
        let db = fixture.app.db.read().await;
        assert_eq!(db.groups[&group_id].name, "Renamed");
    }

    // Token-only update keeps the default too.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token_id":null}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, Some(24));

    // A value sets it.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"workers":40}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, Some(40));

    // Explicit null clears it.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"workers":null}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, None);

    // A later name-only update must not resurrect or clear anything.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"name":"Again"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, None);

    // 0 is the same clear on input.
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"workers":12}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, Some(12));
    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"workers":0}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(stored_workers(&fixture, &group_id).await, None);
}

#[tokio::test]
async fn group_workers_reject_out_of_range_values() {
    let fixture = Fixture::new(Database::default()).await;
    for value in [1, 2, 101, 4_294_967_295u32] {
        let response = fixture
            .request(
                "POST",
                "/api/groups",
                serde_json::to_vec(&json!({"name": "G", "workers": value})).unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "workers={value}"
        );
    }
    assert!(
        fixture.app.db.read().await.groups.is_empty(),
        "a rejected create must not write a partial group"
    );

    let response = fixture
        .request(
            "POST",
            "/api/groups",
            br#"{"name":"G","workers":50}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();

    for value in [1, 2, 101] {
        let response = fixture
            .request(
                "PUT",
                &format!("/api/groups/{group_id}"),
                serde_json::to_vec(&json!({"workers": value})).unwrap(),
            )
            .await;
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "workers={value}"
        );
        assert_eq!(
            fixture.app.db.read().await.groups[&group_id].workers,
            Some(50),
            "a rejected update must keep the previous default"
        );
    }
}

#[test]
fn group_workers_fill_only_clients_without_their_own() {
    let mut db = Database::default();
    db.groups.insert(
        "g".to_owned(),
        model::ClientGroup {
            id: "g".to_owned(),
            name: "G".to_owned(),
            workers: Some(20),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "inherits".to_owned(),
        PasswordEntry {
            group_id: "g".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "overrides".to_owned(),
        PasswordEntry {
            group_id: "g".to_owned(),
            workers: Some(7),
            ..Default::default()
        },
    );
    db.passwords
        .insert("outside".to_owned(), PasswordEntry::default());

    assert_eq!(db.resolve_worker_limit("inherits"), Some(20));
    assert_eq!(db.resolve_worker_limit("overrides"), Some(7));
    assert_eq!(db.resolve_worker_limit("outside"), None);

    // Clearing the group default leaves a client without its own limit with none.
    db.groups.get_mut("g").unwrap().workers = None;
    assert_eq!(db.resolve_worker_limit("inherits"), None);
    assert_eq!(db.resolve_worker_limit("overrides"), Some(7));
}

#[tokio::test]
async fn group_clients_resolve_each_entry_not_once_per_group() {
    let mut db = Database::default();
    db.vk_tokens.insert(
        "vkt_g".to_owned(),
        registry_token("vkt_g", "vk1.group-token", Some("1")),
    );
    db.vk_tokens.insert(
        "vkt_c".to_owned(),
        registry_token("vkt_c", "vk1.client-token", Some("2")),
    );
    db.groups.insert(
        "g1".to_owned(),
        model::ClientGroup {
            id: "g1".to_owned(),
            name: "G".to_owned(),
            token_id: Some("vkt_g".to_owned()),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "plain-member".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            ..Default::default()
        },
    );
    db.passwords.insert(
        "override-member".to_owned(),
        PasswordEntry {
            group_id: "g1".to_owned(),
            token_id: Some("vkt_c".to_owned()),
            ..Default::default()
        },
    );
    let fixture = Fixture::new(db).await;

    let response = fixture
        .request("GET", "/api/groups/g1/clients", Vec::new())
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    let by_password = |password: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|item| item["password"] == password)
            .unwrap()
            .clone()
    };
    let plain = by_password("plain-member");
    assert_eq!(plain["token_id"], "vkt_g");
    assert_eq!(plain["token_source"], "group");
    let plain_payload =
        crate::web_panel::decrypt_csqtt_link(plain["link"].as_str().expect("group link")).unwrap();
    assert!(plain_payload.contains("&token=vk1.group-token"));

    let overridden = by_password("override-member");
    assert_eq!(overridden["token_id"], "vkt_c");
    assert_eq!(overridden["token_source"], "client");
    let override_payload =
        crate::web_panel::decrypt_csqtt_link(overridden["link"].as_str().expect("override link"))
            .unwrap();
    assert!(override_payload.contains("&token=vk1.client-token"));
}
