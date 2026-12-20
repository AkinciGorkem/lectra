use std::collections::HashMap;
use std::fmt;
use std::sync::RwLock;
use std::time::Duration;

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{interval, sleep_until, Instant};
use url::Url;
use uuid::Uuid;

use crate::api::webview::{self, Navigation, SessionWindow};
use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const KEYRING_SERVICE_NAME: &str = "dev.lectra.app";

const SECRET_CHUNK_UTF16: usize = 1_200;
const BLOCKED_PORTAL_SUBDOMAINS: &[&str] = &["trk", "analytics", "events", "pixel"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountType {
    Personal,
    PersonalPlan,
    Business,
    Gale,
}

impl AccountType {
    pub const fn as_db_str(&self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::PersonalPlan => "personal_plan",
            Self::Business => "business",
            Self::Gale => "gale",
        }
    }

    pub fn from_db_str(raw: &str) -> AppResult<Self> {
        match raw {
            "personal" => Ok(Self::Personal),
            "personal_plan" => Ok(Self::PersonalPlan),
            "business" => Ok(Self::Business),
            "gale" => Ok(Self::Gale),
            other => Err(AppError::InvalidInput(format!(
                "unsupported account type: {other}"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountDto {
    pub id: String,
    pub label: String,
    pub account_type: AccountType,
    pub portal_subdomain: String,
    pub keyring_service_key: String,
    pub last_sync_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CookieRecord {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: Option<String>,
    pub secure: bool,
    pub http_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSecrets {
    pub cookies: Vec<CookieRecord>,
}

pub trait CredentialStore: Send + Sync + fmt::Debug {
    fn store_secret(&self, key: &str, value: &str) -> AppResult<()>;
    fn load_secret(&self, key: &str) -> AppResult<Option<String>>;
    fn delete_secret(&self, key: &str) -> AppResult<()>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsKeyringStore;

fn map_keyring_error(_: keyring::Error) -> AppError {
    AppError::Keyring("Windows Credential Manager could not complete the operation.".into())
}

impl CredentialStore for WindowsKeyringStore {
    fn store_secret(&self, key: &str, value: &str) -> AppResult<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE_NAME, key).map_err(map_keyring_error)?;
        entry.set_password(value).map_err(map_keyring_error)
    }

    fn load_secret(&self, key: &str) -> AppResult<Option<String>> {
        let entry = keyring::Entry::new(KEYRING_SERVICE_NAME, key).map_err(map_keyring_error)?;
        match entry.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_error(err)),
        }
    }

    fn delete_secret(&self, key: &str) -> AppResult<()> {
        let entry = keyring::Entry::new(KEYRING_SERVICE_NAME, key).map_err(map_keyring_error)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) => Err(map_keyring_error(err)),
        }
    }
}

#[derive(Default)]
pub struct InMemoryCredentialStore {
    entries: RwLock<HashMap<String, String>>,
}

impl InMemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for InMemoryCredentialStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.read().map(|guard| guard.len()).unwrap_or(0);
        f.debug_struct("InMemoryCredentialStore")
            .field("entry_count", &count)
            .finish()
    }
}

impl CredentialStore for InMemoryCredentialStore {
    fn store_secret(&self, key: &str, value: &str) -> AppResult<()> {
        let mut guard = self
            .entries
            .write()
            .map_err(|err| AppError::Keyring(format!("credential store lock poisoned: {err}")))?;
        guard.insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn load_secret(&self, key: &str) -> AppResult<Option<String>> {
        let guard = self
            .entries
            .read()
            .map_err(|err| AppError::Keyring(format!("credential store lock poisoned: {err}")))?;
        Ok(guard.get(key).cloned())
    }

    fn delete_secret(&self, key: &str) -> AppResult<()> {
        let mut guard = self
            .entries
            .write()
            .map_err(|err| AppError::Keyring(format!("credential store lock poisoned: {err}")))?;
        guard.remove(key);
        Ok(())
    }
}

pub fn keyring_key_for_account(account_id: &str) -> String {
    format!("account:{account_id}")
}

fn is_valid_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn extract_portal_subdomain_from_domain(raw_domain: &str) -> Option<String> {
    let trimmed = raw_domain.trim();
    let host = trimmed
        .strip_prefix('.')
        .unwrap_or(trimmed)
        .to_ascii_lowercase();

    if host == "udemy.com" {
        return Some("www".to_string());
    }

    let subdomain = host.strip_suffix(".udemy.com")?;
    if BLOCKED_PORTAL_SUBDOMAINS.contains(&subdomain) || !is_valid_dns_label(subdomain) {
        return None;
    }

    Some(subdomain.to_string())
}

pub fn resolve_portal_subdomain(
    cookies: &[CookieRecord],
    verified_portal: &str,
) -> AppResult<String> {
    let verified = validate_portal_subdomain(verified_portal)?;
    let mut specific = None;
    let mut parent = false;
    let mut www = false;
    for cookie in cookies {
        if !cookie.secure
            || !webview::is_session_name(&cookie.name)
            || cookie.value.trim().is_empty()
        {
            continue;
        }
        let domain = cookie.domain.trim();
        let domain = domain.strip_prefix('.').unwrap_or(domain);
        let Some(tenant) = extract_portal_subdomain_from_domain(domain) else {
            continue;
        };
        if domain.eq_ignore_ascii_case("udemy.com") {
            parent = true;
        } else if tenant == "www" {
            www = true;
        } else {
            if specific.as_ref().is_some_and(|prior| prior != &tenant) {
                return Err(webview::session_error(
                    "Stored session cookies belong to conflicting Udemy portals. Sign in again.",
                ));
            }
            specific = Some(tenant);
        }
    }
    if let Some(tenant) = specific {
        if verified != "www" && verified != tenant {
            return Err(webview::session_error(
                "Stored session cookies belong to another Udemy portal. Sign in again.",
            ));
        }
        Ok(tenant)
    } else if parent || (www && verified == "www") {
        Ok(verified)
    } else {
        Err(webview::session_error(
            "No applicable Udemy session cookies. Sign in again.",
        ))
    }
}

pub fn normalize_portal_input(raw: &str) -> AppResult<String> {
    let input = raw.trim().to_ascii_lowercase();
    if input.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(AppError::InvalidInput(
            "The portal cannot contain spaces.".into(),
        ));
    }
    let host = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))
        .unwrap_or(&input)
        .trim_end_matches('/');
    let label = if host == "udemy.com" {
        "www"
    } else {
        host.strip_suffix(".udemy.com").unwrap_or(host)
    };
    validate_portal_subdomain(label)
}

