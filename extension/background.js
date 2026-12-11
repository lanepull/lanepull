// Lanepull Manifest V3 Background Service Worker
// Handles:
// 1. Safe pause-first download interception with Cookie / Referer / User-Agent capture
// 2. Active-tab media & HLS (.m3u8) / MP4 / WebM stream sniffing (persisted in storage.session)
// 3. Context menu "Download with Lanepull" on any link/video/audio/image

const DEFAULT_CONFIG = {
  endpoint: 'http://127.0.0.1:17654',
  token: '',
  autoIntercept: true,
  confirmBeforeDownload: true,
  minSizeBytes: 1024 * 1024, // 1 MiB threshold (0 = intercept all)
};

const SESSION_MEDIA_KEY = 'lanepull_media_by_tab';
const MAX_TRACKED_TABS = 50;
const MAX_ITEMS_PER_TAB = 25;
const REQUEST_TIMEOUT_MS = 4000;

// In-memory cache mirrored to chrome.storage.session so MV3 worker restarts keep tab media
let mediaCache = null;

function validateLocalEndpoint(rawEndpoint) {
  let parsed;
  try {
    parsed = new URL((rawEndpoint || DEFAULT_CONFIG.endpoint).trim());
  } catch {
    throw new Error('Invalid engine endpoint URL');
  }
  if (parsed.protocol !== 'http:') {
    throw new Error('Engine endpoint must use http:// on localhost');
  }
  if (parsed.username || parsed.password) {
    throw new Error('Engine endpoint must not include credentials');
  }
  const host = parsed.hostname.toLowerCase();
  if (host !== '127.0.0.1' && host !== 'localhost') {
    throw new Error('Security policy: engine endpoint is restricted strictly to 127.0.0.1 or localhost');
  }
  if (parsed.pathname !== '/' && parsed.pathname !== '') {
    throw new Error('Engine endpoint must not contain a path');
  }
  if (parsed.search || parsed.hash) {
    throw new Error('Engine endpoint must not contain query parameters or fragments');
  }
  const port = parsed.port ? Number(parsed.port) : 80;
  if (!Number.isInteger(port) || port < 1024 || port > 65535) {
    throw new Error('Engine endpoint port must be between 1024 and 65535');
  }
  return `${parsed.protocol}//${host}:${port}`;
}

function sanitizeReferer(rawReferer, targetUrl) {
  if (!rawReferer) return '';
  try {
    const ref = new URL(rawReferer);
    if (ref.protocol !== 'http:' && ref.protocol !== 'https:') return '';
    const target = new URL(targetUrl);
    if (ref.origin === target.origin) {
      return ref.href;
    }
    // Strip query/fragment on cross-origin referrers so page tokens never leak
    return `${ref.origin}/`;
  } catch {
    return '';
  }
}

async function getConfig() {
  const stored = await chrome.storage.local.get(Object.keys(DEFAULT_CONFIG));
  const merged = { ...DEFAULT_CONFIG, ...stored };
  // Never let an empty stored token overwrite a pre-paired installer token
  if ((!merged.token || !String(merged.token).trim()) && DEFAULT_CONFIG.token) {
    merged.token = DEFAULT_CONFIG.token;
  }
  try {
    merged.endpoint = validateLocalEndpoint(merged.endpoint);
  } catch {
    merged.endpoint = DEFAULT_CONFIG.endpoint;
  }
  return merged;
}

async function loadMediaStore() {
  if (mediaCache !== null) return mediaCache;
  try {
    const data = await chrome.storage.session.get(SESSION_MEDIA_KEY);
    const raw = data?.[SESSION_MEDIA_KEY];
    mediaCache = raw && typeof raw === 'object' ? raw : {};
  } catch {
    mediaCache = {};
  }
  return mediaCache;
}

