use super::PlayerAction;

pub const ENGINE_A_INIT_SCRIPT: &str = r#"(() => {
  if (window.top !== window || location.protocol !== 'https:' || location.port ||
      !/^[a-z0-9-]+\.udemy\.com$/i.test(location.hostname) ||
      !/^(?:\/[a-z]{2}(?:-[a-z]{2})?)?\/course\/(?:draft\/\d+|[^/]+)\/learn(?:\/|$)/i.test(location.pathname)) {
    return;
  }
  if (window.__lectraScrubberInstalled) {
    return;
  }
  window.__lectraScrubberInstalled = true;

  const STYLE_ID = 'lectra-dom-scrubber';
  const SCRUBBER_CSS = `
    header,
    .ud-header,
    [data-purpose="header"],
    [data-purpose="smart-bar"],
    .promo-banner,
    [data-purpose="upsell-modal"],
    [data-purpose="ai-assistant"],
    [data-purpose="ai-assistant-drawer"],
    [data-purpose="course-taking-header"],
    [data-purpose="sidebar-container"],
    footer,
    .ud-footer,
    [data-purpose="footer"],
    [data-purpose="course-taking-footer"],
    [data-purpose="footer-banner"] {
      display: none !important;
      visibility: hidden !important;
      pointer-events: none !important;
    }

    html,
    body {
      margin: 0 !important;
      padding: 0 !important;
      background: #0b0d10 !important;
      overflow-x: hidden !important;
    }

    main,
    [data-purpose="course-taking-content"],
    [data-purpose="curriculum-item-viewer-content"] {
      margin: 0 !important;
      padding: 0 !important;
      width: 100% !important;
      max-width: 100% !important;
    }
  `;

  const injectScrubberStyle = () => {
    if (document.getElementById(STYLE_ID)) {
      return;
    }
    const root = document.head || document.documentElement;
    if (!root) {
      return;
    }
    const style = document.createElement('style');
    style.id = STYLE_ID;
    style.textContent = SCRUBBER_CSS;
    root.appendChild(style);
  };

  let overlaysCleared = false;
  const OVERLAY_SELECTORS =
    '.shaka-controls-container, [data-purpose="video-controls-gradient"], .control-bar-dropdown';

  const clearStuckOverlays = () => {
    for (const active of document.querySelectorAll('.vjs-user-active')) {
      active.classList.remove('vjs-user-active');
      active.classList.add('vjs-user-inactive');
    }
    for (const overlay of document.querySelectorAll(OVERLAY_SELECTORS)) {
      overlay.classList.remove('vjs-user-active', 'open', 'is-open', 'active');
      overlay.removeAttribute('shown');
      overlay.style.opacity = '0';
      overlay.style.pointerEvents = 'none';
      overlay.dataset.lectraOverlayHidden = '1';
    }
    overlaysCleared = true;
  };

  const restoreOverlays = () => {
    if (!overlaysCleared) {
      return;
    }
    for (const overlay of document.querySelectorAll('[data-lectra-overlay-hidden="1"]')) {
      overlay.style.opacity = '';
      overlay.style.pointerEvents = '';
      delete overlay.dataset.lectraOverlayHidden;
    }
    overlaysCleared = false;
  };

  const isVisibleMedia = (media) => {
    if (!media.isConnected) {
      return false;
    }
    const rect = media.getBoundingClientRect();
    return rect.width > 0 && rect.height > 0;
  };

  const teardownMediaElement = (media) => {
    try {
      media.muted = true;
      media.volume = 0;
      media.pause();
      for (const source of media.querySelectorAll('source')) {
        source.removeAttribute('src');
        source.remove();
      }
      media.removeAttribute('src');
      if (media.srcObject) {
        media.srcObject = null;
      }
      media.load();
    } catch (_) {
      // Ignore detached or EME-locked media element teardown errors.
    }
  };

  const teardownStaleMedia = (keepLatest) => {
    const mediaList = Array.from(document.querySelectorAll('video, audio'));
    if (mediaList.length === 0) {
      return 0;
    }
    let keeper = null;
    if (keepLatest) {
      for (let i = mediaList.length - 1; i >= 0; i -= 1) {
        if (isVisibleMedia(mediaList[i])) {
          keeper = mediaList[i];
          break;
        }
      }
      if (!keeper) {
        keeper = mediaList[mediaList.length - 1];
      }
    }
    let tornDown = 0;
    for (const media of mediaList) {
      if (media === keeper) {
        continue;
      }
      teardownMediaElement(media);
      tornDown += 1;
    }
    return tornDown;
  };

  window.__lectraTeardownAllMedia = () => teardownStaleMedia(false);

  let lastPathname = window.location.pathname;
  const handleNavigationChange = () => {
    injectScrubberStyle();
    const currentPathname = window.location.pathname;
    if (currentPathname !== lastPathname) {
      lastPathname = currentPathname;
      teardownStaleMedia(false);
      clearStuckOverlays();
    } else {
      teardownStaleMedia(true);
    }
  };

  const wrapHistoryMethod = (methodName) => {
    const original = history[methodName];
    if (typeof original !== 'function') {
      return;
    }
    history[methodName] = function (...args) {
      const result = original.apply(this, args);
      handleNavigationChange();
      return result;
    };
  };

  wrapHistoryMethod('pushState');
  wrapHistoryMethod('replaceState');
  window.addEventListener('popstate', handleNavigationChange);
  window.addEventListener('hashchange', handleNavigationChange);

  const attachPointerListeners = () => {
    const target = document.documentElement || document;
    target.addEventListener('mouseleave', clearStuckOverlays);
    target.addEventListener('pointerleave', clearStuckOverlays);
    target.addEventListener('mouseenter', restoreOverlays);
    target.addEventListener('pointerenter', restoreOverlays);
    target.addEventListener('pointermove', restoreOverlays, { passive: true });
  };

  let mutationTimer = null;
  const scheduleMutationSweep = () => {
    if (mutationTimer !== null) {
      return;
    }
    mutationTimer = window.setTimeout(() => {
      mutationTimer = null;
      injectScrubberStyle();
      const currentPathname = window.location.pathname;
      if (currentPathname !== lastPathname) {
        lastPathname = currentPathname;
        teardownStaleMedia(false);
      } else if (document.querySelectorAll('video, audio').length > 1) {
        teardownStaleMedia(true);
      }
    }, 200);
  };

  const startObserver = () => {
    injectScrubberStyle();
    attachPointerListeners();
    const target = document.documentElement || document.body;
    if (!target) {
      return;
    }
    const observer = new MutationObserver(scheduleMutationSweep);
    observer.observe(target, { childList: true, subtree: true });
  };

  injectScrubberStyle();
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', startObserver, { once: true });
  } else {
    startObserver();
  }
})();
"#;

