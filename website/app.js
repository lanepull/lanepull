// ============================================================================
// Site Configuration — Update these two URLs before publishing live
// ============================================================================
const isLocalHost =
  window.location.hostname === '127.0.0.1' || window.location.hostname === 'localhost';

const CONFIG = {
  githubUrl: 'https://github.com/aisyalfawwaz/lanepull',
  sponsorUrl: 'https://github.com/sponsors/aisyalfawwaz',
  // Serves local binary on localhost and GitHub Releases binary when deployed to GitHub Pages
  downloadUrl: isLocalHost
    ? './downloads/lanepull.exe'
    : 'https://github.com/aisyalfawwaz/lanepull/releases/latest/download/lanepull.exe',
};

// ============================================================================
// Theme Toggle (Dark default, safely guarded storage access)
// ============================================================================
const root = document.documentElement;
const themeToggle = document.getElementById('themeToggle');
const sunIcon = document.getElementById('themeIconSun');
const moonIcon = document.getElementById('themeIconMoon');

function readSavedTheme() {
  try {
    return localStorage.getItem('lanepull_site_theme') || 'dark';
  } catch {
    return 'dark';
  }
}

function applyTheme(theme) {
  const isLight = theme === 'light';
  if (isLight) {
    root.setAttribute('data-theme', 'light');
  } else {
    root.removeAttribute('data-theme');
  }
  sunIcon.classList.toggle('is-hidden', isLight);
  moonIcon.classList.toggle('is-hidden', !isLight);
  themeToggle.setAttribute('aria-pressed', String(isLight));
  try {
    localStorage.setItem('lanepull_site_theme', theme);
  } catch {
    // Ignore storage restriction
  }
}

applyTheme(readSavedTheme());

themeToggle.addEventListener('click', () => {
  const isLight = root.getAttribute('data-theme') === 'light';
  applyTheme(isLight ? 'dark' : 'light');
});

// ============================================================================
// Wire GitHub Sponsors Tier Selector, Repo Links & Download Link
// ============================================================================
const sponsorCtaLink = document.getElementById('sponsorCtaLink');
const sponsorCtaText = document.getElementById('sponsorCtaText');
const footerSponsorLink = document.getElementById('footerSponsorLink');
const tierNote = document.getElementById('tierNote');
const tierButtons = document.querySelectorAll('.tier-btn');
const primaryDownloadBtn = document.getElementById('primaryDownloadBtn');
const shareSiteBtn = document.getElementById('shareSiteBtn');

if (sponsorCtaLink) sponsorCtaLink.href = CONFIG.sponsorUrl;
if (footerSponsorLink) footerSponsorLink.href = CONFIG.sponsorUrl;
if (primaryDownloadBtn) primaryDownloadBtn.href = CONFIG.downloadUrl;

['headerGithubBtn', 'heroGithubBtn', 'downloadGithubBtn', 'supportGithubBtn', 'footerGithubLink'].forEach(
  (id) => {
    const el = document.getElementById(id);
    if (el) el.href = CONFIG.githubUrl;
  }
);

if (shareSiteBtn) {
  let shareTimer = null;
  shareSiteBtn.addEventListener('click', async () => {
    const shareUrl = window.location.href.split('#')[0];
    const baseLabel = shareSiteBtn.dataset.label || 'Copy Link';
    try {
      if (navigator.share) {
        await navigator.share({
          title: 'Lanepull — A quiet, lightweight Windows download manager',
          text: 'Small 3.9 MB open-source Windows download manager (~0.6 MB idle RAM, no 99% rebuild wait).',
          url: shareUrl,
        });
        return;
      }
      await navigator.clipboard.writeText(shareUrl);
      if (shareTimer) clearTimeout(shareTimer);
      shareSiteBtn.textContent = 'Link Copied!';
      shareTimer = setTimeout(() => {
        shareSiteBtn.textContent = baseLabel;
        shareTimer = null;
      }, 1800);
    } catch {
      // User dismissed share sheet or clipboard unavailable
    }
  });
}