async function saveMediaStore(store) {
  const keys = Object.keys(store);
  if (keys.length > MAX_TRACKED_TABS) {
    // Evict oldest tab entries first
    const sorted = keys
      .map((k) => ({
        k,
        ts: Array.isArray(store[k]) && store[k][0]?.timestamp ? store[k][0].timestamp : 0,
      }))
      .sort((a, b) => a.ts - b.ts);
    const toRemove = sorted.slice(0, keys.length - MAX_TRACKED_TABS);
    for (const item of toRemove) {
      delete store[item.k];
    }
  }
  mediaCache = store;
  try {
    await chrome.storage.session.set({ [SESSION_MEDIA_KEY]: store });
  } catch {
    // Ignore quota/session unavailability
  }
}

async function getTabMedia(tabId) {
  const store = await loadMediaStore();
  return store[String(tabId)] || [];
}

async function clearTabMedia(tabId) {
  const store = await loadMediaStore();
  const key = String(tabId);
  if (key in store) {
    delete store[key];
    await saveMediaStore(store);
  }
  chrome.action.setBadgeText({ tabId, text: '' }).catch(() => {});
}

async function getCookieHeader(url) {
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (!cookies || cookies.length === 0) return '';
    return cookies.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

async function verifyLanepullServer(base) {
  const res = await fetch(`${base}/health`, {
    method: 'GET',
    redirect: 'error',
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
  });
  if (!res.ok) return null;
  const data = await res.json().catch(() => null);
  if (!data || data.engine !== 'lanepull-engine') {
    return null;
  }
  return data;
}

async function sendToLanepull({ url, filename, referer, cookies, autoStart = true, confirm }) {
  const cfg = await getConfig();
  const base = validateLocalEndpoint(cfg.endpoint);
  const healthData = await verifyLanepullServer(base);
  if (!healthData) {
    throw new Error('Lanepull engine is not responding on the configured localhost port');
  }

  const cookieHeader = cookies !== undefined ? cookies : await getCookieHeader(url);
  const shouldConfirm = confirm !== undefined ? Boolean(confirm) : Boolean(cfg.confirmBeforeDownload);
  const safeRef = sanitizeReferer(referer, url);

  const res = await fetch(`${base}/api/capture`, {
    method: 'POST',
    redirect: 'error',
    signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
    headers: {
      'Content-Type': 'application/json',
      'X-LP-Token': cfg.token || '',
    },
    body: JSON.stringify({
      url,
      filename: filename || undefined,
      referer: safeRef || undefined,
      user_agent: navigator.userAgent,
      cookies: cookieHeader || undefined,
      auto_start: autoStart,
      confirm: shouldConfirm,
    }),
  });

  if (!res.ok) {
    const errBody = await res.json().catch(() => null);
    throw new Error(errBody?.error?.message || `HTTP ${res.status}`);
  }
  return res.json();
}

async function checkEngineHealth() {
  const cfg = await getConfig();
  let base;
  try {
    base = validateLocalEndpoint(cfg.endpoint);
  } catch {
    return { online: false, authenticated: false };
  }
  try {
    const data = await verifyLanepullServer(base);
    if (!data) {
      return { online: false, authenticated: false };
    }
    const authRes = await fetch(`${base}/api/stats`, {
      method: 'GET',
      redirect: 'error',
      signal: AbortSignal.timeout(REQUEST_TIMEOUT_MS),
      headers: { 'X-LP-Token': cfg.token || '' },
    });
    return {
      online: true,
      authenticated: authRes.ok,
      version: data.version,
      stats: data.stats,
    };
  } catch {
    return { online: false, authenticated: false };
  }
}

// 1. Context Menu Setup (idempotent, zero duplicate IDs)
function setupContextMenu() {
  chrome.contextMenus.removeAll(() => {
    void chrome.runtime.lastError;
    chrome.contextMenus.create(
      {
        id: 'lanepull-download-target',
        title: 'Download with Lanepull',
        contexts: ['link', 'video', 'audio', 'image'],
      },
      () => {
        void chrome.runtime.lastError;
      }
    );
  });
}

chrome.runtime.onInstalled.addListener(setupContextMenu);
chrome.runtime.onStartup.addListener(setupContextMenu);

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== 'lanepull-download-target') return;
  const targetUrl = info.linkUrl || info.srcUrl;
  if (!targetUrl || !/^https?:\/\//i.test(targetUrl)) return;

  try {
    const result = await sendToLanepull({
      url: targetUrl,
      referer: info.pageUrl || tab?.url || '',
    });
    const awaiting = result?.status === 'awaiting_confirmation';
    const fname = result?.filename || result?.prompt?.filename || 'file';
    chrome.notifications.create({
      type: 'basic',
      iconUrl: 'icons/icon128.png',
      title: awaiting ? 'Confirm Download in Lanepull' : 'Sent to Lanepull',
      message: awaiting
        ? `Review & start ${fname} in the Lanepull popup`
        : `Downloading ${fname}`,
    });
  } catch (err) {
    chrome.notifications.create({
      type: 'basic',
      iconUrl: 'icons/icon128.png',
      title: 'Lanepull Connection Failed',
      message: err.message || 'Check that Lanepull is running & token matches.',
    });
  }
});

