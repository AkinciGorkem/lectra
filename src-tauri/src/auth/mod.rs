use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use tauri::webview::PageLoadEvent;
use tauri::{Emitter, WebviewUrl, WebviewWindowBuilder};
use url::Url;
use uuid::Uuid;

use crate::db::Database;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

pub const KEYRING_SERVICE_NAME: &str = "dev.lectra.app";
pub const ACCOUNT_AUTHENTICATED_EVENT: &str = "lectra://account-authenticated";

const SESSION_COOKIE_NAMES: &[&str] = &["access_token", "dj_session_id", "client_id"];
const PORTAL_SESSION_COOKIE_NAMES: &[&str] = &["access_token", "dj_session_id"];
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
    pub access_token: Option<String>,
}

pub trait CredentialStore: Send + Sync + fmt::Debug {
    fn store_secret(&self, key: &str, value: &str) -> AppResult<()>;
    fn load_secret(&self, key: &str) -> AppResult<Option<String>>;
    fn delete_secret(&self, key: &str) -> AppResult<()>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsKeyringStore;

fn map_keyring_error(err: keyring::Error) -> AppError {
    AppError::Keyring(err.to_string())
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

pub fn resolve_portal_subdomain(cookies: &[CookieRecord]) -> AppResult<String> {
    let mut fallback_www = false;

    for cookie in cookies {
        let is_session_cookie = PORTAL_SESSION_COOKIE_NAMES
            .iter()
            .any(|name| cookie.name.eq_ignore_ascii_case(name));
        if !is_session_cookie || cookie.value.trim().is_empty() {
            continue;
        }

        let Some(subdomain) = extract_portal_subdomain_from_domain(&cookie.domain) else {
            continue;
        };

        if subdomain == "www" {
            fallback_www = true;
        } else {
            return Ok(subdomain);
        }
    }

    if fallback_www {
        return Ok("www".to_string());
    }

    Err(AppError::PortalResolutionFailed(
        "no valid non-tracking Udemy session cookie found".to_string(),
    ))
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
        AccountType::Gale => Url::parse("https://gale.udemy.com/")
            .map_err(|err| AppError::InvalidInput(format!("invalid Gale login URL: {err}"))),
        AccountType::Business => {
            let raw = custom_subdomain.ok_or_else(|| {
                AppError::InvalidInput("business accounts require a tenant subdomain".to_string())
            })?;
            let tenant = validate_portal_subdomain(raw)?;
            Url::parse(&format!("https://{tenant}.udemy.com/")).map_err(|err| {
                AppError::InvalidInput(format!("invalid business portal URL: {err}"))
            })
        }
    }
}

fn is_udemy_portal_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url
            .host_str()
            .and_then(extract_portal_subdomain_from_domain)
            .is_some()
}

fn extract_authenticated_session_cookies(cookies: &[CookieRecord]) -> Option<Vec<CookieRecord>> {
    // Only retain essential session cookies to stay well under Windows Credential Manager's
    // 2560-byte UTF-16LE CRED_MAX_CREDENTIAL_BLOB_SIZE limit.
    let session_cookies: Vec<CookieRecord> = cookies
        .iter()
        .filter(|cookie| {
            SESSION_COOKIE_NAMES
                .iter()
                .any(|name| cookie.name.eq_ignore_ascii_case(name))
                && !cookie.value.trim().is_empty()
                && extract_portal_subdomain_from_domain(&cookie.domain).is_some()
        })
        .cloned()
        .collect();

    let has_access_token = session_cookies
        .iter()
        .any(|cookie| cookie.name.eq_ignore_ascii_case("access_token"));
    if has_access_token {
        Some(session_cookies)
    } else {
        None
    }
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
    credentials.delete_secret(&key_to_delete)
}

pub fn save_account_cookies(
    credentials: &dyn CredentialStore,
    keyring_service_key: &str,
    cookies: Vec<CookieRecord>,
) -> AppResult<AccountSecrets> {
    let access_token = cookies
        .iter()
        .find(|cookie| {
            cookie.name.eq_ignore_ascii_case("access_token") && !cookie.value.trim().is_empty()
        })
        .map(|cookie| cookie.value.clone());

    let secrets = AccountSecrets {
        cookies,
        access_token,
    };
    let serialized = serde_json::to_string(&secrets)?;
    credentials.store_secret(keyring_service_key, &serialized)?;
    Ok(secrets)
}