pub fn validate_portal_subdomain(raw: &str) -> AppResult<String> {
    let candidate = raw.trim().to_ascii_lowercase();
    if candidate.is_empty() || candidate.len() > 63 {
        return Err(AppError::InvalidInput(
            "portal subdomain must be between 1 and 63 characters".to_string(),
        ));
    }
    if BLOCKED_PORTAL_SUBDOMAINS.contains(&candidate.as_str()) {
        return Err(AppError::InvalidInput(format!(
            "subdomain '{candidate}' is reserved for Udemy telemetry and cannot be used as a portal"
        )));
    }
    if candidate.starts_with('-') || candidate.ends_with('-') {
        return Err(AppError::InvalidInput(
            "portal subdomain cannot start or end with a hyphen".to_string(),
        ));
    }
    if !is_valid_dns_label(&candidate) {
        return Err(AppError::InvalidInput(
            "portal subdomain may only contain ASCII letters, digits, and hyphens".to_string(),
        ));
    }
    Ok(candidate)
}

pub fn login_url_for(account_type: AccountType, custom_subdomain: Option<&str>) -> AppResult<Url> {
    match account_type {
        AccountType::Personal | AccountType::PersonalPlan => {
            Url::parse("https://www.udemy.com/join/login-popup/")
                .map_err(|err| AppError::InvalidInput(format!("invalid personal login URL: {err}")))
        }
        AccountType::Gale => {
            if let Some(raw) = custom_subdomain {
                if normalize_portal_input(raw)? != "gale" {
                    return Err(AppError::InvalidInput(
                        "Gale accounts use gale.udemy.com.".into(),
                    ));
                }
            }
            Url::parse("https://gale.udemy.com/")
                .map_err(|_| AppError::InvalidInput("Invalid Gale login URL.".into()))
        }
        AccountType::Business => {
            let raw = custom_subdomain.ok_or_else(|| {
                AppError::InvalidInput("business accounts require a tenant subdomain".to_string())
            })?;
            let tenant = normalize_portal_input(raw)?;
            Url::parse(&format!("https://{tenant}.udemy.com/")).map_err(|err| {
                AppError::InvalidInput(format!("invalid business portal URL: {err}"))
            })
        }
    }
}

fn portal_for_url(url: &Url) -> Option<String> {
    if !webview::secure_origin(url) {
        return None;
    }
    let host = url.host_str()?;
    (host != "udemy.com")
        .then(|| extract_portal_subdomain_from_domain(host))
        .flatten()
}

pub fn upsert_account(db: &Database, account: &AccountDto) -> AppResult<()> {
    db.with_conn(|conn| {
        conn.execute(
            "INSERT INTO accounts (
                id,
                label,
                account_type,
                portal_subdomain,
                keyring_service_key,
                last_sync_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(id) DO UPDATE SET
                label = excluded.label,
                account_type = excluded.account_type,
                portal_subdomain = excluded.portal_subdomain,
                keyring_service_key = excluded.keyring_service_key,
                last_sync_at = excluded.last_sync_at",
            params![
                account.id,
                account.label,
                account.account_type.as_db_str(),
                account.portal_subdomain,
                account.keyring_service_key,
                account.last_sync_at,
            ],
        )?;
        Ok(())
    })
}

pub fn get_account_from_db(db: &Database, account_id: &str) -> AppResult<Option<AccountDto>> {
    db.with_conn(|conn| {
        let row = conn
            .query_row(
                "SELECT id, label, account_type, portal_subdomain, keyring_service_key, last_sync_at
                 FROM accounts
                 WHERE id = ?1",
                params![account_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<i64>>(5)?,
                    ))
                },
            )
            .optional()?;

        let Some((
            id,
            label,
            account_type_raw,
            portal_subdomain,
            keyring_service_key,
            last_sync_at,
        )) = row
        else {
            return Ok(None);
        };

        Ok(Some(AccountDto {
            id,
            label,
            account_type: AccountType::from_db_str(&account_type_raw)?,
            portal_subdomain,
            keyring_service_key,
            last_sync_at,
        }))
    })
}