// 2. Automatic Browser Download Interception (pause-first so downloads are NEVER lost)
chrome.downloads.onCreated.addListener(async (item) => {
  let pausedByUs = false;
  try {
    const cfg = await getConfig();
    if (!cfg.autoIntercept) return;

    const url = item.finalUrl || item.url;
    if (!url || !/^https?:\/\//i.test(url)) return;

    // Ignore downloads originating from the local Lanepull engine itself
    try {
      if (new URL(url).origin === cfg.endpoint) return;
    } catch {
      return;
    }

    // Respect minimum size threshold when server announces size
    if (
      cfg.minSizeBytes > 0 &&
      typeof item.fileSize === 'number' &&
      item.fileSize > 0 &&
      item.fileSize < cfg.minSizeBytes
    ) {
      return;
    }

    // Pause first before calling async health/capture so Chrome doesn't race to finish
    try {
      await chrome.downloads.pause(item.id);
      pausedByUs = true;
    } catch {
      // Download may have already finished or been cancelled
    }

    const health = await checkEngineHealth();
    if (!health.online || !health.authenticated) {
      if (pausedByUs) {
        await chrome.downloads.resume(item.id).catch(() => {});
      }
      return;
    }

    const filename = item.filename ? item.filename.split(/[\\/]/).pop() : undefined;
    const result = await sendToLanepull({
      url,
      filename,
      referer: item.referrer || '',
    });

    // Only cancel & erase Chrome's download AFTER Lanepull confirmed handoff!
    await chrome.downloads.cancel(item.id).catch(() => {});
    await chrome.downloads.erase({ id: item.id }).catch(() => {});

    if (result?.status === 'awaiting_confirmation') {
      const fname = result?.filename || filename || 'file';
      chrome.notifications.create({
        type: 'basic',
        iconUrl: 'icons/icon128.png',
        title: 'Confirm Download in Lanepull',
        message: `Review & start ${fname} in the Lanepull popup`,
      });
    }
  } catch (err) {
    console.warn('[Lanepull] Download intercept fallback:', err);
    if (pausedByUs) {
      await chrome.downloads.resume(item.id).catch(() => {});
    }
  }
});

// 3. Live Media / HLS Stream Sniffer per Tab
const MEDIA_URL_RE = /\.(m3u8|mpd|mp4|webm|mkv|mov|flv|mp3|flac|m4a)(\?|$)/i;
const MEDIA_MIME_RE =
  /(application\/vnd\.apple\.mpegurl|application\/x-mpegurl|application\/dash\+xml|video\/|audio\/)/i;

chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    if (details.tabId < 0) return;
    if (details.statusCode < 200 || details.statusCode >= 400) return;
    if (!/^https?:\/\//i.test(details.url)) return;

    const headers = details.responseHeaders || [];
    const ctHeader = headers.find((h) => h.name.toLowerCase() === 'content-type');
    const clHeader = headers.find((h) => h.name.toLowerCase() === 'content-length');
    const contentType = ctHeader ? ctHeader.value.split(';')[0].trim().toLowerCase() : '';
    const size = clHeader ? parseInt(clHeader.value, 10) || 0 : 0;

    const isPlaylist =
      /\.m3u8(\?|$)/i.test(details.url) ||
      contentType.includes('mpegurl') ||
      /\.mpd(\?|$)/i.test(details.url);

    if (!isPlaylist) {
      const looksMedia = MEDIA_URL_RE.test(details.url) || MEDIA_MIME_RE.test(contentType);
      if (!looksMedia) return;
      if (size > 0 && size < 150 * 1024) return;
      if (/\.(ts|m4s)(\?|$)/i.test(details.url)) return;
    }

    (async () => {
      const store = await loadMediaStore();
      const key = String(details.tabId);
      const list = Array.isArray(store[key]) ? store[key] : [];
      if (list.some((m) => m.url === details.url)) return;

      const entry = {
        url: details.url,
        kind: isPlaylist ? 'HLS' : contentType.startsWith('audio/') ? 'AUDIO' : 'VIDEO',
        contentType: contentType || 'media',
        size,
        timestamp: Date.now(),
      };
      const updated = [entry, ...list].slice(0, MAX_ITEMS_PER_TAB);
      store[key] = updated;
      await saveMediaStore(store);

      chrome.action
        .setBadgeText({
          tabId: details.tabId,
          text: String(Math.min(updated.length, 99)),
        })
        .catch(() => {});
      chrome.action
        .setBadgeBackgroundColor({
          tabId: details.tabId,
          color: '#2563eb',
        })
        .catch(() => {});
    })();
  },
  { urls: ['<all_urls>'] },
  ['responseHeaders']
);