pub fn load_account_secrets(
    credentials: &dyn CredentialStore,
    keyring_service_key: &str,
) -> AppResult<Option<AccountSecrets>> {
    let Some(raw) = credentials.load_secret(keyring_service_key)? else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_str(&raw)?))
}

#[tauri::command]
pub async fn open_login_webview(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    label: String,
    account_type: AccountType,
    portal_subdomain: Option<String>,
) -> AppResult<AccountDto> {
    let trimmed_label = label.trim();
    if trimmed_label.is_empty() {
        return Err(AppError::InvalidInput(
            "account label cannot be empty".to_string(),
        ));
    }

    let login_url = login_url_for(account_type, portal_subdomain.as_deref())?;
    let initial_subdomain = login_url
        .host_str()
        .and_then(extract_portal_subdomain_from_domain)
        .unwrap_or_else(|| "www".to_string());

    let id = Uuid::new_v4().to_string();
    let keyring_service_key = keyring_key_for_account(&id);
    let account = AccountDto {
        id: id.clone(),
        label: trimmed_label.to_string(),
        account_type,
        portal_subdomain: initial_subdomain,
        keyring_service_key,
        last_sync_at: None,
    };

    upsert_account(&state.db, &account)?;

    let window_label = format!("login-{id}");
    let app_handle = app.clone();
    let db = state.db.clone();
    let credentials = Arc::clone(&state.credentials);
    let captured = Arc::new(AtomicBool::new(false));
    let account_for_hook = account.clone();

    let build_result =
        WebviewWindowBuilder::new(&app, &window_label, WebviewUrl::External(login_url))
            .title(format!("Sign in to Udemy — {}", account.label))
            .inner_size(1024.0, 760.0)
            .resizable(true)
            .center()
            // Isolate each login webview so adding a second Udemy account never reuses an
            // existing WebView2 browser session cookie jar.
            .incognito(true)
            .on_page_load(move |window, payload| {
                tracing::debug!(
                    account_id = %account_for_hook.id,
                    event = ?payload.event(),
                    host = payload.url().host_str().unwrap_or_default(),
                    "login webview page load"
                );
                if payload.event() != PageLoadEvent::Finished {
                    return;
                }
                if captured.load(Ordering::Acquire) {
                    return;
                }

                let page_url = payload.url();
                if !is_udemy_portal_url(page_url) {
                    return;
                }

                let window = window.clone();
                let page_url = page_url.clone();
                let account_for_hook = account_for_hook.clone();
                let app_handle = app_handle.clone();
                let db = db.clone();
                let credentials = Arc::clone(&credentials);
                let captured = Arc::clone(&captured);

                // WebView2 cookie reads wait for a COM completion callback. Return from
                // the page-load handler before waiting so the UI thread can dispatch it.
                drop(tauri::async_runtime::spawn_blocking(move || {
                    if captured.load(Ordering::Acquire) {
                        return;
                    }
                    let raw_cookies = match window.cookies_for_url(page_url.clone()) {
                        Ok(cookies) => cookies,
                        Err(err) => {
                            tracing::warn!(
                                account_id = %account_for_hook.id,
                                error = %err,
                                "failed to read cookies from login webview"
                            );
                            return;
                        }
                    };

                    let fallback_domain = page_url.host_str().unwrap_or_default();
                    let cookie_records: Vec<CookieRecord> = raw_cookies
                        .into_iter()
                        .map(|cookie| CookieRecord {
                            name: cookie.name().to_string(),
                            value: cookie.value().to_string(),
                            domain: cookie
                                .domain()
                                .map(str::to_string)
                                .unwrap_or_else(|| fallback_domain.to_string()),
                            path: cookie.path().map(str::to_string),
                            secure: cookie.secure().unwrap_or(false),
                            http_only: cookie.http_only().unwrap_or(false),
                        })
                        .collect();

                    let Some(session_cookies) =
                        extract_authenticated_session_cookies(&cookie_records)
                    else {
                        return;
                    };

                    let resolved_subdomain = match resolve_portal_subdomain(&session_cookies) {
                        Ok(subdomain) => subdomain,
                        Err(err) => {
                            tracing::warn!(
                                account_id = %account_for_hook.id,
                                error = %err,
                                "failed to resolve portal subdomain from captured session cookies"
                            );
                            return;
                        }
                    };

                    if captured.swap(true, Ordering::AcqRel) {
                        return;
                    }

                    let mut updated_account = account_for_hook.clone();
                    updated_account.portal_subdomain = resolved_subdomain;

                    if let Err(err) = save_account_cookies(
                        credentials.as_ref(),
                        &updated_account.keyring_service_key,
                        session_cookies,
                    ) {
                        captured.store(false, Ordering::Release);
                        tracing::error!(
                            account_id = %updated_account.id,
                            error = %err,
                            "failed to persist captured session cookies"
                        );
                        return;
                    }

                    if let Err(err) = upsert_account(&db, &updated_account) {
                        captured.store(false, Ordering::Release);
                        tracing::error!(
                            account_id = %updated_account.id,
                            error = %err,
                            "failed to update account metadata after authentication"
                        );
                        return;
                    }

                    if let Err(err) = app_handle.emit(ACCOUNT_AUTHENTICATED_EVENT, &updated_account)
                    {
                        tracing::warn!(
                            account_id = %updated_account.id,
                            error = %err,
                            "failed to emit account-authenticated event"
                        );
                    }

                    if let Err(err) = window.close() {
                        tracing::warn!(
                            account_id = %updated_account.id,
                            error = %err,
                            "failed to close login webview after authentication"
                        );
                    }
                }));
            })
            .build();

    if let Err(err) = build_result {
        let _ = remove_account_and_secret(&state.db, state.credentials.as_ref(), &account.id);
        return Err(AppError::Windowing(err.to_string()));
    }

    Ok(account)
}

