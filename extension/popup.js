const statusBadge = document.getElementById('statusBadge');
const autoToggle = document.getElementById('autoInterceptToggle');
const confirmToggle = document.getElementById('confirmDialogToggle');
const endpointInput = document.getElementById('endpointInput');
const tokenInput = document.getElementById('tokenInput');
const saveBtn = document.getElementById('saveBtn');
const feedback = document.getElementById('feedback');
const mediaList = document.getElementById('mediaList');
const mediaCount = document.getElementById('mediaCount');
const clearMediaBtn = document.getElementById('clearMediaBtn');
const pairingDetails = document.getElementById('pairingDetails');

let currentTabUrl = '';
let feedbackTimer = null;

function formatBytes(b) {
  if (!b || b <= 0) return 'Stream';
  const units = ['B', 'KB', 'MB', 'GB'];
  const i = Math.min(Math.floor(Math.log(b) / Math.log(1024)), units.length - 1);
  return `${(b / Math.pow(1024, i)).toFixed(1)} ${units[i]}`;
}

function safeDecode(raw) {
  try {
    return decodeURIComponent(raw);
  } catch {
    return raw;
  }
}

function setFeedback(text, isError) {
  if (feedbackTimer) {
    clearTimeout(feedbackTimer);
    feedbackTimer = null;
  }
  if (!text) {
    feedback.textContent = '';
    feedback.className = 'feedback';
    return;
  }
  feedback.textContent = text;
  feedback.className = isError ? 'feedback visible error' : 'feedback visible';
  feedbackTimer = setTimeout(() => {
    feedback.className = 'feedback';
    feedback.textContent = '';
  }, 4500);
}

function updateHealthBadge(health) {
  statusBadge.className = 'badge';
  if (!health?.online) {
    statusBadge.classList.add('offline');
    statusBadge.textContent = 'Offline';
    if (pairingDetails) pairingDetails.open = true;
  } else if (!health.authenticated) {
    statusBadge.classList.add('warn');
    statusBadge.textContent = 'Token Needed';
    if (pairingDetails) pairingDetails.open = true;
  } else {
    statusBadge.classList.add('online');
    statusBadge.textContent = `Online v${health.version || '1.0'}`;
  }
}

async function sendBgMessage(payload) {
  try {
    return await chrome.runtime.sendMessage(payload);
  } catch (err) {
    return { ok: false, error: err?.message || 'Extension worker unavailable' };
  }
}

function renderMedia(items) {
  mediaCount.textContent = String(items.length);
  mediaList.replaceChildren();
  if (items.length === 0) {
    const empty = document.createElement('div');
    empty.className = 'empty';
    empty.textContent = 'Play a video or HLS stream on this tab to capture it here.';
    mediaList.appendChild(empty);
    return;
  }

  for (const item of items) {
    const row = document.createElement('div');
    row.className = 'media-item';

    const meta = document.createElement('div');
    meta.className = 'media-meta';

    const urlObj = (() => {
      try {
        return new URL(item.url);
      } catch {
        return null;
      }
    })();
    const rawName = urlObj
      ? urlObj.pathname.split('/').filter(Boolean).pop() || urlObj.hostname
      : item.url;
    const label = safeDecode(rawName);

    const nameEl = document.createElement('div');
    nameEl.className = 'media-name';
    nameEl.title = item.url;
    nameEl.textContent = label;

    const subEl = document.createElement('div');
    subEl.className = 'media-sub';
    const pill = document.createElement('span');
    pill.className = 'pill';
    pill.textContent = String(item.kind || 'MEDIA');
    subEl.appendChild(pill);
    subEl.appendChild(document.createTextNode(formatBytes(item.size)));

    meta.appendChild(nameEl);
    meta.appendChild(subEl);

    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'send-btn';
    btn.textContent = 'Download';
    btn.addEventListener('click', async () => {
      btn.disabled = true;
      btn.textContent = 'Sending...';
      const resp = await sendBgMessage({
        type: 'SEND_URL',
        url: item.url,
        referer: currentTabUrl,
      });
      if (resp?.ok) {
        const awaiting = resp.task?.status === 'awaiting_confirmation';
        btn.textContent = awaiting ? 'Confirming' : 'Sent ✓';
        setFeedback(
          awaiting
            ? `Confirm dialog opened for ${resp.task?.filename || label}`
            : `Queued ${resp.task?.filename || label} in Lanepull`,
          false
        );
        if (awaiting) {
          setTimeout(() => {
            btn.disabled = false;
            btn.textContent = 'Download';
          }, 2000);
        }
      } else {
        btn.disabled = false;
        btn.textContent = 'Retry';
        setFeedback(resp?.error || 'Failed to send URL', true);
      }
    });

    row.appendChild(meta);
    row.appendChild(btn);
    mediaList.appendChild(row);
  }
}

async function loadState() {
  const state = await sendBgMessage({ type: 'GET_STATE' });
  if (!state || !state.ok) {
    setFeedback(state?.error || 'Could not load extension state.', true);
    updateHealthBadge({ online: false, authenticated: false });
    return;
  }
  currentTabUrl = state.tabUrl || '';
  autoToggle.checked = Boolean(state.config.autoIntercept);
  if (confirmToggle) {
    confirmToggle.checked = state.config.confirmBeforeDownload !== false;
  }
  endpointInput.value = state.config.endpoint || 'http://127.0.0.1:17654';
  tokenInput.value = state.config.token || '';
  updateHealthBadge(state.health);
  if (pairingDetails && state.health?.online && state.health?.authenticated) {
    pairingDetails.open = false;
  }
  renderMedia(state.media || []);
}

autoToggle.addEventListener('change', async () => {
  const res = await sendBgMessage({
    type: 'SAVE_CONFIG',
    payload: { autoIntercept: autoToggle.checked },
  });
  if (!res?.ok) {
    setFeedback(res?.error || 'Could not save setting.', true);
  }
});

if (confirmToggle) {
  confirmToggle.addEventListener('change', async () => {
    const res = await sendBgMessage({
      type: 'SAVE_CONFIG',
      payload: { confirmBeforeDownload: confirmToggle.checked },
    });
    if (!res?.ok) {
      setFeedback(res?.error || 'Could not save setting.', true);
    }
  });
}

saveBtn.addEventListener('click', async () => {
  saveBtn.disabled = true;
  setFeedback('Checking connection...', false);
  const res = await sendBgMessage({
    type: 'SAVE_CONFIG',
    payload: {
      endpoint: endpointInput.value.trim() || 'http://127.0.0.1:17654',
      token: tokenInput.value.trim(),
    },
  });
  saveBtn.disabled = false;

  if (!res?.ok) {
    setFeedback(res?.error || 'Invalid endpoint or settings.', true);
    return;
  }
  updateHealthBadge(res.health);
  if (res.health?.online && res.health?.authenticated) {
    setFeedback('Connected & authenticated with Lanepull!', false);
    if (pairingDetails) pairingDetails.open = false;
  } else if (res.health?.online) {
    setFeedback('Engine online, but Auth Token is invalid.', true);
  } else {
    setFeedback('Cannot reach Lanepull engine. Make sure desktop app is running.', true);
  }
});

clearMediaBtn.addEventListener('click', async () => {
  await sendBgMessage({ type: 'CLEAR_TAB_MEDIA' });
  renderMedia([]);
});

loadState();