chrome.tabs.onRemoved.addListener((tabId) => {
  void clearTabMedia(tabId);
});

chrome.tabs.onUpdated.addListener((tabId, changeInfo) => {
  if (changeInfo.status === 'loading') {
    void clearTabMedia(tabId);
  }
});

// 4. Popup RPC Message Bridge
chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  (async () => {
    if (msg.type === 'GET_STATE') {
      const cfg = await getConfig();
      const health = await checkEngineHealth();
      const [activeTab] = await chrome.tabs.query({ active: true, currentWindow: true });
      const media = activeTab?.id ? await getTabMedia(activeTab.id) : [];
      sendResponse({ ok: true, config: cfg, health, media, tabUrl: activeTab?.url || '' });
    } else if (msg.type === 'SAVE_CONFIG') {
      const nextPayload = {};
      if (msg.payload?.endpoint !== undefined) {
        nextPayload.endpoint = validateLocalEndpoint(msg.payload.endpoint);
      }
      if (msg.payload?.token !== undefined) {
        nextPayload.token = String(msg.payload.token).trim();
      }
      if (msg.payload?.autoIntercept !== undefined) {
        nextPayload.autoIntercept = Boolean(msg.payload.autoIntercept);
      }
      if (msg.payload?.confirmBeforeDownload !== undefined) {
        nextPayload.confirmBeforeDownload = Boolean(msg.payload.confirmBeforeDownload);
      }
      await chrome.storage.local.set(nextPayload);
      const health = await checkEngineHealth();
      sendResponse({ ok: true, health });
    } else if (msg.type === 'SEND_URL') {
      const task = await sendToLanepull({
        url: msg.url,
        referer: msg.referer,
      });
      sendResponse({ ok: true, task });
    } else if (msg.type === 'CLEAR_TAB_MEDIA') {
      const [activeTab] = await chrome.tabs.query({ active: true, currentWindow: true });
      if (activeTab?.id) {
        await clearTabMedia(activeTab.id);
      }
      sendResponse({ ok: true });
    } else {
      sendResponse({ ok: false, error: 'Unknown message type' });
    }
  })().catch((err) => {
    sendResponse({ ok: false, error: err.message || String(err) });
  });
  return true;
});
