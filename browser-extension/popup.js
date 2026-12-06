(() => {
  const BLOCKED_UDEMY_SUBDOMAINS = new Set(["trk", "analytics", "events", "pixel"]);
  const DNS_LABEL_PATTERN = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
  const EMPTY_PAGE_CONTEXT = Object.freeze({
    url: null,
    title: null,
    courseSlug: null,
    lectureId: null,
    isCoursePage: false,
  });

  const elements = {
    endpointMeta: document.getElementById("endpoint-meta"),
    connectionPill: document.getElementById("connection-pill"),
    connectionLabel: document.getElementById("connection-label"),
    lectureBadge: document.getElementById("lecture-badge"),
    courseTitle: document.getElementById("course-title"),
    courseMeta: document.getElementById("course-meta"),
    handoffBtn: document.getElementById("handoff-btn"),
    handoffFeedback: document.getElementById("handoff-feedback"),
    pairingSection: document.getElementById("pairing-section"),
    tokenState: document.getElementById("token-state"),
    pairingForm: document.getElementById("pairing-form"),
    tokenInput: document.getElementById("token-input"),
    saveTokenBtn: document.getElementById("save-token-btn"),
    testTokenBtn: document.getElementById("test-token-btn"),
    clearTokenBtn: document.getElementById("clear-token-btn"),
    pairingFeedback: document.getElementById("pairing-feedback"),
  };

  let pairingState = {
    hasToken: false,
    connected: false,
    statusCode: null,
    version: null,
  };

  let pageContext = { ...EMPTY_PAGE_CONTEXT };

  let isBusy = false;

  function setFeedback(el, message, tone) {
    if (!message) {
      el.hidden = true;
      el.textContent = "";
      el.className = "feedback";
      return;
    }
    el.hidden = false;
    el.textContent = message;
    el.className = `feedback feedback-${tone}`;
  }

  function parseCourseUrlFallback(rawUrl, rawTitle) {
    if (typeof rawUrl !== "string") {
      return { ...EMPTY_PAGE_CONTEXT };
    }

    let parsed;
    try {
      parsed = new URL(rawUrl);
    } catch {
      return { ...EMPTY_PAGE_CONTEXT };
    }

    if (parsed.protocol !== "https:" || parsed.username || parsed.password) {
      return { ...EMPTY_PAGE_CONTEXT };
    }

    const host = parsed.hostname.toLowerCase();
    if (host !== "udemy.com") {
      if (!host.endsWith(".udemy.com")) {
        return { ...EMPTY_PAGE_CONTEXT };
      }
      const subdomain = host.slice(0, -".udemy.com".length);
      if (BLOCKED_UDEMY_SUBDOMAINS.has(subdomain) || !DNS_LABEL_PATTERN.test(subdomain)) {
        return { ...EMPTY_PAGE_CONTEXT };
      }
    }

    const segments = parsed.pathname.split("/").filter(Boolean);
    const courseIdx = segments.findIndex((segment) => segment.toLowerCase() === "course");
    const courseSlug = courseIdx !== -1 && segments[courseIdx + 1] ? segments[courseIdx + 1] : null;
    if (!courseSlug) {
      return { ...EMPTY_PAGE_CONTEXT };
    }

    const lectureMatch = parsed.pathname.match(/\/learn\/lecture\/(\d+)/i);
    const parsedLectureId = lectureMatch ? Number.parseInt(lectureMatch[1], 10) : null;
    const lectureId = Number.isInteger(parsedLectureId) && parsedLectureId > 0 ? parsedLectureId : null;

    const raw = typeof rawTitle === "string" ? rawTitle.trim() : "";
    const cleaned = raw.replace(/\s*[|\-]\s*Udemy(?:\s+Business)?$/i, "").trim();

    return {
      url: parsed.toString(),
      title: cleaned || raw || courseSlug,
      courseSlug,
      lectureId,
      isCoursePage: true,
    };
  }

  function renderConnectionState() {
    const { hasToken, connected, statusCode, version } = pairingState;

    elements.tokenState.textContent = hasToken ? "Configured" : "Not configured";
    elements.clearTokenBtn.disabled = isBusy || !hasToken;
    elements.saveTokenBtn.disabled = isBusy;
    elements.testTokenBtn.disabled = isBusy;

    if (connected) {
      elements.connectionPill.className = "pill pill-paired";
      elements.connectionLabel.textContent = "Paired";
      elements.endpointMeta.textContent = version
        ? `127.0.0.1:47720 · v${version}`
        : "127.0.0.1:47720";
    } else if (statusCode === 401) {
      elements.connectionPill.className = "pill pill-unauthorized";
      elements.connectionLabel.textContent = "Unauthorized (401)";
      elements.endpointMeta.textContent = "127.0.0.1:47720";
    } else {
      elements.connectionPill.className = "pill pill-offline";
      elements.connectionLabel.textContent = "Lectra Offline";
      elements.endpointMeta.textContent = "127.0.0.1:47720";
    }

    elements.handoffBtn.disabled = isBusy || !connected || !pageContext.isCoursePage;
  }

  function renderPageContext() {
    if (!pageContext.isCoursePage) {
      elements.courseTitle.textContent = "No Udemy course detected";
      elements.courseTitle.classList.add("is-empty");
      elements.courseMeta.textContent =
        "Open a Udemy course or lecture tab to send it to your local Lectra workspace.";
      elements.lectureBadge.hidden = true;
      elements.handoffBtn.disabled = true;
      return;
    }

    elements.courseTitle.textContent = pageContext.title || pageContext.courseSlug;
    elements.courseTitle.classList.remove("is-empty");

    if (pageContext.lectureId) {
      elements.lectureBadge.textContent = `Lecture #${pageContext.lectureId}`;
      elements.lectureBadge.hidden = false;
    } else {
      elements.lectureBadge.textContent = "Course";
      elements.lectureBadge.hidden = false;
    }

    const parsed = new URL(pageContext.url);
    elements.courseMeta.textContent = `${parsed.hostname} / ${pageContext.courseSlug}`;
    elements.handoffBtn.disabled = isBusy || !pairingState.connected;
  }

  async function refreshPairingState(autoTogglePanel) {
    const state = await chrome.runtime.sendMessage({ type: "GET_PAIRING_STATE" });
    if (state) {
      pairingState = {
        hasToken: Boolean(state.hasToken),
        connected: Boolean(state.connected),
        statusCode: state.statusCode ?? null,
        version: state.version ?? null,
      };
    }

    if (autoTogglePanel) {
      elements.pairingSection.open = !pairingState.connected;
    }
    renderConnectionState();
  }

  async function detectActiveCourse() {
    const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
    const activeTab = tabs[0];
    if (!activeTab?.url) {
      pageContext = { ...EMPTY_PAGE_CONTEXT };
      renderPageContext();
      return;
    }

    const fallback = parseCourseUrlFallback(activeTab.url, activeTab.title);
    if (!fallback.isCoursePage) {
      pageContext = fallback;
      renderPageContext();
      return;
    }

    if (typeof activeTab.id === "number") {
      try {
        const response = await chrome.tabs.sendMessage(activeTab.id, {
          type: "GET_PAGE_CONTEXT",
        });
        if (response?.isCoursePage && response.url) {
          pageContext = {
            url: response.url,
            title: response.title || fallback.title,
            courseSlug: response.courseSlug || fallback.courseSlug,
            lectureId: response.lectureId ?? fallback.lectureId,
            isCoursePage: true,
          };
          renderPageContext();
          return;
        }
      } catch {
        // Content script may not be attached to tabs opened prior to extension load.
      }
    }

    pageContext = fallback;
    renderPageContext();
  }

  async function handleHandoff() {
    if (!pageContext.isCoursePage || isBusy) {
      return;
    }

    isBusy = true;
    setFeedback(elements.handoffFeedback, null);
    renderConnectionState();

    try {
      const result = await chrome.runtime.sendMessage({
        type: "HANDOFF_COURSE",
        url: pageContext.url,
        title: pageContext.title,
      });

      if (result?.ok) {
        const detail = result.response?.lecture_id
          ? `Sent lecture #${result.response.lecture_id} to Lectra.`
          : "Course sent to Lectra.";
        setFeedback(elements.handoffFeedback, detail, "success");
      } else {
        if (result?.statusCode === 401 || result?.statusCode === null) {
          pairingState = {
            ...pairingState,
            connected: false,
            statusCode: result.statusCode,
          };
          elements.pairingSection.open = true;
        }
        setFeedback(
          elements.handoffFeedback,
          result?.error || "Failed to hand off course to Lectra.",
          result?.statusCode === 401 ? "warning" : "error",
        );
      }
    } finally {
      isBusy = false;
      renderConnectionState();
    }
  }

  async function handleSaveToken(event) {
    event.preventDefault();
    if (isBusy) {
      return;
    }

    isBusy = true;
    setFeedback(elements.pairingFeedback, null);
    renderConnectionState();

    try {
      const result = await chrome.runtime.sendMessage({
        type: "SAVE_PAIRING_TOKEN",
        token: elements.tokenInput.value,
      });

      if (!result?.ok) {
        setFeedback(
          elements.pairingFeedback,
          result?.error || "Unable to save pairing token.",
          "error",
        );
        return;
      }

      elements.tokenInput.value = "";
      pairingState = {
        hasToken: Boolean(result.hasToken),
        connected: Boolean(result.connected),
        statusCode: result.statusCode ?? null,
        version: result.version ?? null,
      };

      if (pairingState.connected) {
        setFeedback(elements.pairingFeedback, "Token saved and paired with Lectra.", "success");
      } else if (pairingState.statusCode === 401) {
        setFeedback(
          elements.pairingFeedback,
          "Token saved, but Lectra returned Unauthorized (401).",
          "warning",
        );
      } else {
        setFeedback(
          elements.pairingFeedback,
          "Token saved. Start Lectra to verify pairing.",
          "warning",
        );
      }
    } finally {
      isBusy = false;
      renderConnectionState();
    }
  }

  async function handleTestConnection() {
    if (isBusy) {
      return;
    }

    isBusy = true;
    setFeedback(elements.pairingFeedback, null);
    renderConnectionState();

    try {
      await refreshPairingState(false);
      if (pairingState.connected) {
        setFeedback(elements.pairingFeedback, "Connected to Lectra.", "success");
      } else if (pairingState.statusCode === 401) {
        setFeedback(
          elements.pairingFeedback,
          pairingState.hasToken
            ? "Lectra rejected the saved pairing token (401)."
            : "Lectra is running; save a pairing token to connect (401).",
          "warning",
        );
      } else {
        setFeedback(elements.pairingFeedback, "Lectra is offline on 127.0.0.1:47720.", "error");
      }
    } finally {
      isBusy = false;
      renderConnectionState();
    }
  }

  async function handleClearToken() {
    if (isBusy) {
      return;
    }

    isBusy = true;
    setFeedback(elements.pairingFeedback, null);
    renderConnectionState();

    try {
      const result = await chrome.runtime.sendMessage({ type: "CLEAR_PAIRING_TOKEN" });
      elements.tokenInput.value = "";
      pairingState = {
        hasToken: false,
        connected: false,
        statusCode: result?.statusCode ?? null,
        version: null,
      };
      setFeedback(elements.pairingFeedback, "Pairing token cleared.", "warning");
    } finally {
      isBusy = false;
      renderConnectionState();
    }
  }

  elements.handoffBtn.addEventListener("click", handleHandoff);
  elements.pairingForm.addEventListener("submit", handleSaveToken);
  elements.testTokenBtn.addEventListener("click", handleTestConnection);
  elements.clearTokenBtn.addEventListener("click", handleClearToken);

  Promise.all([refreshPairingState(true), detectActiveCourse()]);
})();
