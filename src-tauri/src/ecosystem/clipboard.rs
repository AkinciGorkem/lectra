use std::time::Duration;

use tauri::{Emitter, Manager};
use tokio::time::MissedTickBehavior;

use crate::ecosystem::server::{self, ParsedHandoffUrl};
use crate::state::{AppState, Subsystem};

pub const CLIPBOARD_COURSE_URL_EVENT: &str = "lectra://clipboard-course-url";
const CLIPBOARD_POLL_INTERVAL: Duration = Duration::from_millis(1000);

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ClipboardUrlDetector {
    last_seen: Option<String>,
}

impl ClipboardUrlDetector {
    #[must_use]
    pub fn new() -> Self {
        Self { last_seen: None }
    }

    pub fn detect_new_course_url(&mut self, clipboard_text: &str) -> Option<ParsedHandoffUrl> {
        let trimmed = clipboard_text.trim();
        if trimmed.is_empty() {
            self.last_seen = None;
            return None;
        }

        if self.last_seen.as_deref() == Some(trimmed) {
            return None;
        }
        self.last_seen = Some(trimmed.to_string());

        let parsed = server::parse_udemy_course_url(trimmed).ok()?;
        parsed.course_slug.as_ref()?;
        Some(parsed)
    }
}

fn read_clipboard_text() -> Option<String> {
    let mut clipboard = arboard::Clipboard::new().ok()?;
    clipboard.get_text().ok()
}

pub fn spawn_clipboard_watcher(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        tracing::warn!("AppState unavailable during setup; clipboard URL watcher not started");
        return;
    };

    let cancel = state.tokens.subsystem_child(Subsystem::Clipboard);
    let app_handle = app.clone();

    tauri::async_runtime::spawn(async move {
        let mut detector = ClipboardUrlDetector::new();
        let mut ticker = tokio::time::interval(CLIPBOARD_POLL_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    tracing::info!("clipboard URL watcher stopped cleanly");
                    break;
                }
                _ = ticker.tick() => {
                    let text = match tokio::task::spawn_blocking(read_clipboard_text).await {
                        Ok(text) => text,
                        Err(err) => {
                            tracing::debug!(error = %err, "clipboard poll task join failed");
                            continue;
                        }
                    };

                    if let Some(text) = text {
                        if let Some(parsed) = detector.detect_new_course_url(&text) {
                            if let Err(err) =
                                app_handle.emit_to("main", CLIPBOARD_COURSE_URL_EVENT, &parsed)
                            {
                                tracing::warn!(
                                    error = %err,
                                    "failed to emit clipboard course URL event to main window"
                                );
                            }
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detector_deduplicates_identical_course_urls_and_retriggers_after_change() {
        let mut detector = ClipboardUrlDetector::new();

        let first = detector
            .detect_new_course_url(
                "  https://www.udemy.com/course/rust-systems/learn/lecture/9001#overview  ",
            )
            .unwrap();
        assert_eq!(first.host, "www.udemy.com");
        assert_eq!(first.course_slug.as_deref(), Some("rust-systems"));
        assert_eq!(first.lecture_id, Some(9001));

        assert_eq!(
            detector.detect_new_course_url(
                "https://www.udemy.com/course/rust-systems/learn/lecture/9001#overview"
            ),
            None
        );

        assert_eq!(detector.detect_new_course_url("some unrelated text"), None);

        let retriggered = detector
            .detect_new_course_url(
                "https://www.udemy.com/course/rust-systems/learn/lecture/9001#overview",
            )
            .unwrap();
        assert_eq!(retriggered.course_slug.as_deref(), Some("rust-systems"));
    }

    #[test]
    fn detector_rejects_homepage_tracking_subdomains_and_non_udemy_urls() {
        let mut detector = ClipboardUrlDetector::new();

        for rejected in [
            "",
            "   ",
            "https://www.udemy.com/",
            "https://udemy.com/home/my-courses/learning/",
            "https://trk.udemy.com/course/rust-systems/",
            "https://analytics.udemy.com/course/rust-systems/",
            "http://www.udemy.com/course/rust-systems/",
            "https://example.com/course/rust-systems/",
        ] {
            assert_eq!(
                detector.detect_new_course_url(rejected),
                None,
                "expected '{rejected}' to be ignored"
            );
        }

        let business = detector
            .detect_new_course_url("https://acme.udemy.com/course/distributed-rust/")
            .unwrap();
        assert_eq!(business.host, "acme.udemy.com");
        assert_eq!(business.course_slug.as_deref(), Some("distributed-rust"));
        assert_eq!(business.lecture_id, None);
    }
}
