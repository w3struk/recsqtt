use crate::model;

/// Every VK link needs an effective token: there is no per-client switch and no
/// direct mode. The same text is returned by the API and the subscription pages.
pub(crate) const VK_TOKEN_MISSING: &str = "VK-токен не задан для группы или глобально";

/// A capability UUID is a bearer credential for the whole page, so a public
/// subscription must never resolve to the install-wide token: whoever has the
/// UUID would get a credential shared by every group. Only the group's own
/// token may be embedded.
pub(crate) const SUBSCRIPTION_GROUP_TOKEN_REQUIRED: &str =
    "Для публичной подписки нужен VK-токен группы; общий токен не выдаётся";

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

/// Picks the pair (token, user id) that a link must carry for a group. Mirrors
/// the group-token-else-global rule exactly, so a group token never inherits
/// the global user id: that would point the calls at the wrong owner.
pub(crate) fn effective_vk_credentials<'a>(
    group_id: &str,
    db: &'a model::Database,
) -> (&'a str, &'a str) {
    if let Some(group) = db.groups.get(group_id)
        && let Some(token) = group.vk_token.as_deref()
    {
        return (token, group.vk_token_user_id.as_deref().unwrap_or_default());
    }
    (&db.vk_access_token, db.vk_access_token_user_id.as_str())
}

/// Credentials a **public** subscription page may embed: the group's own token
/// and its own user id, never the global fallback. Group ids that no longer
/// exist, a group without a token and an empty token all yield `None`.
pub(crate) fn group_vk_credentials<'a>(
    group_id: &str,
    db: &'a model::Database,
) -> Option<(&'a str, &'a str)> {
    let group = db.groups.get(group_id)?;
    let token = group
        .vk_token
        .as_deref()
        .filter(|token| !token.is_empty())?;
    Some((token, group.vk_token_user_id.as_deref().unwrap_or_default()))
}

/// Shows only the edges of a group token: the full token never leaves the DB.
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
