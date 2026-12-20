use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use tauri::webview::{Cookie, PageLoadEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use tokio::sync::{oneshot, watch};
use tokio::time::{sleep, sleep_until, timeout, Instant};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

use crate::auth::CookieRecord;
use crate::error::{AppError, AppResult};

use super::WebviewFetchResponse;

const POLL: Duration = Duration::from_millis(100);
const TEARDOWN: Duration = Duration::from_secs(2);
const SYNC_PREFIX: &str = "sync-bridge-";
pub(crate) const LOGIN_PREFIX: &str = "login-";

fn transport(message: &str) -> AppError {
    AppError::Sync(message.into())
}

pub(crate) fn session_error(message: &str) -> AppError {
    AppError::SessionOrCloudflareChallenge(message.into())
}

pub(crate) fn secure_origin(url: &Url) -> bool {
    url.scheme() == "https"
        && url.host_str().is_some()
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

fn same_origin(url: &Url, expected: &Url) -> bool {
    secure_origin(url) && url.origin() == expected.origin()
}

async fn bounded<T>(
    cancel: &CancellationToken,
    deadline: Instant,
    future: impl Future<Output = AppResult<T>>,
) -> AppResult<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(AppError::Cancelled),
        _ = sleep_until(deadline) => Err(transport("Browser session timed out.")),
        result = future => result,
    }
}

async fn evaluate<T: serde::de::DeserializeOwned>(
    window: &WebviewWindow,
    script: String,
) -> AppResult<T> {
    let (tx, rx) = oneshot::channel();
    let tx = Mutex::new(Some(tx));
    window
        .eval_with_callback(script, move |json| {
            if let Some(tx) = tx
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                let _ = tx.send(json);
            }
        })
        .map_err(|_| transport("Could not evaluate browser session request."))?;
    let json = rx
        .await
        .map_err(|_| transport("Browser stopped responding."))?;
    serde_json::from_str(&json).map_err(|_| transport("Invalid browser session response."))
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum FetchState {
    Pending,
    Done { status: u16, body: String },
    Redirect,
    Failed,
}

#[derive(Deserialize)]
struct FetchReply {
    request_id: String,
    #[serde(flatten)]
    state: FetchState,
}

impl FetchReply {
    fn checked(self, request_id: &str) -> AppResult<FetchState> {
        if self.request_id != request_id {
            return Err(transport("Mismatched browser session response."));
        }
        Ok(self.state)
    }
}

async fn poll_response<F, Fut>(request_id: String, mut read: F) -> AppResult<WebviewFetchResponse>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<FetchReply>>,
{
    loop {
        match read().await?.checked(&request_id)? {
            FetchState::Pending => continue,
            FetchState::Done { status, body } if (100..=599).contains(&status) => {
                return Ok(WebviewFetchResponse {
                    request_id,
                    status,
                    body,
                });
            }
            FetchState::Redirect => {
                return Err(session_error(
                    "Udemy redirected the API request. Sign in again.",
                ))
            }
            FetchState::Failed => return Err(transport("Browser API request failed.")),
            FetchState::Done { .. } => return Err(transport("Invalid browser HTTP status.")),
        }
    }
}

struct FetchSlot<'a> {
    window: &'a WebviewWindow,
    document: Url,
    origin: String,
    key: String,
    finished: bool,
}

impl FetchSlot<'_> {
    fn check_document(&self) -> AppResult<()> {
        if self.window.url().ok().as_ref() != Some(&self.document) {
            return Err(transport("Browser navigated during the request."));
        }
        Ok(())
    }
}

impl Drop for FetchSlot<'_> {
    fn drop(&mut self) {
        if !self.finished
            && self
                .window
                .url()
                .is_ok_and(|url| same_origin(&url, &self.document))
        {
            let Self { origin, key, .. } = self;
            let _ = self.window.eval(format!(
                r#"(() => {{
              if (location.origin !== {origin}) return;
              globalThis[{key}]?.controller.abort();
              delete globalThis[{key}];
            }})()"#
            ));
        }
    }
}

