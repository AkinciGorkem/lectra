const LECTRA_BASE_URL = "http://127.0.0.1:47720";
const PAIRING_HEADER = "X-Lectra-Pairing-Token";
const STORAGE_KEY = "lectra_pairing_token";
const REQUEST_TIMEOUT_MS = 4000;

const BLOCKED_UDEMY_SUBDOMAINS = new Set(["trk", "analytics", "events", "pixel"]);
const HEX_TOKEN_PATTERN = /^[0-9a-fA-F]+$/;
const DNS_LABEL_PATTERN = /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

function normalizePairingToken(rawToken) {
  if (typeof rawToken !== "string") {
    return { ok: false, error: "Pairing token must be a non-empty hexadecimal string." };
  }
  const token = rawToken.trim();
  if (!token || !HEX_TOKEN_PATTERN.test(token)) {
    return { ok: false, error: "Pairing token must be a non-empty hexadecimal string." };
  }
  return { ok: true, token };
}

function validateCourseUrl(rawUrl) {
  if (typeof rawUrl !== "string" || !rawUrl.trim()) {
    return { ok: false, error: "Course URL is required." };
  }

  let parsed;
  try {
    parsed = new URL(rawUrl.trim());
  } catch {
    return { ok: false, error: "Invalid course URL." };
  }

  if (parsed.protocol !== "https:") {
    return { ok: false, error: "Only https:// Udemy course URLs are permitted." };
  }

  if (parsed.username || parsed.password) {
    return { ok: false, error: "Course URL must not contain embedded credentials." };
  }

  const host = parsed.hostname.toLowerCase();
  if (host !== "udemy.com") {
    if (!host.endsWith(".udemy.com")) {
      return { ok: false, error: `Host '${host}' is not a Udemy domain.` };
    }
    const subdomain = host.slice(0, -".udemy.com".length);
    if (BLOCKED_UDEMY_SUBDOMAINS.has(subdomain) || !DNS_LABEL_PATTERN.test(subdomain)) {
      return { ok: false, error: `Host '${host}' is not an allowed Udemy portal.` };
    }
  }

  const segments = parsed.pathname.split("/").filter(Boolean);
  const courseIdx = segments.findIndex((segment) => segment.toLowerCase() === "course");
  if (courseIdx === -1 || !segments[courseIdx + 1]) {
    return { ok: false, error: "URL must point to a Udemy course page." };
  }

  return { ok: true, url: parsed.toString() };
}

async function readStoredToken() {
  const stored = await chrome.storage.local.get(STORAGE_KEY);
  const token = typeof stored[STORAGE_KEY] === "string" ? stored[STORAGE_KEY].trim() : "";
  return token || null;
}

async function probeHealth(token) {
  const hasToken = Boolean(token);
  const headers = token ? { [PAIRING_HEADER]: token } : {};

  try {
    const response = await fetch(`${LECTRA_BASE_URL}/api/v1/health`, {
      method: "GET",
      headers,
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });

    if (response.ok) {
      const payload = await response.json().catch(() => null);
      return {
        hasToken,
        connected: true,
        statusCode: response.status,
        version: typeof payload?.version === "string" ? payload.version : null,
      };
    }

    return {
      hasToken,
      connected: false,
      statusCode: response.status,
      version: null,
    };
  } catch {
    return {
      hasToken,
      connected: false,
      statusCode: null,
      version: null,
    };
  }
}

async function handleGetPairingState() {
  const token = await readStoredToken();
  return probeHealth(token);
}

async function handleSavePairingToken(rawToken) {
  const parsed = normalizePairingToken(rawToken);
  if (!parsed.ok) {
    return { ok: false, error: parsed.error };
  }

  await chrome.storage.local.set({ [STORAGE_KEY]: parsed.token });
  const health = await probeHealth(parsed.token);
  return { ok: true, error: null, ...health };
}

async function handleClearPairingToken() {
  await chrome.storage.local.remove(STORAGE_KEY);
  const health = await probeHealth(null);
  return { ok: true, ...health };
}

async function handleHandoffCourse(rawUrl, rawTitle) {
  const validated = validateCourseUrl(rawUrl);
  if (!validated.ok) {
    return {
      ok: false,
      statusCode: null,
      response: null,
      error: validated.error,
    };
  }

  const token = await readStoredToken();
  if (!token) {
    return {
      ok: false,
      statusCode: 401,
      response: null,
      error: "Pairing token is not configured.",
    };
  }

  const cleanTitle = typeof rawTitle === "string" && rawTitle.trim() ? rawTitle.trim() : null;

  try {
    const response = await fetch(`${LECTRA_BASE_URL}/api/v1/handoff`, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        [PAIRING_HEADER]: token,
      },
      body: JSON.stringify({
        url: validated.url,
        title: cleanTitle,
      }),
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    });

    const body = await response.json().catch(() => null);
    if (response.ok) {
      return {
        ok: true,
        statusCode: response.status,
        response: body,
        error: null,
      };
    }

    const error =
      response.status === 401
        ? "Unauthorized pairing token (401)."
        : body?.message || body?.error || `Lectra returned HTTP ${response.status}.`;

    return {
      ok: false,
      statusCode: response.status,
      response: body,
      error,
    };
  } catch {
    return {
      ok: false,
      statusCode: null,
      response: null,
      error: "Could not reach Lectra on 127.0.0.1:47720.",
    };
  }
}

const MESSAGE_HANDLERS = {
  GET_PAIRING_STATE: () => handleGetPairingState(),
  SAVE_PAIRING_TOKEN: (message) => handleSavePairingToken(message.token),
  CLEAR_PAIRING_TOKEN: () => handleClearPairingToken(),
  HANDOFF_COURSE: (message) => handleHandoffCourse(message.url, message.title),
};

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (!message || typeof message.type !== "string" || !Object.hasOwn(MESSAGE_HANDLERS, message.type)) {
    return false;
  }

  MESSAGE_HANDLERS[message.type](message)
    .then(sendResponse)
    .catch((err) => {
      sendResponse({
        ok: false,
        error: err instanceof Error ? err.message : "Unexpected extension error.",
      });
    });

  return true;
});
