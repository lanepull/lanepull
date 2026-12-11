import fs from 'fs';
import http from 'http';
import path from 'path';
import { fileURLToPath } from 'url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootReal = fs.realpathSync(__dirname);
const rootPrefix = (rootReal.endsWith(path.sep) ? rootReal : rootReal + path.sep).toLowerCase();

const stagedExe = path.join(__dirname, 'downloads', 'lanepull.exe');
const releaseExe = path.resolve(__dirname, '..', 'desktop-rs', 'target', 'release', 'lanepull.exe');
const PORT = Number(process.env.PORT || 4173);

const STATIC_ALLOWLIST = new Map([
  ['/', 'index.html'],
  ['/index.html', 'index.html'],
  ['/styles.css', 'styles.css'],
  ['/app.js', 'app.js'],
  ['/favicon.svg', 'favicon.svg'],
]);

const MIME = {
  '.html': 'text/html; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.exe': 'application/octet-stream',
};

const SECURITY_HEADERS = {
  'X-Content-Type-Options': 'nosniff',
  'X-Download-Options': 'noopen',
  'X-Frame-Options': 'DENY',
  'Referrer-Policy': 'no-referrer',
  'Permissions-Policy': 'camera=(), microphone=(), geolocation=()',
  'Cross-Origin-Resource-Policy': 'same-origin',
  'Cross-Origin-Opener-Policy': 'same-origin',
  'Content-Security-Policy':
    "default-src 'self'; style-src 'self' https://fonts.googleapis.com; font-src 'self' https://fonts.gstatic.com; img-src 'self' data:; script-src 'self'; object-src 'none'; base-uri 'self'; form-action 'none'; frame-ancestors 'none';",
};

function sendText(res, status, text) {
  if (res.headersSent) {
    res.end();
    return;
  }
  res.writeHead(status, { ...SECURITY_HEADERS, 'Content-Type': 'text/plain; charset=utf-8' });
  res.end(text);
}

function streamFile(res, filePath, options) {
  const stream = fs.createReadStream(filePath, options);
  stream.on('error', () => {
    if (!res.headersSent) {
      sendText(res, 500, 'File read error');
    } else {
      res.destroy();
    }
  });
  stream.pipe(res);
}

function resolveBinaryPath() {
  if (fs.existsSync(stagedExe)) return stagedExe;
  if (fs.existsSync(releaseExe)) return releaseExe;
  return null;
}

const server = http.createServer((req, res) => {
  if (req.method !== 'GET' && req.method !== 'HEAD') {
    sendText(res, 405, 'Method Not Allowed');
    return;
  }

  let urlPath;
  try {
    urlPath = decodeURIComponent((req.url || '/').split('?')[0]);
  } catch {
    sendText(res, 400, 'Bad Request');
    return;
  }

  if (urlPath.includes('\0')) {
    sendText(res, 400, 'Bad Request');
    return;
  }

  // Stream the real compiled Lanepull binary with full HTTP Range support
  if (urlPath === '/downloads/lanepull.exe') {
    const binPath = resolveBinaryPath();
    if (!binPath) {
      sendText(res, 404, 'lanepull.exe not built yet.');
      return;
    }
    let stat;
    try {
      stat = fs.statSync(binPath);
    } catch {
      sendText(res, 404, 'Binary unavailable');
      return;
    }
    const total = stat.size;
    const rangeHeader = req.headers.range;
    if (rangeHeader && /^bytes=\d*-\d*$/i.test(rangeHeader)) {
      const [rawStart, rawEnd] = rangeHeader.replace(/^bytes=/i, '').split('-');
      let start = rawStart === '' ? total - Number(rawEnd) : Number(rawStart);
      let end = rawEnd === '' ? total - 1 : Number(rawEnd);
      if (
        !Number.isFinite(start) ||
        !Number.isFinite(end) ||
        start < 0 ||
        end >= total ||
        start > end
      ) {
        res.writeHead(416, {
          ...SECURITY_HEADERS,
          'Content-Range': `bytes */${total}`,
        });
        res.end();
        return;
      }
      const chunkLen = end - start + 1;
      res.writeHead(206, {
        ...SECURITY_HEADERS,
        'Content-Type': 'application/octet-stream',
        'Content-Length': chunkLen,
        'Content-Range': `bytes ${start}-${end}/${total}`,
        'Content-Disposition': 'attachment; filename="lanepull.exe"',
        'Accept-Ranges': 'bytes',
      });
      if (req.method === 'HEAD') {
        res.end();
        return;
      }
      streamFile(res, binPath, { start, end });
      return;
    }

    res.writeHead(200, {
      ...SECURITY_HEADERS,
      'Content-Type': 'application/octet-stream',
      'Content-Length': total,
      'Content-Disposition': 'attachment; filename="lanepull.exe"',
      'Accept-Ranges': 'bytes',
    });
    if (req.method === 'HEAD') {
      res.end();
      return;
    }
    streamFile(res, binPath);
    return;
  }

  // Strict explicit static file allowlist + canonical realpath containment check
  const allowedRel = STATIC_ALLOWLIST.get(urlPath);
  if (!allowedRel) {
    sendText(res, 404, 'Not found');
    return;
  }

  let realTarget;
  try {
    realTarget = fs.realpathSync(path.resolve(rootReal, allowedRel));
  } catch {
    sendText(res, 404, 'Not found');
    return;
  }

  if (!realTarget.toLowerCase().startsWith(rootPrefix) || !fs.statSync(realTarget).isFile()) {
    sendText(res, 404, 'Not found');
    return;
  }

  const ext = path.extname(realTarget).toLowerCase();
  res.writeHead(200, {
    ...SECURITY_HEADERS,
    'Content-Type': MIME[ext] || 'application/octet-stream',
  });
  if (req.method === 'HEAD') {
    res.end();
    return;
  }
  streamFile(res, realTarget);
});

server.listen(PORT, '127.0.0.1', () => {
  console.log(`Lanepull website listening at http://127.0.0.1:${PORT}`);
});