tierButtons.forEach((btn) => {
  btn.addEventListener('click', () => {
    tierButtons.forEach((b) => {
      b.classList.remove('active');
      b.setAttribute('aria-pressed', 'false');
    });
    btn.classList.add('active');
    btn.setAttribute('aria-pressed', 'true');
    tierNote.textContent = btn.dataset.note;
    if (sponsorCtaText) sponsorCtaText.textContent = btn.dataset.label || 'Sponsor via GitHub';
    if (sponsorCtaLink) sponsorCtaLink.href = CONFIG.sponsorUrl;
  });
});

// ============================================================================
// Setup Tabs & 1-Click Copy Buttons (race-safe)
// ============================================================================
document.querySelectorAll('.setup-tab').forEach((tab) => {
  tab.addEventListener('click', () => {
    document.querySelectorAll('.setup-tab').forEach((t) => {
      t.classList.remove('active');
      t.setAttribute('aria-selected', 'false');
    });
    document.querySelectorAll('.setup-pane').forEach((p) => p.classList.remove('active'));
    tab.classList.add('active');
    tab.setAttribute('aria-selected', 'true');
    document.getElementById(tab.dataset.pane)?.classList.add('active');
  });
});

const copyTimers = new WeakMap();
document.querySelectorAll('[data-copy]').forEach((btn) => {
  btn.addEventListener('click', async () => {
    const val = btn.dataset.copy;
    const baseLabel = btn.dataset.label || 'Copy';
    try {
      await navigator.clipboard.writeText(val);
      const existing = copyTimers.get(btn);
      if (existing) clearTimeout(existing);
      btn.textContent = 'Copied';
      const timer = setTimeout(() => {
        btn.textContent = baseLabel;
        copyTimers.delete(btn);
      }, 1400);
      copyTimers.set(btn, timer);
    } catch {
      // Clipboard unavailable
    }
  });
});

// ============================================================================
// Interactive Live Speed Comparison (Zero-Idle rAF + Accurate 1x/8x/16x)
// ============================================================================
const TOTAL_MB = 240;
const segmapTrack = document.getElementById('segmapTrack');
const segmapTitle = document.getElementById('segmapTitle');
const segmapEvent = document.getElementById('segmapEvent');
const demoSubmeta = document.getElementById('demoSubmeta');
const kpiProgress = document.getElementById('kpiProgress');
const kpiSpeed = document.getElementById('kpiSpeed');
const kpiElapsed = document.getElementById('kpiElapsed');
const kpiStatus = document.getElementById('kpiStatus');
const demoRunBtn = document.getElementById('demoRunBtn');
const demoResetBtn = document.getElementById('demoResetBtn');
const sparkArea = document.getElementById('sparkArea');
const sparkLine = document.getElementById('sparkLine');

let modeConnections = 8;
let running = false;
let rafId = null;
let elapsedSec = 0;
let lastFrameTs = null;
let segments = [];
let nextSegId = 0;
let sparkHistory = Array(42).fill(0);
let sparkTickAcc = 0;
let assistsCount = 0;

function targetAggregateSpeed(connections) {
  if (connections === 1) return 11.5;
  if (connections <= 8) return 58;
  return 88; // 16x genuinely scales higher than 8x
}

function startLoop() {
  if (rafId !== null) return;
  lastFrameTs = null;
  rafId = requestAnimationFrame(stepFrame);
}

function stopLoop() {
  if (rafId !== null) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
  lastFrameTs = null;
}