pub(crate) async fn fetch(
    window: &WebviewWindow,
    url: &Url,
    cancel: &CancellationToken,
) -> AppResult<WebviewFetchResponse> {
    let deadline = Instant::now() + Duration::from_secs(30);
    bounded(cancel, deadline, async {
        let document = window.url().map_err(|_| transport("Browser document is unavailable."))?;
        if !same_origin(url, &document) || url.fragment().is_some() {
            return Err(transport("Browser document does not match the request origin."));
        }
        let request_id = Uuid::new_v4().to_string();
        let mut slot = FetchSlot {
            window, document,
            origin: serde_json::to_string(&url.origin().ascii_serialization())?,
            key: serde_json::to_string(&format!("__lectra_request_{request_id}"))?,
            finished: false,
        };
        let FetchSlot { origin, key, .. } = &slot;
        let id = serde_json::to_string(&request_id)?;
        let target = serde_json::to_string(url.as_str())?;
        let ack: FetchReply = evaluate(window, format!(r#"(() => {{
          if (location.origin !== {origin} || Object.hasOwn(globalThis, {key})) return null;
          const request_id = {id};
          const controller = new AbortController();
          const slot = {{controller, result: {{request_id, state:'pending'}}}};
          Object.defineProperty(globalThis, {key}, {{value:slot, configurable:true}});
          fetch({target}, {{method:'GET', mode:'same-origin', credentials:'include', cache:'no-store',
            redirect:'manual', headers:{{'Accept':'application/json, text/plain, */*',
            'X-Requested-With':'XMLHttpRequest'}}, signal:controller.signal}})
            .then(async response => {{
              slot.result = response.type === 'opaqueredirect'
                ? {{request_id, state:'redirect'}}
                : {{request_id, state:'done', status:response.status, body:await response.text()}};
            }})
            .catch(() => {{ slot.result = {{request_id, state:'failed'}}; }});
          return slot.result;
        }})()"#)).await?;
        slot.check_document()?;
        if !matches!(ack.checked(&request_id)?, FetchState::Pending) {
            return Err(transport("Browser did not acknowledge the request."));
        }
        let poll = format!(r#"(() => {{
          if (location.origin !== {origin}) return null;
          const result = globalThis[{key}]?.result;
          if (!result || result.request_id !== {id}) return null;
          if (result.state !== 'pending') delete globalThis[{key}];
          return result;
        }})()"#);
        let active_slot = &slot;
        let response = poll_response(request_id, || {
            let script = poll.clone();
            async move {
                sleep(POLL).await;
                active_slot.check_document()?;
                let reply = evaluate(window, script).await?;
                active_slot.check_document()?;
                Ok(reply)
            }
        }).await?;
        slot.finished = true;
        Ok(response)
    }).await
}

#[derive(Clone, Default)]
pub(crate) struct Navigation {
    pub generation: u64,
    pub url: Option<Url>,
    pub finished: bool,
}

impl Navigation {
    pub(crate) fn record(&mut self, url: &Url, event: PageLoadEvent) {
        let finished = event == PageLoadEvent::Finished;
        if !finished || self.url.as_ref() != Some(url) {
            self.generation += 1;
        }
        self.url = Some(url.clone());
        self.finished = finished;
    }
}

pub(crate) fn observe<'a>(
    builder: WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
) -> (
    WebviewWindowBuilder<'a, tauri::Wry, AppHandle>,
    watch::Receiver<Navigation>,
) {
    let (tx, rx) = watch::channel(Navigation::default());
    let builder = builder.on_page_load(move |_, payload| {
        tx.send_modify(|nav| nav.record(payload.url(), payload.event()));
    });
    (builder, rx)
}

pub(crate) struct SessionWindow {
    pub window: WebviewWindow,
    pub cancel: CancellationToken,
    pub blocked: CancellationToken,
    profile: Uuid,
    destroyed: bool,
}

impl SessionWindow {
    pub(crate) fn new(window: WebviewWindow, cancel: CancellationToken, profile: Uuid) -> Self {
        let token = cancel.clone();
        window.on_window_event(move |event| {
            if matches!(
                event,
                WindowEvent::CloseRequested { .. } | WindowEvent::Destroyed
            ) {
                token.cancel();
            }
        });
        Self {
            window,
            cancel,
            blocked: CancellationToken::new(),
            profile,
            destroyed: false,
        }
    }