pub fn list_accounts_from_db(db: &Database) -> AppResult<Vec<AccountDto>> {
    db.with_conn(|conn| {
        let mut stmt = conn.prepare(
            "SELECT id, label, account_type, portal_subdomain, keyring_service_key, last_sync_at
             FROM accounts
             ORDER BY label COLLATE NOCASE ASC, id ASC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<i64>>(5)?,
            ))
        })?;

        let mut accounts = Vec::new();
        for row in rows {
            let (id, label, account_type_raw, portal_subdomain, keyring_service_key, last_sync_at) =
                row?;
            let account_type = AccountType::from_db_str(&account_type_raw)?;
            accounts.push(AccountDto {
                id,
                label,
                account_type,
                portal_subdomain,
                keyring_service_key,
                last_sync_at,
            });
        }
        Ok(accounts)
    })
}

pub fn remove_account_and_secret(
    db: &Database,
    credentials: &dyn CredentialStore,
    account_id: &str,
) -> AppResult<()> {
    let keyring_key = db.with_tx(|tx| {
        let stored_key: Option<String> = tx
            .query_row(
                "SELECT keyring_service_key FROM accounts WHERE id = ?1",
                params![account_id],
                |row| row.get(0),
            )
            .optional()?;

        // FTS5 virtual tables do not support foreign-key cascades, so purge indexed rows explicitly.
        tx.execute(
            "DELETE FROM library_search_fts
             WHERE lecture_id IN (SELECT id FROM lectures WHERE account_id = ?1)",
            params![account_id],
        )?;
        tx.execute("DELETE FROM accounts WHERE id = ?1", params![account_id])?;
        Ok(stored_key)
    })?;

    let key_to_delete = keyring_key.unwrap_or_else(|| keyring_key_for_account(account_id));
    if delete_account_secret(credentials, &key_to_delete).is_err() {
        tracing::warn!("could not clean up removed account credentials");
        return Err(credential_error(
            "Could not remove the stored account credentials.",
        ));
    }
    Ok(())
}

fn credential_error(message: &str) -> AppError {
    AppError::Keyring(message.into())
}

#[derive(Serialize, Deserialize)]
struct SecretParts {
    parts: std::num::NonZeroUsize,
}

fn clean_staged(credentials: &dyn CredentialStore, key: &str, parts: usize) {
    for index in 0..parts {
        if credentials
            .delete_secret(&format!("{key}:{index}"))
            .is_err()
        {
            tracing::warn!("could not clean up staged account credential part");
        }
    }
    if credentials.delete_secret(key).is_err() {
        tracing::warn!("could not clean up staged account credential root");
    }
}

fn delete_account_secret(credentials: &dyn CredentialStore, key: &str) -> AppResult<()> {
    let stored = credentials
        .load_secret(key)
        .map_err(|_| credential_error("Could not read stored account credentials."))?;
    let parts = stored
        .as_deref()
        .and_then(|raw| serde_json::from_str::<SecretParts>(raw).ok())
        .map_or(0, |manifest| manifest.parts.get());
    let mut failed = false;
    for index in 0..parts {
        failed |= credentials
            .delete_secret(&format!("{key}:{index}"))
            .is_err();
    }
    if failed {
        return Err(credential_error(
            "Could not delete stored account credential parts.",
        ));
    }
    credentials
        .delete_secret(key)
        .map_err(|_| credential_error("Could not delete stored account credentials."))
}

#[cfg(test)]
pub fn save_account_cookies(
    credentials: &dyn CredentialStore,
    key: &str,
    cookies: Vec<CookieRecord>,
) -> AppResult<AccountSecrets> {
    let secrets = AccountSecrets { cookies };
    write_account_secret(credentials, key, &secrets)?;
    Ok(secrets)
}

fn write_account_secret(
    credentials: &dyn CredentialStore,
    key: &str,
    secrets: &AccountSecrets,
) -> AppResult<()> {
    let serialized = serde_json::to_string(secrets)
        .map_err(|_| credential_error("Could not serialize account credentials."))?;
    let mut parts = 0;
    let result = (|| {
        let mut start = 0;
        let mut units = 0;
        for (offset, character) in serialized.char_indices() {
            let width = character.len_utf16();
            if units + width > SECRET_CHUNK_UTF16 {
                let part_key = format!("{key}:{parts}");
                parts += 1; // Include a possibly partially written entry in compensation.
                credentials.store_secret(&part_key, &serialized[start..offset])?;
                start = offset;
                units = 0;
            }
            units += width;
        }
        if parts == 0 {
            credentials.store_secret(key, &serialized)?;
        } else {
            let part_key = format!("{key}:{parts}");
            parts += 1;
            credentials.store_secret(&part_key, &serialized[start..])?;
            let manifest = SecretParts {
                parts: std::num::NonZeroUsize::new(parts)
                    .ok_or_else(|| credential_error("Missing credential parts."))?,
            };
            credentials.store_secret(key, &serde_json::to_string(&manifest)?)?;
        }
        Ok::<_, AppError>(())
    })();
    result.map_err(|_| {
        clean_staged(credentials, key, parts);
        credential_error("Could not write account credentials.")
    })
}

