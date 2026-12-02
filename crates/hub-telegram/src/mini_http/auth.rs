//! Telegram signs the decoded, alphabetically sorted `initData` fields. The route inside
//! that signed data independently binds a panel to its issuing hub and owner.
use std::collections::BTreeMap;

use hub_core::{
    domain::{AbsolutePath, ChatId, UserId},
    settings::Token,
};
use ring::hmac;
use serde::Deserialize;

const AUTH_LIFETIME: u64 = 3600;
const CLOCK_SKEW: u64 = 30;

#[derive(Clone)]
pub struct PanelLinks {
    telegram_key: hmac::Key,
    scope: hmac::Tag,
}

impl PanelLinks {
    #[must_use]
    pub fn new(token: &Token, chat: ChatId, root: &AbsolutePath) -> Self {
        let token = token.expose().as_bytes();
        let secret = hmac::sign(&key(b"WebAppData"), token);
        Self {
            telegram_key: key(secret.as_ref()),
            scope: hmac::sign(&key(token), &binding(chat, root)),
        }
    }

    #[must_use]
    pub fn matches(&self, token: &Token, chat: ChatId, root: &AbsolutePath) -> bool {
        hmac::verify(&key(token.expose().as_bytes()), &binding(chat, root), self.scope.as_ref())
            .is_ok()
    }

    #[must_use]
    pub fn launch_link(&self, username: &str, user: UserId) -> String {
        format!("https://t.me/{username}?startapp={}", self.start_param(user))
    }

    /// Open the shared inbox or a specific review with the same operator and workspace binding.
    #[must_use]
    pub fn review_link(&self, username: &str, user: UserId, id: Option<&str>) -> Option<String> {
        let target = match id {
            Some(id) => uuid::Uuid::parse_str(id).ok()?.simple().to_string(),
            None => "inbox".into(),
        };
        let binding = review_binding(user, &target);
        let tag = hmac::sign(&key(self.scope.as_ref()), &binding);
        Some(format!("https://t.me/{username}?startapp=r1_{target}_{}", hex::encode(tag)))
    }

    #[must_use]
    pub fn start_param(&self, user: UserId) -> String {
        let tag = hmac::sign(&key(self.scope.as_ref()), &user.0.to_be_bytes());
        format!("p1_{}", hex::encode(tag))
    }

    pub(super) fn authenticate(&self, raw: &str, now: u64) -> Result<UserId, AuthError> {
        let fields = signed_fields(raw, &self.telegram_key).ok_or(AuthError::Invalid)?;
        let date = fields
            .get("auth_date")
            .and_then(|date| date.parse::<u64>().ok())
            .ok_or(AuthError::Invalid)?;
        if now.saturating_sub(date) > AUTH_LIFETIME || date > now.saturating_add(CLOCK_SKEW) {
            return Err(AuthError::Invalid);
        }
        let user: User = serde_json::from_str(fields.get("user").ok_or(AuthError::Invalid)?)
            .map_err(|_| AuthError::Invalid)?;
        let param = fields.get("start_param").ok_or(AuthError::Denied)?;
        let (binding, route) = if let Some(raw) = param.strip_prefix("p1_") {
            (user.id.to_be_bytes().to_vec(), raw)
        } else {
            let (target, raw) = param
                .strip_prefix("r1_")
                .and_then(|v| v.split_once('_'))
                .ok_or(AuthError::Denied)?;
            if target != "inbox"
                && !(target.len() == 32 && target.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(AuthError::Denied);
            }
            (review_binding(UserId(user.id), target), raw)
        };
        let route = tag(route).ok_or(AuthError::Denied)?;
        hmac::verify(&key(self.scope.as_ref()), &binding, &route).map_err(|_| AuthError::Denied)?;
        Ok(UserId(user.id))
    }
}

fn review_binding(user: UserId, target: &str) -> Vec<u8> {
    let mut bytes = b"agent-hub:reviews:v1\0".to_vec();
    bytes.extend_from_slice(&user.0.to_be_bytes());
    bytes.extend_from_slice(target.as_bytes());
    bytes
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum AuthError {
    Invalid,
    Denied,
}

#[derive(Deserialize)]
struct User {
    id: u64,
}

fn key(bytes: &[u8]) -> hmac::Key {
    hmac::Key::new(hmac::HMAC_SHA256, bytes)
}

fn binding(chat: ChatId, root: &AbsolutePath) -> Vec<u8> {
    let mut scope = b"agent-hub:telegram-mini-app:panel:v1\0".to_vec();
    scope.extend_from_slice(&chat.0.to_be_bytes());
    scope.extend_from_slice(root.as_path().as_os_str().as_encoded_bytes());
    scope
}

fn tag(hex: &str) -> Option<[u8; 32]> {
    let mut tag = [0; 32];
    hex::decode_to_slice(hex, &mut tag).ok()?;
    Some(tag)
}

fn signed_fields(raw: &str, key: &hmac::Key) -> Option<BTreeMap<String, String>> {
    if raw.len() > 16 * 1024 {
        return None;
    }
    let mut fields = BTreeMap::new();
    for (name, value) in url::form_urlencoded::parse(raw.as_bytes()) {
        if name.is_empty()
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            || value.contains(['\n', '\r'])
            || fields.insert(name.into_owned(), value.into_owned()).is_some()
        {
            return None;
        }
    }
    let hash = tag(&fields.remove("hash")?)?;
    let mut check = Vec::with_capacity(raw.len());
    for (index, (name, value)) in fields.iter().enumerate() {
        if index != 0 {
            check.push(b'\n');
        }
        check.extend_from_slice(name.as_bytes());
        check.push(b'=');
        check.extend_from_slice(value.as_bytes());
    }
    hmac::verify(key, &check, &hash).ok()?;
    Some(fields)
}