function initSimulation(connections) {
  stopLoop();
  modeConnections = connections;
  elapsedSec = 0;
  assistsCount = 0;
  sparkHistory = Array(42).fill(0);
  sparkTickAcc = 0;
  nextSegId = 0;
  segments = [];

  const agg = targetAggregateSpeed(connections);
  const chunk = TOTAL_MB / connections;
  for (let i = 0; i < connections; i++) {
    const start = i * chunk;
    const end = i === connections - 1 ? TOTAL_MB : (i + 1) * chunk;
    const slowFactor =
      connections > 1 && i === Math.floor(connections * 0.35)
        ? 0.34
        : connections > 1 && i === connections - 1
        ? 0.52
        : 0.85 + ((i * 19) % 35) / 100;

    segments.push({
      id: nextSegId++,
      start,
      current: start,
      end,
      done: false,
      stolen: false,
      speedBase: connections === 1 ? agg : (agg / connections) * slowFactor * 1.4,
      el: null,
      fillEl: null,
    });
  }

  demoSubmeta.textContent =
    connections === 1
      ? '240.0 MB example · 1 lane (standard browser behavior)'
      : `240.0 MB example · ${connections} parallel lanes (when supported by server)`;

  segmapEvent.textContent =
    connections === 1
      ? 'Single connection active — slower when servers throttle per-connection'
      : `Pulling ${connections} ranges in parallel...`;

  kpiStatus.textContent = 'Downloading';
  kpiStatus.className = 'kpi-value accent';
  running = true;
  demoRunBtn.textContent = 'Pause';
  demoResetBtn.classList.remove('is-hidden');
  rebuildTrackDom();
  renderSpark();
  startLoop();
}

function rebuildTrackDom() {
  segmapTrack.replaceChildren();
  const sorted = [...segments].sort((a, b) => a.start - b.start);
  for (const seg of sorted) {
    const block = document.createElement('div');
    block.className = 'seg-block';
    const fill = document.createElement('div');
    fill.className = 'seg-fill ' + (seg.done ? 'done' : seg.stolen ? 'stolen' : 'active');
    block.appendChild(fill);
    segmapTrack.appendChild(block);
    seg.el = block;
    seg.fillEl = fill;
  }
  updateTrackDom();
}

function updateTrackDom() {
  for (const seg of segments) {
    if (!seg.el || !seg.fillEl) continue;
    const leftPct = (seg.start / TOTAL_MB) * 100;
    const widthPct = ((seg.end - seg.start) / TOTAL_MB) * 100;
    const span = Math.max(0.0001, seg.end - seg.start);
    const fillPct = Math.min(100, ((seg.current - seg.start) / span) * 100);
    seg.el.style.left = `${leftPct}%`;
    seg.el.style.width = `${widthPct}%`;
    seg.fillEl.style.width = `${fillPct}%`;
    seg.fillEl.className = 'seg-fill ' + (seg.done ? 'done' : seg.stolen ? 'stolen' : 'active');
  }
  segmapTitle.textContent =
    modeConnections === 1
      ? 'Single Lane (1 connection)'
      : `Lane Map (${segments.length} parts · ${assistsCount} assisted)`;
}

function tryAssistSlowPart() {
  if (modeConnections <= 1) return false;
  let best = null;
  let bestRem = 0;
  for (const s of segments) {
    if (!s.done) {
      const rem = s.end - s.current;
      if (rem > bestRem) {
        bestRem = rem;
        best = s;
      }
    }
  }
  if (!best || bestRem < 9) return false;

  const mid = best.current + bestRem * 0.5;
  const oldEnd = best.end;
  best.end = mid;

  const agg = targetAggregateSpeed(modeConnections);
  const assisted = {
    id: nextSegId++,
    start: mid,
    current: mid,
    end: oldEnd,
    done: false,
    stolen: true,
    speedBase: (agg / modeConnections) * 1.45,
    el: null,
    fillEl: null,
  };
  segments.push(assisted);
  assistsCount++;
  segmapEvent.textContent = `A finished lane split slow part #${best.id + 1} to help finish it`;
  rebuildTrackDom();
  return true;
}