pub const ENGINE_A_TEARDOWN_SNIPPET: &str = r#"(() => {
  if (window.__lectraTeardownAllMedia?.() !== undefined) {
    return;
  }
  for (const media of document.querySelectorAll('video, audio')) {
    try {
      media.muted = true;
      media.volume = 0;
      media.pause();
      for (const source of media.querySelectorAll('source')) {
        source.removeAttribute('src');
        source.remove();
      }
      media.removeAttribute('src');
      if (media.srcObject) {
        media.srcObject = null;
      }
      media.load();
    } catch (_) {
      // Ignore detached or EME-locked media element teardown errors.
    }
  }
})();
"#;

const ENGINE_A_ACTIVE_VIDEO_PRELUDE: &str = r#"const videos = Array.from(document.querySelectorAll('video'));
  if (videos.length === 0) {
    return;
  }
  let video = null;
  for (let i = videos.length - 1; i >= 0; i -= 1) {
    const candidate = videos[i];
    if (!candidate.isConnected) {
      continue;
    }
    const rect = candidate.getBoundingClientRect();
    if (rect.width > 0 && rect.height > 0) {
      video = candidate;
      break;
    }
  }
  if (!video) {
    video = videos[videos.length - 1];
  }"#;

pub fn build_engine_a_control_script(action: &PlayerAction) -> Option<String> {
    let command = match *action {
        PlayerAction::Play => "void video.play?.()?.catch?.(() => {});".to_string(),
        PlayerAction::Pause => "video.pause();".to_string(),
        PlayerAction::TogglePlay => {
            "if (video.paused) { void video.play?.()?.catch?.(() => {}); } else { video.pause(); }"
                .to_string()
        }
        PlayerAction::Seek { position_sec } => format!(
            "const limit = Number.isFinite(video.duration) ? video.duration : Infinity; video.currentTime = Math.min(Math.max(0, {position_sec}), limit);"
        ),
        PlayerAction::SeekRelative { delta_sec } => format!(
            "const limit = Number.isFinite(video.duration) ? video.duration : Infinity; video.currentTime = Math.min(Math.max(0, (video.currentTime || 0) + ({delta_sec})), limit);"
        ),
        PlayerAction::SetRate { rate } => format!("video.playbackRate = {rate};"),
        PlayerAction::SetVolume { volume } => format!("video.volume = {volume};"),
        PlayerAction::ToggleMute => "video.muted = !video.muted;".to_string(),
        PlayerAction::SetLoop { .. } => return None,
    };

    Some(format!(
        "(() => {{\n  {ENGINE_A_ACTIVE_VIDEO_PRELUDE}\n  try {{\n    {command}\n  }} catch (_) {{}}\n}})();"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_balanced_js_delimiters(source: &str) -> bool {
        let mut stack = Vec::new();
        let mut quote: Option<char> = None;
        let mut escaped = false;

        for ch in source.chars() {
            if let Some(active_quote) = quote {
                if escaped {
                    escaped = false;
                } else if ch == '\\' {
                    escaped = true;
                } else if ch == active_quote {
                    quote = None;
                }
                continue;
            }

            if matches!(ch, '\'' | '"' | '`') {
                quote = Some(ch);
            } else if let Some(closer) = match ch {
                '(' => Some(')'),
                '{' => Some('}'),
                '[' => Some(']'),
                _ => None,
            } {
                stack.push(closer);
            } else if matches!(ch, ')' | '}' | ']') && stack.pop() != Some(ch) {
                return false;
            }
        }

        quote.is_none() && stack.is_empty()
    }

    #[test]
    fn init_script_is_idempotent_iife_with_balanced_delimiters() {
        let trimmed = ENGINE_A_INIT_SCRIPT.trim();
        assert!(trimmed.starts_with("(() => {"));
        assert!(trimmed.ends_with("})();"));
        assert!(ENGINE_A_INIT_SCRIPT.contains("window.__lectraScrubberInstalled"));
        assert!(has_balanced_js_delimiters(ENGINE_A_INIT_SCRIPT));
    }

    #[test]
    fn init_script_scrubs_udemy_chrome_and_ai_sidebar_selectors() {
        let required_selectors = [
            "lectra-dom-scrubber",
            "header",
            ".ud-header",
            r#"[data-purpose="header"]"#,
            r#"[data-purpose="smart-bar"]"#,
            ".promo-banner",
            r#"[data-purpose="upsell-modal"]"#,
            r#"[data-purpose="ai-assistant"]"#,
            r#"[data-purpose="ai-assistant-drawer"]"#,
            r#"[data-purpose="course-taking-header"]"#,
            r#"[data-purpose="sidebar-container"]"#,
            "footer",
        ];

        for selector in required_selectors {
            assert!(
                ENGINE_A_INIT_SCRIPT.contains(selector),
                "missing expected DOM scrubber selector: {selector}"
            );
        }
    }

    #[test]
    fn init_script_clears_stuck_overlays_on_pointer_exit() {
        for token in [
            "mouseleave",
            "pointerleave",
            ".vjs-user-active",
            ".shaka-controls-container",
            r#"[data-purpose="video-controls-gradient"]"#,
            ".control-bar-dropdown",
        ] {
            assert!(
                ENGINE_A_INIT_SCRIPT.contains(token),
                "missing expected overlay cleanup token: {token}"
            );
        }
    }

    #[test]
    fn init_script_hooks_spa_navigation_and_tears_down_stale_media() {
        for token in [
            "pushState",
            "replaceState",
            "popstate",
            "hashchange",
            "MutationObserver",
            "teardownStaleMedia",
            "video, audio",
            ".pause()",
            ".muted = true",
            "removeAttribute('src')",
            ".load()",
            "window.__lectraTeardownAllMedia",
        ] {
            assert!(
                ENGINE_A_INIT_SCRIPT.contains(token),
                "missing expected media teardown token: {token}"
            );
        }
    }

    #[test]
    fn teardown_snippet_uses_global_hook_with_inline_media_fallback() {
        let trimmed = ENGINE_A_TEARDOWN_SNIPPET.trim();
        assert!(trimmed.starts_with("(() => {"));
        assert!(trimmed.ends_with("})();"));
        assert!(has_balanced_js_delimiters(ENGINE_A_TEARDOWN_SNIPPET));

        for token in [
            "window.__lectraTeardownAllMedia?.()",
            "document.querySelectorAll('video, audio')",
            ".pause()",
            ".muted = true",
            "removeAttribute('src')",
            ".load()",
        ] {
            assert!(
                ENGINE_A_TEARDOWN_SNIPPET.contains(token),
                "missing expected teardown snippet token: {token}"
            );
        }
    }

    #[test]
    fn scripts_contain_zero_forbidden_tokens() {
        let forbidden = [
            "console.log",
            "debugger",
            "eval(",
            "TODO",
            "FIXME",
            "http://",
        ];

        for script in [ENGINE_A_INIT_SCRIPT, ENGINE_A_TEARDOWN_SNIPPET] {
            for token in forbidden {
                assert!(
                    !script.contains(token),
                    "script must not contain forbidden token: {token}"
                );
            }
        }
    }

    #[test]
    fn control_scripts_cover_all_video_actions_with_balanced_delimiters() {
        let actions = [
            (PlayerAction::Play, "video.play"),
            (PlayerAction::Pause, "video.pause()"),
            (PlayerAction::TogglePlay, "video.paused"),
            (
                PlayerAction::Seek { position_sec: 42.5 },
                "video.currentTime",
            ),
            (
                PlayerAction::SeekRelative { delta_sec: -5.0 },
                "video.currentTime",
            ),
            (
                PlayerAction::SetRate { rate: 1.75 },
                "video.playbackRate = 1.75",
            ),
            (
                PlayerAction::SetVolume { volume: 0.6 },
                "video.volume = 0.6",
            ),
            (PlayerAction::ToggleMute, "video.muted = !video.muted"),
        ];

        for (action, expected_token) in actions {
            let script = build_engine_a_control_script(&action).unwrap();
            let trimmed = script.trim();
            assert!(trimmed.starts_with("(() => {"));
            assert!(trimmed.ends_with("})();"));
            assert!(has_balanced_js_delimiters(&script));
            assert!(script.contains(expected_token));
            assert!(!script.contains("eval("));
            assert!(!script.contains("console.log"));
        }

        assert!(build_engine_a_control_script(&PlayerAction::SetLoop {
            start_sec: Some(10.0),
            end_sec: Some(20.0),
        })
        .is_none());
    }
}
