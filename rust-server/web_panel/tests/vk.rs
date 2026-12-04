use crate::web_panel::*;

#[test]
fn vk_token_accepts_one_compact_value_or_empty() {
    assert_eq!(
        normalize_vk_access_token("  vk1.token-_%2B  ").unwrap(),
        "vk1.token-_%2B"
    );
    assert_eq!(normalize_vk_access_token(" ").unwrap(), "");
    assert!(normalize_vk_access_token("token with space").is_err());
    assert!(normalize_vk_access_token(&"x".repeat(4097)).is_err());
}

#[test]
fn vk_user_id_accepts_digits_and_normalizes_empty_to_none() {
    assert_eq!(
        normalize_vk_user_id("  123456  ").unwrap().as_deref(),
        Some("123456")
    );
    assert_eq!(normalize_vk_user_id("").unwrap(), None);
    assert_eq!(normalize_vk_user_id("   ").unwrap(), None);
    let twenty = "9".repeat(20);
    assert_eq!(
        normalize_vk_user_id(&twenty).unwrap().as_deref(),
        Some(twenty.as_str())
    );
    assert!(normalize_vk_user_id("12a45").is_err());
    assert!(normalize_vk_user_id("-123").is_err());
    assert!(normalize_vk_user_id("12 345").is_err());
    assert!(normalize_vk_user_id(&"9".repeat(21)).is_err());
}

fn token(id: &str, secret: &str, user_id: Option<&str>) -> crate::model::VkToken {
    crate::model::VkToken {
        id: id.to_owned(),
        label: id.to_owned(),
        user_id: user_id.map(str::to_owned),
        token: secret.to_owned(),
    }
}

#[test]
fn resolve_prefers_the_client_then_its_group() {
    let mut db = crate::model::Database::default();
    db.vk_tokens.insert(
        "vkt_group".to_owned(),
        token("vkt_group", "group-token", Some("200")),
    );
    db.vk_tokens.insert(
        "vkt_client".to_owned(),
        token("vkt_client", "client-token", Some("300")),
    );
    db.groups.insert(
        "g1".to_owned(),
        crate::model::ClientGroup {
            id: "g1".to_owned(),
            token_id: Some("vkt_group".to_owned()),
            ..Default::default()
        },
    );

    let group_only = crate::model::PasswordEntry {
        group_id: "g1".to_owned(),
        ..Default::default()
    };
    let (resolved, source) = resolve(&group_only, &db).expect("group token");
    assert_eq!(resolved.token, "group-token");
    assert_eq!(source, TokenSource::Group);

    let with_override = crate::model::PasswordEntry {
        group_id: "g1".to_owned(),
        token_id: Some("vkt_client".to_owned()),
        ..Default::default()
    };
    let (resolved, source) = resolve(&with_override, &db).expect("client token");
    assert_eq!(resolved.token, "client-token");
    assert_eq!(source, TokenSource::Client);

    // A client with no group and no override resolves to nothing: there is no
    // implicit install-wide fallback.
    let standalone = crate::model::PasswordEntry::default();
    assert_eq!(resolve(&standalone, &db), None);
}

#[test]
fn resolve_dangling_references_fall_through_to_the_group() {
    let mut db = crate::model::Database::default();
    db.vk_tokens.insert(
        "vkt_group".to_owned(),
        token("vkt_group", "group-token", None),
    );
    db.groups.insert(
        "g1".to_owned(),
        crate::model::ClientGroup {
            id: "g1".to_owned(),
            token_id: Some("vkt_group".to_owned()),
            ..Default::default()
        },
    );
    let entry = crate::model::PasswordEntry {
        group_id: "g1".to_owned(),
        token_id: Some("vkt_missing".to_owned()),
        ..Default::default()
    };
    let (resolved, source) = resolve(&entry, &db).expect("group fallback");
    assert_eq!(resolved.token, "group-token");
    assert_eq!(source, TokenSource::Group);

    let missing_group = crate::model::PasswordEntry {
        group_id: "gone".to_owned(),
        ..Default::default()
    };
    assert_eq!(resolve(&missing_group, &db), None);
}

#[test]
fn find_or_create_dedupes_by_token_and_owner() {
    let mut db = crate::model::Database::default();
    let first = find_or_create_vk_token(&mut db, "vk1.t", Some("100"), "A");
    let same = find_or_create_vk_token(&mut db, "vk1.t", Some("100"), "B");
    let other_owner = find_or_create_vk_token(&mut db, "vk1.t", Some("200"), "C");
    let no_owner = find_or_create_vk_token(&mut db, "vk1.t", None, "D");
    assert_eq!(first, same);
    assert_ne!(first, other_owner);
    assert_ne!(first, no_owner);
    assert_eq!(db.vk_tokens.len(), 3);
    assert_eq!(
        db.vk_tokens[&first].label, "A",
        "an existing entry is not relabelled"
    );
}