pub fn load_account_secrets(
    credentials: &dyn CredentialStore,
    key: &str,
) -> AppResult<Option<AccountSecrets>> {
    let Some(mut raw) = credentials
        .load_secret(key)
        .map_err(|_| credential_error("Could not read account credentials."))?
    else {
        return Ok(None);
    };
    if let Ok(manifest) = serde_json::from_str::<SecretParts>(&raw) {
        raw.clear();
        for index in 0..manifest.parts.get() {
            let part = credentials
                .load_secret(&format!("{key}:{index}"))
                .map_err(|_| credential_error("Could not read account credential parts."))?
                .ok_or_else(|| credential_error("An account credential part is missing."))?;
            raw.push_str(&part);
        }
    }
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|_| credential_error("Invalid stored account credentials."))
}

pub(crate) fn commit_account_cookies(
    db: &Database,
    credentials: &dyn CredentialStore,
    mut account: AccountDto,
    secrets: &AccountSecrets,
) -> AppResult<AccountDto> {
    let new_key = format!(
        "{}:{}",
        keyring_key_for_account(&account.id),
        Uuid::new_v4()
    );
    write_account_secret(credentials, &new_key, secrets)?;
    let old_key = std::mem::replace(&mut account.keyring_service_key, new_key);
    if let Err(err) = upsert_account(db, &account) {
        if delete_account_secret(credentials, &account.keyring_service_key).is_err() {
            tracing::warn!("could not roll back staged account credentials");
        }
        return Err(err);
    }
    if !old_key.is_empty() && delete_account_secret(credentials, &old_key).is_err() {
        tracing::warn!("could not clean up replaced account credentials");
    }
    Ok(account)
}

type SessionEvidence = Vec<(String, String, Option<String>)>;

#[derive(Default)]
struct LoginProbe {
    attempted: Option<(u64, SessionEvidence)>,
}

impl LoginProbe {
    fn needs_probe(&mut self, generation: u64, cookies: &[CookieRecord]) -> bool {
        let Some(evidence) = session_evidence(cookies) else {
            self.attempted = None;
            return false;
        };
        let candidate = (generation, evidence);
        if self.attempted.as_ref() == Some(&candidate) {
            return false;
        }
        self.attempted = Some(candidate);
        true
    }

    fn confirms(&self, generation: u64, cookies: &[CookieRecord]) -> bool {
        self.attempted.as_ref().is_some_and(|(observed, evidence)| {
            *observed == generation
                && cookies.iter().any(|cookie| {
                    webview::is_session_name(&cookie.name)
                        && evidence.iter().any(|(name, value, path)| {
                            name == &cookie.name && value == &cookie.value && path == &cookie.path
                        })
                })
        })
    }
}

fn session_evidence(cookies: &[CookieRecord]) -> Option<SessionEvidence> {
    if !cookies
        .iter()
        .any(|cookie| webview::is_session_name(&cookie.name))
    {
        return None;
    }
    Some(
        cookies
            .iter()
            .filter(|cookie| {
                webview::is_session_name(&cookie.name)
                    || cookie.name.eq_ignore_ascii_case("cf_clearance")
            })
            .map(|cookie| {
                (
                    cookie.name.clone(),
                    cookie.value.clone(),
                    cookie.path.clone(),
                )
            })
            .collect(),
    )
}

pub(crate) fn session_probe_url(portal: &str) -> AppResult<Url> {
    let portal = validate_portal_subdomain(portal)?;
    let mut url = Url::parse(&format!(
        "https://{portal}.udemy.com/api-2.0/users/me/subscribed-courses/"
    ))
    .map_err(|_| AppError::InvalidInput("Invalid authentication probe URL.".into()))?;
    url.query_pairs_mut()
        .append_pair("page_size", "1")
        .append_pair("fields[course]", "id");
    Ok(url)
}

pub(crate) fn authenticated_probe(response: &crate::api::WebviewFetchResponse) -> bool {
    #[derive(Deserialize)]
    struct ProbeEnvelope {
        #[serde(rename = "results")]
        _results: Vec<serde::de::IgnoredAny>,
    }
    response.status == 200 && serde_json::from_str::<ProbeEnvelope>(&response.body).is_ok()
}