    pub(crate) async fn finish<T>(mut self, result: AppResult<T>) -> AppResult<T> {
        let cleanup = destroy_and_wait(&self.window).await;
        if cleanup.is_ok() {
            self.destroyed = true;
            remove_profile(self.window.app_handle(), self.profile).await;
        } else {
            tracing::warn!("could not tear down temporary browser window");
        }
        result.and_then(|value| cleanup.map(|()| value))
    }
}

impl Drop for SessionWindow {
    fn drop(&mut self) {
        if !self.destroyed
            && self
                .window
                .app_handle()
                .get_webview_window(self.window.label())
                .is_some()
            && self.window.destroy().is_err()
        {
            tracing::warn!("could not destroy temporary browser window on exit");
        }
    }
}

pub(crate) async fn remove_profile(app: &AppHandle, profile: Uuid) {
    if !matches!(
        timeout(TEARDOWN, app.remove_profile(*profile.as_bytes())).await,
        Ok(Ok(()))
    ) {
        tracing::warn!("could not remove temporary browser profile");
    }
}

async fn destroy_and_wait(window: &WebviewWindow) -> AppResult<()> {
    let app = window.app_handle();
    let label = window.label();
    if app.get_webview_window(label).is_none() {
        return Ok(());
    }
    if window.destroy().is_err() && app.get_webview_window(label).is_some() {
        return Err(AppError::Windowing(
            "Could not destroy the browser window.".into(),
        ));
    }
    timeout(TEARDOWN, async {
        while app.get_webview_window(label).is_some() {
            sleep(POLL).await;
        }
    })
    .await
    .map_err(|_| AppError::Windowing("Browser window did not deregister.".into()))
}

pub(crate) async fn clean_stale(app: &AppHandle) -> AppResult<()> {
    for (label, window) in app.webview_windows() {
        if let Some(id) = label
            .strip_prefix(LOGIN_PREFIX)
            .or_else(|| label.strip_prefix(SYNC_PREFIX))
        {
            destroy_and_wait(&window).await?;
            if let Ok(profile) = Uuid::parse_str(id) {
                remove_profile(app, profile).await;
            }
        }
    }
    Ok(())
}

pub(crate) fn temporary_builder<'a>(
    app: &'a AppHandle,
    label: &str,
    profile: Uuid,
) -> AppResult<WebviewWindowBuilder<'a, tauri::Wry, AppHandle>> {
    let blank = Url::parse("about:blank")
        .map_err(|_| AppError::Windowing("Invalid blank browser URL.".into()))?;
    Ok(
        WebviewWindowBuilder::new(app, label, WebviewUrl::External(blank))
            .profile_identifier(*profile.as_bytes())
            .incognito(true)
            .visible(true)
            .background_color(tauri::window::Color(32, 32, 32, 255)),
    )
}

pub(crate) fn is_session_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("access_token") || name.eq_ignore_ascii_case("dj_session_id")
}

pub(crate) fn applicable_cookies(cookies: &[CookieRecord], host: &str) -> Vec<CookieRecord> {
    let mut result: Vec<CookieRecord> = Vec::new();
    for record in cookies {
        let domain = record.domain.trim();
        let domain = domain.strip_prefix('.').unwrap_or(domain);
        let exact = domain.eq_ignore_ascii_case(host);
        if !(exact || domain.eq_ignore_ascii_case("udemy.com"))
            || !record.secure
            || record.value.trim().is_empty()
            || !(is_session_name(&record.name)
                || ["client_id", "cf_clearance", "csrftoken"]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&record.name)))
        {
            continue;
        }
        let path = record
            .path
            .as_deref()
            .filter(|p| p.starts_with('/'))
            .unwrap_or("/");
        let mut record = record.clone();
        record.path = Some(path.to_owned());
        if let Some(existing) = result
            .iter_mut()
            .find(|c| c.name == record.name && c.path == record.path)
        {
            let domain = existing.domain.trim();
            if exact
                && !domain
                    .strip_prefix('.')
                    .unwrap_or(domain)
                    .eq_ignore_ascii_case(host)
            {
                *existing = record;
            }
        } else {
            result.push(record);
        }
    }
    result.sort_unstable_by(|a, b| (&a.name, &a.path).cmp(&(&b.name, &b.path)));
    result
}

