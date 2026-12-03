use crate::web_panel::*;

#[test]
fn csqtt_link_encryption_and_decryption() {
    let payload = "connect?v=2&host=1.2.3.4&peer=46000&password=testpass";
    let encrypted1 = encrypt_csqtt_link(payload);
    let encrypted2 = encrypt_csqtt_link(payload);
    assert!(encrypted1.starts_with("csqtt://"));
    assert_eq!(
        encrypted1, encrypted2,
        "link encryption must be deterministic for identical payload"
    );
    let decrypted = decrypt_csqtt_link(&encrypted1).expect("decryption should succeed");
    assert_eq!(decrypted, payload);
}

#[test]
fn csqtt_link_legacy_plaintext_rejected() {
    use base64::Engine;
    let payload = "connect?v=2&host=1.2.3.4&peer=46000&password=legacy";
    let legacy_b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload.as_bytes());
    let legacy_link = format!("csqtt://{legacy_b64}");
    assert!(decrypt_csqtt_link(&legacy_link).is_none());
}

#[test]
fn make_client_link_contains_password_and_aes_roundtrip() {
    let link = make_client_link("1.2.3.4", 46000, "abc1234567890123", "vk1.token", "")
        .expect("a token is present");
    assert!(link.starts_with("csqtt://"));
    let decrypted = decrypt_csqtt_link(&link).expect("must decrypt");
    assert!(decrypted.contains("password=abc1234567890123"));
    assert!(!decrypted.contains("client="));
    assert!(!decrypted.contains("&workers="));
}

#[test]
fn owner_link_contains_owner_password_without_workers() {
    let link = make_client_link("1.2.3.4", 46000, "ownerpass1234567", "vk1.token", "")
        .expect("a token is present");
    let decrypted = decrypt_csqtt_link(&link).expect("must decrypt");
    assert!(decrypted.contains("password=ownerpass1234567"));
    assert!(!decrypted.contains("client="));
    assert!(!decrypted.contains("&workers="));
}

#[test]
fn make_client_link_refuses_to_build_without_a_token() {
    assert_eq!(
        make_client_link("1.2.3.4", 46000, "pass1", "", "123456"),
        Err(VK_TOKEN_MISSING),
        "a tokenless link is a dead end, not a direct mode"
    );
}

#[test]
fn make_client_link_carries_user_id_after_the_token() {
    let with_id = make_client_link("1.2.3.4", 46000, "pass1", "vk1.token", "123456")
        .expect("a token is present");
    let decoded = decrypt_csqtt_link(&with_id).expect("must decrypt");
    assert!(decoded.contains("&token=vk1.token"));
    assert!(decoded.contains("&user_id=123456"));
    assert!(
        decoded.find("&token=").unwrap() < decoded.find("&user_id=").unwrap(),
        "user_id must follow token"
    );

    let without_id =
        make_client_link("1.2.3.4", 46000, "pass1", "vk1.token", "").expect("a token is present");
    let decoded = decrypt_csqtt_link(&without_id).expect("must decrypt");
    assert!(decoded.contains("&token=vk1.token"));
    assert!(!decoded.contains("user_id="));
}