function renderSpark() {
  const w = 212;
  const h = 36;
  const maxVal = Math.max(...sparkHistory, 18);
  const pts = sparkHistory.map((v, i) => {
    const x = (i / (sparkHistory.length - 1)) * w;
    const y = h - 3 - (v / maxVal) * (h - 6);
    return [x, y];
  });
  const line = pts
    .map(([x, y], i) => `${i === 0 ? 'M' : 'L'}${x.toFixed(1)},${y.toFixed(1)}`)
    .join(' ');
  sparkLine.setAttribute('d', line);
  sparkArea.setAttribute('d', `${line} L${w},${h} L0,${h} Z`);
}

function stepFrame(ts) {
  rafId = null;
  if (!running) return;

  if (lastFrameTs === null) lastFrameTs = ts;
  const dt = Math.min(0.05, (ts - lastFrameTs) / 1000);
  lastFrameTs = ts;

  let totalSpeed = 0;
  let newlyFinished = 0;

  for (const seg of segments) {
    if (seg.done) continue;
    const jitter = 0.88 + 0.24 * Math.sin(ts * 0.004 + seg.id * 1.7);
    const spd = seg.speedBase * jitter;
    seg.current = Math.min(seg.end, seg.current + spd * dt);
    totalSpeed += spd;
    if (seg.current >= seg.end - 0.001) {
      seg.current = seg.end;
      seg.done = true;
      newlyFinished++;
    }
  }

  for (let i = 0; i < newlyFinished; i++) {
    tryAssistSlowPart();
  }

  const downloaded = segments.reduce((acc, s) => acc + (s.current - s.start), 0);
  const pct = Math.min(100, (downloaded / TOTAL_MB) * 100);
  elapsedSec += dt;

  sparkTickAcc += dt;
  if (sparkTickAcc >= 0.12) {
    sparkTickAcc = 0;
    sparkHistory.push(totalSpeed);
    if (sparkHistory.length > 42) sparkHistory.shift();
    renderSpark();
  }

  kpiProgress.textContent = `${pct.toFixed(1)}%`;
  kpiSpeed.textContent = `${totalSpeed.toFixed(1)} MB/s`;
  kpiElapsed.textContent = `${elapsedSec.toFixed(1)}s`;
  updateTrackDom();

  if (segments.every((s) => s.done)) {
    running = false;
    kpiProgress.textContent = '100.0%';
    kpiSpeed.textContent = '0.0 MB/s';
    kpiStatus.textContent = 'Ready to Open';
    kpiStatus.className = 'kpi-value green';
    segmapEvent.textContent =
      modeConnections === 1
        ? `Done in ${elapsedSec.toFixed(1)}s on a single connection`
        : `Done in ${elapsedSec.toFixed(1)}s · written straight to final offsets (no merge pause)`;
    demoRunBtn.textContent = 'Replay';
    demoResetBtn.classList.add('is-hidden');
    return;
  }

  rafId = requestAnimationFrame(stepFrame);
}

document.querySelectorAll('.mode-tab').forEach((btn) => {
  btn.addEventListener('click', () => {
    document.querySelectorAll('.mode-tab').forEach((b) => {
      b.classList.remove('active');
      b.setAttribute('aria-selected', 'false');
    });
    btn.classList.add('active');
    btn.setAttribute('aria-selected', 'true');
    initSimulation(Number(btn.dataset.mode));
  });
});

demoRunBtn.addEventListener('click', () => {
  if (segments.every((s) => s.done)) {
    initSimulation(modeConnections);
    return;
  }
  running = !running;
  demoRunBtn.textContent = running ? 'Pause' : 'Resume';
  kpiStatus.textContent = running ? 'Downloading' : 'Paused';
  kpiStatus.className = running ? 'kpi-value accent' : 'kpi-value';
  if (running) {
    startLoop();
  } else {
    stopLoop();
  }
});

demoResetBtn.addEventListener('click', () => {
  initSimulation(modeConnections);
});

initSimulation(8);
