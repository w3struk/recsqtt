use super::*;

#[tokio::test]
async fn group_create_and_update_persist_vk_token_user_id() {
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
    assert_eq!(group["vk_token_user_id"], "111222");
    assert_eq!(group["has_group_vk_token"], true);

    let response = fixture.request("GET", "/api/groups", Vec::new()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let list: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list[0]["vk_token_user_id"], "111222");

    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token_user_id":"333444"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        fixture.app.db.read().await.groups[&group_id]
            .vk_token_user_id
            .as_deref(),
        Some("333444")
    );

    let response = fixture
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            br#"{"vk_token_user_id":"nope"}"#.to_vec(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        fixture.app.db.read().await.groups[&group_id]
            .vk_token_user_id
            .as_deref(),
        Some("333444")
    );
}

#[tokio::test]
async fn group_create_accepts_a_write_only_vk_token() {
    let fixture = Fixture::new(Database::default()).await;
    let response = fixture
        .request(
            "POST",
            "/api/groups",
            serde_json::to_vec(&json!({
                "name": "С токеном",
                "vk_token": "vk1.created",
                "vk_token_user_id": "111222",
            }))
            .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let group: Value = serde_json::from_slice(&body).unwrap();
    let group_id = group["id"].as_str().unwrap().to_owned();
    assert_eq!(group["has_group_vk_token"], true);
    assert_eq!(group["vk_token_user_id"], "111222");
    assert_eq!(group["vk_token_preview"], "…");
    assert!(
        group.get("vk_token").is_none(),
        "the token must never be echoed: {group}"
    );
    assert!(
        !String::from_utf8_lossy(&body).contains("vk1.created"),
        "the token must not appear anywhere in the response"
    );

    let db = fixture.app.db.read().await;
    assert_eq!(
        crate::web_panel::group_vk_credentials(&group_id, &db),
        Some(("vk1.created", "111222"))
    );
}

/// A group created without a token must still be reachable by the panel, and a
/// user id without a token is not paired.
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
    assert_eq!(group["vk_token_user_id"], "");
}

#[tokio::test]
async fn group_update_set_and_clear_vk_token_controls_client_subscription() {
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
    {
        let db = fixture.app.db.read().await;
        assert_eq!(
            crate::web_panel::group_vk_credentials(&group_id, &db),
            Some(("vk1.group", "777"))
        );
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
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert!(
        !String::from_utf8_lossy(&body).is_empty(),
        "the client subscription page must render"
    );

    // Clearing the token must also clear the paired user id and make the
    // public subscription unusable again.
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
        let stored = &db.groups[&group_id];
        assert_eq!(stored.vk_token, None);
        assert_eq!(stored.vk_token_user_id, None);
        assert_eq!(crate::web_panel::group_vk_credentials(&group_id, &db), None);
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
        crate::web_panel::SUBSCRIPTION_GROUP_TOKEN_REQUIRED
    );
}