async fn observe_login(
    session: &SessionWindow,
    mut navigation: watch::Receiver<Navigation>,
    expected_portal: &str,
    start_url: Url,
) -> AppResult<AccountSecrets> {
    let window = &session.window;
    let cancel = &session.cancel;
    let blank_deadline = Instant::now() + Duration::from_secs(30);
    let mut nonblank = false;
    let mut ticker = interval(Duration::from_millis(750));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    window.navigate(start_url).map_err(|_| {
        AppError::Windowing("Could not start the sign-in window. Try again.".into())
    })?;
    let mut probes = LoginProbe::default();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(AppError::Cancelled),
            _ = sleep_until(blank_deadline), if !nonblank => {
                return Err(AppError::Windowing("The sign-in window did not load. Close it and try again.".into()));
            }
            changed = navigation.changed() => changed.map_err(|_| AppError::Windowing("The sign-in window stopped responding.".into()))?,
            _ = ticker.tick() => {},
        }
        let observed = navigation.borrow_and_update().clone();
        let current = window.url().map_err(|_| {
            AppError::Windowing("Could not read the sign-in window location.".into())
        })?;
        nonblank |= current.as_str() != "about:blank";
        if !observed.finished
            || observed
                .url
                .as_ref()
                .is_none_or(|url| url.origin() != current.origin())
        {
            continue;
        }
        let Some(portal) = portal_for_url(&current) else {
            continue;
        };
        if portal != expected_portal {
            continue;
        }

        let still_current = || {
            navigation.borrow().generation == observed.generation
                && window.url().ok().as_ref() == Some(&current)
        };
        let probe_url = session_probe_url(&portal)?;
        let cookies = webview::read_cookies(window, &probe_url).await;
        if !still_current() {
            continue;
        }
        if !probes.needs_probe(observed.generation, &cookies?) {
            continue;
        }
        let response = webview::fetch(window, &probe_url, cancel).await;
        if !still_current() {
            probes.attempted = None;
            continue;
        }
        match response {
            Ok(response) if authenticated_probe(&response) => {}
            Ok(_) | Err(AppError::SessionOrCloudflareChallenge(_)) => continue,
            Err(err) => return Err(err),
        }
        let refreshed = webview::read_cookies(window, &probe_url).await;
        if !still_current() {
            continue;
        }
        let cookies = refreshed?;
        if probes.confirms(observed.generation, &cookies) {
            return Ok(AccountSecrets { cookies });
        }
    }
}

#[tauri::command]
pub async fn open_login_webview(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    label: String,
    account_type: AccountType,
    portal_subdomain: Option<String>,
    account_id: Option<String>,
) -> AppResult<AccountDto> {
    let _operation = lock_account_operation(&state)?;
    let (account, login_url) = if let Some(id) = account_id {
        let account = get_account_from_db(&state.db, &id)?
            .ok_or_else(|| AppError::NotFound("Account not found.".into()))?;
        let login_url = login_url_for(account.account_type, Some(&account.portal_subdomain))?;
        (account, login_url)
    } else {
        let label = label.trim();
        if label.is_empty() {
            return Err(AppError::InvalidInput(
                "Account label cannot be empty.".into(),
            ));
        }
        let login_url = login_url_for(account_type, portal_subdomain.as_deref())?;
        let portal_subdomain = portal_for_url(&login_url)
            .ok_or_else(|| AppError::InvalidInput("Invalid sign-in portal.".into()))?;
        (
            AccountDto {
                id: Uuid::new_v4().to_string(),
                label: label.into(),
                account_type,
                portal_subdomain,
                keyring_service_key: String::new(),
                last_sync_at: None,
            },
            login_url,
        )
    };
    let cancel = state.tokens.child_token();
    webview::clean_stale(&app).await?;
    if cancel.is_cancelled() {
        return Err(AppError::Cancelled);
    }
    let profile = Uuid::new_v4();
    let window_label = format!("{}{profile}", webview::LOGIN_PREFIX);
    let builder = webview::temporary_builder(&app, &window_label, profile)?
        .title("Sign in to Udemy")
        .inner_size(1024.0, 760.0)
        .center()
        .focused(true)
        .on_navigation(|url| matches!(url.scheme(), "https") || url.as_str() == "about:blank");
    let (builder, navigation) = webview::observe(builder);
    let window = match builder.build() {
        Ok(window) => window,
        Err(_) => {
            webview::remove_profile(&app, profile).await;
            return Err(AppError::Windowing(
                "Could not open the sign-in window. Try again.".into(),
            ));
        }
    };
    let session = SessionWindow::new(window, cancel, profile);
    let observed = tokio::select! {
        biased;
        _ = session.cancel.cancelled() => Err(AppError::Cancelled),
        _ = tokio::time::sleep(Duration::from_secs(600)) => Err(AppError::Windowing("Sign-in timed out. Try again.".into())),
        result = observe_login(&session, navigation, &account.portal_subdomain, login_url) => result,
    };
    let result = match observed {
        Ok(secrets) if !session.cancel.is_cancelled() => {
            commit_account_cookies(&state.db, state.credentials.as_ref(), account, &secrets)
        }
        Ok(_) => Err(AppError::Cancelled),
        Err(err) => Err(err),
    };
    match result {
        Ok(account) => {
            // Teardown cannot turn a durable sign-in into a failed sign-in retry.
            let _ = session.finish(Ok(())).await;
            Ok(account)
        }
        Err(err) => session.finish(Err(err)).await,
    }
}

#[tauri::command]
pub fn list_accounts(state: tauri::State<'_, AppState>) -> AppResult<Vec<AccountDto>> {
    list_accounts_from_db(&state.db)
}

pub(crate) fn lock_account_operation(
    state: &AppState,
) -> AppResult<tokio::sync::MutexGuard<'_, ()>> {
    state
        .account_operation
        .try_lock()
        .map_err(|_| AppError::InvalidInput("An account operation is already in progress.".into()))
}