#[tauri::command]
pub fn list_accounts(state: tauri::State<'_, AppState>) -> AppResult<Vec<AccountDto>> {
    list_accounts_from_db(&state.db)
}

#[tauri::command]
pub fn remove_account(state: tauri::State<'_, AppState>, account_id: String) -> AppResult<()> {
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
        assert_eq!(saved.access_token.as_deref(), Some("tok_live_123"));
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
    fn extract_authenticated_session_requires_access_token_and_filters_to_session_cookies() {
        let unauthenticated = vec![
            sample_cookie("client_id", "cid_only", ".udemy.com"),
            sample_cookie("ud_cache_language", "en", ".udemy.com"),
        ];
        assert!(extract_authenticated_session_cookies(&unauthenticated).is_none());

        let authenticated = vec![
            sample_cookie("client_id", "cid_1", ".udemy.com"),
            sample_cookie("dj_session_id", "dj_2", ".udemy.com"),
            sample_cookie("access_token", "tok_3", ".udemy.com"),
            sample_cookie("_ga", "GA1.2.999", ".udemy.com"),
        ];
        let extracted = extract_authenticated_session_cookies(&authenticated).unwrap();
        let names: Vec<&str> = extracted.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["client_id", "dj_session_id", "access_token"]);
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
                .access_token
                .as_deref(),
            Some("tok-b")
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
    fn resolve_portal_subdomain_handles_www_and_bare_udemy_domains() {
        assert_eq!(
            resolve_portal_subdomain(&[sample_cookie("access_token", "tok", "www.udemy.com")])
                .unwrap(),
            "www"
        );
        assert_eq!(
            resolve_portal_subdomain(&[sample_cookie("access_token", "tok", ".www.udemy.com")])
                .unwrap(),
            "www"
        );
        assert_eq!(
            resolve_portal_subdomain(&[sample_cookie("access_token", "tok", ".udemy.com")])
                .unwrap(),
            "www"
        );
        assert_eq!(
            resolve_portal_subdomain(&[sample_cookie("DJ_SESSION_ID", "dj", "UDEMY.COM")]).unwrap(),
            "www"
        );
    }

    #[test]
    fn resolve_portal_subdomain_prefers_enterprise_tenant_over_wildcard_domain() {
        let wildcard_first = vec![
            sample_cookie("access_token", "tok_sso", ".udemy.com"),
            sample_cookie("dj_session_id", "dj_sso", "acme-corp.udemy.com"),
        ];
        assert_eq!(
            resolve_portal_subdomain(&wildcard_first).unwrap(),
            "acme-corp"
        );

        let tenant_first = vec![
            sample_cookie("DJ_SESSION_ID", "dj_sso", ".ACME-CORP.UDEMY.COM"),
            sample_cookie("access_token", "tok_sso", "www.udemy.com"),
        ];
        assert_eq!(
            resolve_portal_subdomain(&tenant_first).unwrap(),
            "acme-corp"
        );
    }

    #[test]
    fn resolve_portal_subdomain_resolves_gale_public_library() {
        let gale_only = vec![sample_cookie("access_token", "tok_gale", "gale.udemy.com")];
        assert_eq!(resolve_portal_subdomain(&gale_only).unwrap(), "gale");

        let gale_with_wildcard = vec![
            sample_cookie("access_token", "tok_gale", ".udemy.com"),
            sample_cookie("dj_session_id", "dj_gale", ".gale.udemy.com"),
        ];
        assert_eq!(
            resolve_portal_subdomain(&gale_with_wildcard).unwrap(),
            "gale"
        );
    }

    #[test]
    fn resolve_portal_subdomain_ignores_trk_and_telemetry_cookies_and_falls_back_or_errors() {
        let with_valid_fallback = vec![
            sample_cookie("access_token", "trk_tok", "trk.udemy.com"),
            sample_cookie("dj_session_id", "sub_trk_dj", "sub.trk.udemy.com"),
            sample_cookie("access_token", "analytics_tok", "analytics.udemy.com"),
            sample_cookie("dj_session_id", "events_dj", "events.udemy.com"),
            sample_cookie("access_token", "pixel_tok", "pixel.udemy.com"),
            sample_cookie("access_token", "real_tok", ".udemy.com"),
        ];
        assert_eq!(
            resolve_portal_subdomain(&with_valid_fallback).unwrap(),
            "www"
        );

        let with_tenant_fallback = vec![
            sample_cookie("access_token", "trk_tok", ".trk.udemy.com"),
            sample_cookie("dj_session_id", "sub_trk_dj", "edge.trk.udemy.com"),
            sample_cookie("dj_session_id", "tenant_dj", "acme-corp.udemy.com"),
        ];
        assert_eq!(
            resolve_portal_subdomain(&with_tenant_fallback).unwrap(),
            "acme-corp"
        );

        let only_invalid_or_tracking = vec![
            sample_cookie("access_token", "trk_tok", "trk.udemy.com"),
            sample_cookie("dj_session_id", "sub_trk_dj", "sub.trk.udemy.com"),
            sample_cookie("access_token", "analytics_tok", "analytics.udemy.com"),
            sample_cookie("dj_session_id", "events_dj", "events.udemy.com"),
            sample_cookie("access_token", "pixel_tok", "pixel.udemy.com"),
            sample_cookie("access_token", "foreign_tok", "eviludemy.com"),
            sample_cookie("access_token", "foreign_tok2", "udemy.com.evil.com"),
            sample_cookie("access_token", "multi_label", "a.b.udemy.com"),
            sample_cookie("access_token", "bad_label", "-acme.udemy.com"),
            sample_cookie("access_token", "   ", "acme-corp.udemy.com"),
            sample_cookie("client_id", "cid_only", "acme-corp.udemy.com"),
            sample_cookie("_ga", "GA1.2.3", "gale.udemy.com"),
        ];
        let err = resolve_portal_subdomain(&only_invalid_or_tracking).unwrap_err();
        assert_eq!(err.code(), "PORTAL_RESOLUTION_FAILED");

        let empty_err = resolve_portal_subdomain(&[]).unwrap_err();
        assert_eq!(empty_err.code(), "PORTAL_RESOLUTION_FAILED");
    }

    #[test]
    fn extract_authenticated_session_ignores_tracking_domain_tokens() {
        let trk_only = vec![
            sample_cookie("access_token", "trk_tok", "trk.udemy.com"),
            sample_cookie("dj_session_id", "sub_trk_dj", "sub.trk.udemy.com"),
        ];
        assert!(extract_authenticated_session_cookies(&trk_only).is_none());

        let mixed = vec![
            sample_cookie("access_token", "trk_tok", "trk.udemy.com"),
            sample_cookie("access_token", "real_tok", ".udemy.com"),
            sample_cookie("dj_session_id", "tenant_dj", "acme-corp.udemy.com"),
        ];
        let extracted = extract_authenticated_session_cookies(&mixed).unwrap();
        assert_eq!(extracted.len(), 2);
        assert_eq!(resolve_portal_subdomain(&extracted).unwrap(), "acme-corp");
    }
}