pub(crate) fn seed_cookies(
    host: &str,
    cookies: &[CookieRecord],
    mut set: impl FnMut(Cookie<'static>) -> tauri::Result<()>,
) -> AppResult<()> {
    let cookies = applicable_cookies(cookies, host);
    if !cookies.iter().any(|cookie| is_session_name(&cookie.name)) {
        return Err(session_error("Missing session cookies. Sign in again."));
    }
    for record in cookies {
        let cookie = Cookie::build((record.name, record.value))
            .domain(host.to_owned())
            .path(record.path.unwrap_or_else(|| "/".into()))
            .secure(record.secure)
            .http_only(record.http_only)
            .build();
        set(cookie)
            .map_err(|_| AppError::Windowing("Could not restore browser cookies.".into()))?;
    }
    Ok(())
}

pub(crate) async fn read_cookies(
    window: &WebviewWindow,
    url: &Url,
) -> AppResult<Vec<CookieRecord>> {
    let window = window.clone();
    let url = url.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let host = url.host_str().unwrap_or_default();
        let raw = window
            .cookies_for_url(url.clone())
            .map_err(|_| AppError::Windowing("Could not read browser cookies.".into()))?;
        let records: Vec<_> = raw
            .into_iter()
            .map(|cookie| CookieRecord {
                name: cookie.name().into(),
                value: cookie.value().into(),
                domain: cookie.domain().unwrap_or(host).into(),
                path: cookie.path().map(str::to_owned),
                secure: cookie.secure().unwrap_or(false),
                http_only: cookie.http_only().unwrap_or(false),
            })
            .collect();
        Ok(applicable_cookies(&records, host))
    })
    .await
    .map_err(|_| AppError::Windowing("Browser cookie read was interrupted.".into()))?
}