#[tauri::command]
pub async fn remove_account(
    state: tauri::State<'_, AppState>,
    account_id: String,
) -> AppResult<()> {
    let _operation = lock_account_operation(&state)?;
    remove_account_and_secret(&state.db, state.credentials.as_ref(), &account_id)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn sample_cookie(name: &str, value: &str, domain: &str) -> CookieRecord {
        CookieRecord {
            name: name.to_string(),
            value: value.to_string(),
            domain: domain.to_string(),
            path: Some("/".to_string()),
            secure: true,
            http_only: true,
        }
    }

    #[test]
    fn account_type_roundtrips_db_and_serde_snake_case() {
        let cases = [
            (AccountType::Personal, "personal"),
            (AccountType::PersonalPlan, "personal_plan"),
            (AccountType::Business, "business"),
            (AccountType::Gale, "gale"),
        ];

        for (variant, expected) in cases {
            assert_eq!(variant.as_db_str(), expected);
            assert_eq!(AccountType::from_db_str(expected).unwrap(), variant);
            assert_eq!(
                serde_json::to_value(variant).unwrap(),
                serde_json::Value::String(expected.to_string())
            );
            assert_eq!(
                serde_json::from_value::<AccountType>(serde_json::Value::String(
                    expected.to_string()
                ))
                .unwrap(),
                variant
            );
        }

        let err = AccountType::from_db_str("enterprise").unwrap_err();
        assert_eq!(err.code(), "INVALID_INPUT");
    }

    #[test]
    fn login_url_for_builds_portal_urls_and_rejects_invalid_business_tenants() {
        assert_eq!(
            login_url_for(AccountType::Personal, None).unwrap().as_str(),
            "https://www.udemy.com/join/login-popup/"
        );
        assert_eq!(
            login_url_for(AccountType::PersonalPlan, Some("ignored"))
                .unwrap()
                .as_str(),
            "https://www.udemy.com/join/login-popup/"
        );
        assert_eq!(
            login_url_for(AccountType::Gale, None).unwrap().as_str(),
            "https://gale.udemy.com/"
        );
        assert_eq!(
            login_url_for(AccountType::Business, Some("Acme-Corp-42"))
                .unwrap()
                .as_str(),
            "https://acme-corp-42.udemy.com/"
        );

        for invalid in [
            None,
            Some(""),
            Some("   "),
            Some("trk"),
            Some("TRK"),
            Some("-acme"),
            Some("acme-"),
            Some("acme.evil"),
            Some("acme/admin"),
            Some("acme@evil"),
            Some("acme?next=1"),
            Some("acme corp"),
        ] {
            let err = login_url_for(AccountType::Business, invalid).unwrap_err();
            assert_eq!(
                err.code(),
                "INVALID_INPUT",
                "expected invalid input for tenant {invalid:?}"
            );
        }
    }

    #[test]
    fn in_memory_credential_store_and_secret_helpers_roundtrip() {
        let store = InMemoryCredentialStore::new();
        let key = keyring_key_for_account("acc-1");

        assert_eq!(load_account_secrets(&store, &key).unwrap(), None);

        let cookies = vec![
            sample_cookie("access_token", "tok_live_123", ".udemy.com"),
            sample_cookie("dj_session_id", "dj_456", ".udemy.com"),
            sample_cookie("client_id", "cid_789", ".udemy.com"),
        ];

        let saved = save_account_cookies(&store, &key, cookies.clone()).unwrap();
        assert_eq!(saved.cookies, cookies);

        let loaded = load_account_secrets(&store, &key).unwrap().unwrap();
        assert_eq!(loaded, saved);

        let debug_repr = format!("{store:?}");
        assert!(!debug_repr.contains("tok_live_123"));
        assert!(debug_repr.contains("entry_count: 1"));

        store.delete_secret(&key).unwrap();
        assert_eq!(load_account_secrets(&store, &key).unwrap(), None);
        store.delete_secret(&key).unwrap();
    }

    #[test]
    fn dj_cookie_requires_a_successful_probe_and_parent_cookie_seeds_on_the_portal() {
        let input = [
            sample_cookie("dj_session_id", "dj", ".udemy.com"),
            sample_cookie("access_token", "unrelated", "other.udemy.com"),
            sample_cookie("client_id", "cid", "gale.udemy.com"),
        ];
        let cookies = webview::applicable_cookies(&input, "gale.udemy.com");
        assert!(session_evidence(&cookies).is_some());
        let mut response = crate::api::WebviewFetchResponse {
            request_id: "probe".into(),
            status: 403,
            body: r#"{"results":[]}"#.into(),
        };
        assert!(!authenticated_probe(&response));
        response.status = 200;
        assert!(authenticated_probe(&response));
        response.body = r#"{"detail":"anonymous"}"#.into();
        assert!(!authenticated_probe(&response));
        let mut native = Vec::new();
        webview::seed_cookies("gale.udemy.com", &input, |cookie| {
            native.push(cookie);
            Ok(())
        })
        .unwrap();
        let dj = native
            .iter()
            .find(|cookie| cookie.name() == "dj_session_id")
            .unwrap();
        assert_eq!(dj.domain(), Some("gale.udemy.com"));
        assert_eq!(dj.path(), Some("/"));
        assert_eq!(dj.secure(), Some(true));
        assert_eq!(dj.http_only(), Some(true));
        assert_eq!(native.len(), 2);
    }

    #[test]
    fn login_probes_cookie_arrival_once_per_candidate_and_rejects_stale_evidence() {
        let mut probes = LoginProbe::default();
        let dj = sample_cookie("dj_session_id", "first", ".udemy.com");
        let same = std::slice::from_ref(&dj);
        assert!(!probes.needs_probe(1, &[]));
        assert!(probes.needs_probe(1, same));
        assert!(!probes.needs_probe(1, same));
        assert!(probes.confirms(1, same));
        assert!(!probes.confirms(2, same));
        assert!(probes.needs_probe(2, same));
        let fresh = [sample_cookie("dj_session_id", "rotated", ".udemy.com")];
        assert!(!probes.confirms(2, &fresh));
        assert!(probes.needs_probe(2, &fresh));
        assert!(probes.confirms(2, &fresh));
        assert!(!probes.needs_probe(2, &fresh));
        assert!(!probes.needs_probe(2, &[]));
        assert!(probes.needs_probe(3, same));
    }

    #[test]
    fn sqlite_account_upsert_list_and_remove_cascades_and_cleans_keyring() {
        let state = AppState::new_in_memory(PathBuf::from("test-auth-data")).unwrap();

        let acc_a = AccountDto {
            id: "acc-a".to_string(),
            label: "Work Business".to_string(),
            account_type: AccountType::Business,
            portal_subdomain: "acme".to_string(),
            keyring_service_key: keyring_key_for_account("acc-a"),
            last_sync_at: None,
        };
        let acc_b = AccountDto {
            id: "acc-b".to_string(),
            label: "Personal Learning".to_string(),
            account_type: AccountType::Personal,
            portal_subdomain: "www".to_string(),
            keyring_service_key: keyring_key_for_account("acc-b"),
            last_sync_at: Some(1_700_000_000),
        };

        upsert_account(&state.db, &acc_a).unwrap();
        upsert_account(&state.db, &acc_b).unwrap();

        save_account_cookies(
            state.credentials.as_ref(),
            &acc_a.keyring_service_key,
            vec![sample_cookie("access_token", "tok-a", "acme.udemy.com")],
        )
        .unwrap();
        save_account_cookies(
            state.credentials.as_ref(),
            &acc_b.keyring_service_key,
            vec![sample_cookie("access_token", "tok-b", "www.udemy.com")],
        )
        .unwrap();

        let mut acc_a_updated = acc_a.clone();
        acc_a_updated.portal_subdomain = "acme-sso".to_string();
        acc_a_updated.last_sync_at = Some(1_700_000_500);
        upsert_account(&state.db, &acc_a_updated).unwrap();

        let listed = list_accounts_from_db(&state.db).unwrap();
        assert_eq!(listed, vec![acc_b.clone(), acc_a_updated.clone()]);

        state
            .db
            .with_conn(|conn| {
                conn.execute(
                    "INSERT INTO courses (id, account_id, title) VALUES (101, 'acc-a', 'Rust Deep Dive')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO sections (id, course_id, account_id, object_index, title)
                     VALUES (201, 101, 'acc-a', 1, 'Async Runtime')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO lectures (id, section_id, course_id, account_id, object_index, title, asset_type)
                     VALUES (301, 201, 101, 'acc-a', 1, 'Tokio Tasks', 'Video')",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO notes (id, course_id, lecture_id, position_sec, note_type, markdown_body, updated_at)
                     VALUES ('note-a', 101, 301, 10, 'note', 'pinning rules', 1700000100)",
                    [],
                )?;
                conn.execute(
                    "INSERT INTO download_queue (lecture_id, status) VALUES (301, 'pending')",
                    [],
                )?;
                Ok(())
            })
            .unwrap();
        state
            .db
            .index_fts_entry("note", 101, 301, 10_000, "pinning rules")
            .unwrap();

        remove_account_and_secret(&state.db, state.credentials.as_ref(), "acc-a").unwrap();

        assert_eq!(
            list_accounts_from_db(&state.db).unwrap(),
            vec![acc_b.clone()]
        );
        assert_eq!(
            load_account_secrets(state.credentials.as_ref(), &acc_a.keyring_service_key).unwrap(),
            None
        );
        assert_eq!(
            load_account_secrets(state.credentials.as_ref(), &acc_b.keyring_service_key)
                .unwrap()
                .unwrap()
                .cookies[0]
                .value,
            "tok-b"
        );

        state
            .db
            .with_conn(|conn| {
                for table in ["courses", "sections", "lectures", "notes", "download_queue"] {
                    let count: i64 =
                        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                            row.get(0)
                        })?;
                    assert_eq!(count, 0, "expected cascaded delete in {table}");
                }
                Ok(())
            })
            .unwrap();
        assert!(state.db.search_fts("pinning", 10).unwrap().is_empty());

        remove_account_and_secret(&state.db, state.credentials.as_ref(), "acc-a").unwrap();
    }

    #[test]
    fn portal_input_and_cookie_scope_are_strict() {
        for (raw, expected) in [
            ("www", "www"),
            ("udemy.com", "www"),
            (" HTTPS://Acme-Corp.udemy.com/// ", "acme-corp"),
            ("gale.udemy.com/", "gale"),
        ] {
            assert_eq!(normalize_portal_input(raw).unwrap(), expected);
        }
        for invalid in [
            "",
            "//www.udemy.com",
            "https:// www.udemy.com",
            "acme .udemy.com",
            "https://user@www.udemy.com",
            "www.udemy.com:443",
            "www.udemy.com.udemy.com",
            "a.b.udemy.com",
            "other.example",
            "analytics.udemy.com",
            "www?x",
            "www#x",
        ] {
            assert!(normalize_portal_input(invalid).is_err(), "{invalid}");
        }
        assert!(normalize_portal_input(&"a".repeat(64)).is_err());
        assert!(login_url_for(AccountType::Gale, Some("other")).is_err());
        let parent = sample_cookie("dj_session_id", "dj", ".udemy.com");
        for tenant in ["www", "gale", "acme"] {
            assert_eq!(
                resolve_portal_subdomain(std::slice::from_ref(&parent), tenant).unwrap(),
                tenant
            );
        }
        let tenant = sample_cookie("access_token", "tok", "acme.udemy.com");
        let other = sample_cookie("access_token", "tok", "other.udemy.com");
        let tracking = sample_cookie("access_token", "tok", "trk.udemy.com");
        let client = sample_cookie("client_id", "tok", "acme.udemy.com");
        assert_eq!(
            resolve_portal_subdomain(&[parent, tenant.clone(), tracking.clone()], "www").unwrap(),
            "acme"
        );
        assert!(resolve_portal_subdomain(&[tenant.clone(), other], "www").is_err());
        assert!(resolve_portal_subdomain(&[tenant], "gale").is_err());
        assert!(resolve_portal_subdomain(&[tracking, client], "acme").is_err());
    }

    #[derive(Debug, Default)]
    struct FaultStore {
        inner: InMemoryCredentialStore,
        fail_manifest: std::sync::atomic::AtomicBool,
    }

    impl CredentialStore for FaultStore {
        fn store_secret(&self, key: &str, value: &str) -> AppResult<()> {
            if self
                .fail_manifest
                .load(std::sync::atomic::Ordering::Relaxed)
                && serde_json::from_str::<SecretParts>(value).is_ok()
            {
                return Err(AppError::Keyring("fixture failure".into()));
            }
            assert!(value.encode_utf16().count() <= SECRET_CHUNK_UTF16);
            self.inner.store_secret(key, value)
        }

        fn load_secret(&self, key: &str) -> AppResult<Option<String>> {
            self.inner.load_secret(key)
        }

        fn delete_secret(&self, key: &str) -> AppResult<()> {
            self.inner.delete_secret(key)
        }
    }

    #[test]
    fn multipart_reconnect_is_atomic_and_preserves_identity() {
        use std::sync::atomic::Ordering;
        let db = Database::open_in_memory().unwrap();
        let credentials = FaultStore::default();
        let legacy = AccountDto {
            id: "legacy".into(),
            label: "Existing account".into(),
            account_type: AccountType::Gale,
            portal_subdomain: "gale".into(),
            last_sync_at: Some(42),
            keyring_service_key: "account:legacy".into(),
        };
        credentials
            .store_secret(
                &legacy.keyring_service_key,
                r#"{"cookies":[],"access_token":"old"}"#,
            )
            .unwrap();
        upsert_account(&db, &legacy).unwrap();
        let secrets = AccountSecrets {
            cookies: vec![sample_cookie(
                "access_token",
                &"🦀é".repeat(1300),
                ".udemy.com",
            )],
        };
        credentials.fail_manifest.store(true, Ordering::Relaxed);
        assert!(commit_account_cookies(&db, &credentials, legacy.clone(), &secrets).is_err());
        credentials.fail_manifest.store(false, Ordering::Relaxed);
        db.with_conn(|conn| {
            conn.execute_batch("CREATE TRIGGER reject_account BEFORE INSERT ON accounts BEGIN SELECT RAISE(ABORT, 'fixture'); END;")?;
            Ok(())
        }).unwrap();
        assert!(commit_account_cookies(&db, &credentials, legacy.clone(), &secrets).is_err());
        assert_eq!(credentials.inner.entries.read().unwrap().len(), 1);
        assert_eq!(
            get_account_from_db(&db, &legacy.id).unwrap(),
            Some(legacy.clone())
        );
        assert!(
            load_account_secrets(&credentials, &legacy.keyring_service_key)
                .unwrap()
                .is_some()
        );
        db.with_conn(|conn| {
            conn.execute_batch("DROP TRIGGER reject_account;")?;
            Ok(())
        })
        .unwrap();
        let saved = commit_account_cookies(&db, &credentials, legacy.clone(), &secrets).unwrap();
        assert_eq!(saved.id, legacy.id);
        assert_eq!(saved.last_sync_at, legacy.last_sync_at);
        assert_eq!(saved.label, legacy.label);
        assert_eq!(saved.portal_subdomain, legacy.portal_subdomain);
        assert_eq!(saved.account_type, legacy.account_type);
        assert_eq!(
            load_account_secrets(&credentials, &saved.keyring_service_key).unwrap(),
            Some(secrets)
        );
        assert!(credentials
            .load_secret(&legacy.keyring_service_key)
            .unwrap()
            .is_none());
        credentials
            .delete_secret(&format!("{}:1", saved.keyring_service_key))
            .unwrap();
        assert!(matches!(
            load_account_secrets(&credentials, &saved.keyring_service_key),
            Err(AppError::Keyring(_))
        ));
        remove_account_and_secret(&db, &credentials, &saved.id).unwrap();
        assert!(credentials.inner.entries.read().unwrap().is_empty());
    }
}