pub(crate) async fn open_sync(
    app: &AppHandle,
    portal: Url,
    probe: Url,
    cookies: &[CookieRecord],
    cancel: CancellationToken,
) -> AppResult<SessionWindow> {
    let profile = Uuid::new_v4();
    let label = format!("{SYNC_PREFIX}{profile}");
    let blocked = CancellationToken::new();
    let blocked_by_navigation = blocked.clone();
    let expected = portal.clone();
    let ready = Arc::new(AtomicBool::new(false));
    let ready_at_navigation = Arc::clone(&ready);
    let portal_started = AtomicBool::new(false);
    let builder = temporary_builder(app, &label, profile)?
        .title("Lectra Sync")
        .focused(false)
        .decorations(false)
        .skip_taskbar(true)
        .shadow(false)
        .always_on_bottom(true)
        .inner_size(1.0, 1.0)
        .on_navigation(move |url| {
            let allowed = !ready_at_navigation.load(Ordering::Acquire)
                && if same_origin(url, &expected) {
                    portal_started.store(true, Ordering::Release);
                    true
                } else {
                    url.as_str() == "about:blank" && !portal_started.load(Ordering::Acquire)
                };
            if !allowed {
                blocked_by_navigation.cancel();
            }
            allowed
        });
    let builder = if let Some(main) = app.get_webview_window("main") {
        match (main.outer_position(), main.scale_factor()) {
            (Ok(pos), Ok(scale)) => {
                builder.position(f64::from(pos.x) / scale, f64::from(pos.y) / scale)
            }
            _ => builder,
        }
    } else {
        builder
    };
    let (builder, mut nav) = observe(builder);
    let window = match builder.build() {
        Ok(window) => window,
        Err(_) => {
            remove_profile(app, profile).await;
            return Err(AppError::Windowing(
                "Could not create the sync window.".into(),
            ));
        }
    };
    let mut session = SessionWindow::new(window, cancel, profile);
    session.blocked = blocked.clone();
    let window = &session.window;
    let result = bounded(&session.cancel, Instant::now() + Duration::from_secs(20), async {
        let host = portal.host_str().ok_or_else(|| transport("Missing portal host."))?;
        seed_cookies(host, cookies, |cookie| window.set_cookie(cookie))?;
        if !read_cookies(window, &probe).await?.iter().any(|cookie| is_session_name(&cookie.name)) {
            return Err(session_error("Could not restore the Udemy session. Sign in again."));
        }
        window.navigate(portal.clone()).map_err(|_| AppError::Windowing("Could not open the sync portal.".into()))?;
        tokio::select! {
            biased;
            _ = blocked.cancelled() => Err(session_error("Udemy redirected the sync session. Sign in again.")),
            result = async {
                loop {
                    let observed = nav.borrow_and_update().clone();
                    if observed.finished && observed.url.as_ref().is_some_and(|url| same_origin(url, &portal))
                        && window.url().is_ok_and(|url| observed.url.as_ref() == Some(&url))
                    {
                        let origin = serde_json::to_string(&portal.origin().ascii_serialization())?;
                        let document_ready: bool = evaluate(window, format!("location.origin === {origin} && document.readyState === 'complete'")).await?;
                        if document_ready && nav.borrow().generation == observed.generation
                            && window.url().ok() == observed.url
                        {
                            ready.store(true, Ordering::Release);
                            return window.hide().map_err(|_| AppError::Windowing("Could not hide the sync window.".into()));
                        }
                    }
                    tokio::select! {
                        _ = sleep(POLL) => {},
                        changed = nav.changed() => changed.map_err(|_| transport("Sync document was lost."))?,
                    }
                }
            } => result,
        }
    }).await;
    match result {
        Ok(()) => Ok(session),
        Err(err) => session.finish(Err(err)).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn polling_consumes_only_one_result_and_stops_on_document_loss_or_rejection() {
        let mut replies = [
            Ok(FetchState::Pending),
            Ok(FetchState::Done {
                status: 200,
                body: "{}".into(),
            }),
            Err(transport("read too far")),
        ]
        .into_iter();
        let response = poll_response("request".into(), || {
            std::future::ready(replies.next().unwrap().map(|state| FetchReply {
                request_id: "request".into(),
                state,
            }))
        })
        .await
        .unwrap();
        assert_eq!(response.body, "{}");
        assert!(replies.next().is_some());

        for (reply, expected) in [
            (
                Err(transport("Browser navigated during the request.")),
                "SYNC",
            ),
            (Ok(FetchState::Failed), "SYNC"),
            (Ok(FetchState::Redirect), "SESSION_OR_CLOUDFLARE_CHALLENGE"),
        ] {
            let mut reply = Some(reply);
            let err = poll_response("request".into(), || {
                std::future::ready(reply.take().unwrap().map(|state| FetchReply {
                    request_id: "request".into(),
                    state,
                }))
            })
            .await
            .unwrap_err();
            assert_eq!(err.code(), expected);
        }
    }

    #[test]
    fn fetch_reply_is_bound_to_request_and_requires_complete_payload() {
        let pending: FetchReply =
            serde_json::from_str(r#"{"request_id":"a","state":"pending"}"#).unwrap();
        assert!(matches!(pending.checked("a").unwrap(), FetchState::Pending));
        let done = r#"{"request_id":"a","state":"done","status":200,"body":"{}"}"#;
        let reply: FetchReply = serde_json::from_str(done).unwrap();
        assert!(reply.checked("b").is_err());
        let reply: FetchReply = serde_json::from_str(done).unwrap();
        assert!(
            matches!(reply.checked("a").unwrap(), FetchState::Done { status: 200, body } if body == "{}")
        );
        assert!(serde_json::from_str::<FetchReply>("null").is_err());
        assert!(
            serde_json::from_str::<FetchReply>(r#"{"request_id":"a","state":"done"}"#).is_err()
        );
    }

    #[tokio::test]
    async fn deadline_and_cancellation_do_not_wait_for_late_callbacks() {
        let cancel = CancellationToken::new();
        let (tx, rx) = oneshot::channel::<()>();
        let expired = bounded(&cancel, Instant::now() - Duration::from_secs(1), async {
            rx.await.map_err(|_| transport("late callback"))
        })
        .await;
        assert!(matches!(expired, Err(AppError::Sync(_))));
        assert!(tx.send(()).is_err());
        cancel.cancel();
        assert!(matches!(
            bounded(&cancel, Instant::now() + Duration::from_secs(1), async {
                Ok(())
            })
            .await,
            Err(AppError::Cancelled)
        ));
    }
}
