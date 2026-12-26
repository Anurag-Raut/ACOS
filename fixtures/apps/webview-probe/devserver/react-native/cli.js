#!/usr/bin/env node
'use strict';

// Host-side counted-resource HTTP server for the webview-cache scenarios.
// It runs through the scenario `dev_server` step (same process contract as
// Metro: `cli.js start --port N --no-interactive`, readiness at /status).
// The real WebView provider loads these pages from Host Chromium, and every
// request for the W0 counted resources is counted server-side.

const http = require('http');
const https = require('https');
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const JS_MARKER = 'ACOS_W0_MARKER_JS_918273';
const CSS_MARKER = 'ACOS_W0_MARKER_CSS_918273';
const SVG_MARKER = 'ACOS_W0_MARKER_SVG_918273';
const DATA_MARKER = 'ACOS_W0_MARKER_DATA_918273';

const resources = {
  '/res/shared.js': {
    mime: 'application/javascript',
    cache: 'public, max-age=3600',
    etag: '"js-v1"',
    body: 'window.__jsMarker = "' + JS_MARKER + '";\n/* ' + 'J'.repeat(4096) + ' */\n',
  },
  '/res/shared.css': {
    mime: 'text/css',
    cache: 'public, max-age=3600',
    etag: '"css-v1"',
    body: '/* ' + CSS_MARKER + ' ' + 'C'.repeat(4096) + ' */\nbody { --acos-css: 42; }\n',
  },
  '/res/shared.svg': {
    mime: 'image/svg+xml',
    cache: 'public, max-age=3600',
    etag: '"svg-v1"',
    body:
      '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><!-- ' +
      SVG_MARKER + ' ' + 'S'.repeat(2048) +
      ' --><rect width="16" height="16" fill="#00aa55"/></svg>',
  },
  '/res/data.txt': {
    mime: 'text/plain',
    cache: 'public, max-age=3600',
    etag: '"data-v1"',
    body: DATA_MARKER + ':' + 'D'.repeat(4096),
  },
};

const PAGE = `<!doctype html>
<html>
<head>
<meta charset="utf-8">
<title>cache-probe</title>
<link rel="stylesheet" href="/res/shared.css">
<script src="/res/shared.js"></script>
</head>
<body>
<h1>cache page</h1>
<img id="im" src="/res/shared.svg" alt="probe">
<script>
window.__dataReady = fetch('/res/data.txt')
  .then(function (r) { return r.text(); })
  .then(function (t) { window.__dataPrefix = t.slice(0, 26); return true; });
</script>
</body>
</html>`;

const counts = Object.create(null);

function count(path) {
  counts[path] = (counts[path] || 0) + 1;
}

function send(res, status, type, headers, body) {
  const buf = Buffer.from(body);
  const all = Object.assign({
    'Content-Type': type,
    'Content-Length': String(buf.length),
  }, headers || {});
  res.writeHead(status, all);
  res.end(buf);
}

function parsePort(argv) {
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--port' && argv[i + 1]) {
      return Number(argv[i + 1]);
    }
  }
  return 18081;
}

const port = parsePort(process.argv.slice(2));
const server = http.createServer((req, res) => {
  const path = (req.url || '/').split('?')[0];
  if (path === '/status') {
    send(res, 200, 'text/plain', {}, 'packager-status:running');
    return;
  }
  if (path === '/__counts') {
    send(
      res,
      200,
      'application/json',
      { 'Cache-Control': 'no-store' },
      JSON.stringify(Object.assign({}, counts))
    );
    return;
  }
  if (path === '/cache-page') {
    send(res, 200, 'text/html; charset=utf-8', { 'Cache-Control': 'no-store' }, PAGE);
    return;
  }
  if (path === '/favicon.ico') {
    res.writeHead(204);
    res.end();
    return;
  }
  if (path === '/probe-icon.png') {
    count(path);
    const redPng = Buffer.from(
      'iVBORw0KGgoAAAANSUhEUgAAABAAAAAQCAYAAAAf8/9hAAAAH0lEQVR4nGP8z8DwnwEIwDiqgeG/EQ0Mo2EwDAAAG80C/6mN5g8AAAAASUVORK5CYII=',
      'base64'
    );
    send(res, 200, 'image/png', { 'Cache-Control': 'no-store' }, redPng);
    return;
  }
  if (path === '/icon-page') {
    send(
      res,
      200,
      'text/html; charset=utf-8',
      { 'Cache-Control': 'no-store' },
      '<!doctype html><head><title>Icons</title>'
        + '<link rel="icon" href="/probe-icon.png">'
        + '<link rel="apple-touch-icon" href="/apple-icon.png">'
        + '<link rel="apple-touch-icon-precomposed" href="/apple-pre.png">'
        + '</head><body>icon page ok</body>'
    );
    return;
  }
  if (path === '/no-icon') {
    send(
      res,
      200,
      'text/html; charset=utf-8',
      { 'Cache-Control': 'no-store' },
      '<!doctype html><head><title>Plain</title></head><body>plain page ok</body>'
    );
    return;
  }
  if (path === '/auth-secret') {
    const auth = req.headers.authorization || '';
    const expected = 'Basic ' + Buffer.from('ada:secret42').toString('base64');
    if (auth === expected) {
      send(res, 200, 'text/html; charset=utf-8', { 'Cache-Control': 'no-store' },
        '<!doctype html><title>Unlocked</title><body>secret ok ada</body>');
    } else {
      send(res, 401, 'text/html; charset=utf-8', {
        'WWW-Authenticate': 'Basic realm="Vault"',
        'Cache-Control': 'no-store',
      }, '<!doctype html><body>denied 401</body>');
    }
    return;
  }
  if (path === '/auth-cancel') {
    send(res, 401, 'text/html; charset=utf-8', {
      'WWW-Authenticate': 'Basic realm="Locked"',
      'Cache-Control': 'no-store',
    }, '<!doctype html><body>locked 401</body>');
    return;
  }
  const resource = resources[path];
  if (resource) {
    count(path);
    send(res, 200, resource.mime, {
      'Cache-Control': resource.cache,
      'ETag': resource.etag,
      'Access-Control-Allow-Origin': '*',
    }, resource.body);
    return;
  }
  count(path);
  send(res, 404, 'text/plain', { 'Cache-Control': 'no-store' }, 'not found');
});

server.listen(port, '127.0.0.1', () => {
  process.stderr.write(`webview-cache devserver listening on 127.0.0.1:${port}\n`);
});

let tlsServer = null;
try {
  const tlsDir = fs.mkdtempSync(path.join(process.cwd(), '.tls-'));
  const keyPath = path.join(tlsDir, 'key.pem');
  const certPath = path.join(tlsDir, 'cert.pem');
  try {
    execFileSync('openssl', [
      'req', '-x509', '-newkey', 'rsa:2048', '-nodes',
      '-keyout', keyPath, '-out', certPath,
      '-days', '1', '-subj', '/CN=acos-tls-probe.invalid',
    ], { stdio: 'ignore' });
    const key = fs.readFileSync(keyPath, 'utf8');
    const cert = fs.readFileSync(certPath, 'utf8');
    tlsServer = https.createServer({ key, cert }, (req, res) => {
      const reqPath = (req.url || '/').split('?')[0];
      if (reqPath === '/tls-ok') {
        send(res, 200, 'text/html; charset=utf-8', { 'Cache-Control': 'no-store' },
          '<!doctype html><title>TLS OK</title><body>tls secret ok</body>');
        return;
      }
      send(res, 200, 'text/html; charset=utf-8', { 'Cache-Control': 'no-store' },
        '<!doctype html><title>TLS Cancel</title><body>tls cancel body</body>');
    });
    tlsServer.listen(port + 1, '127.0.0.1', () => {
      process.stderr.write(`webview-cache tls server listening on 127.0.0.1:${port + 1}\n`);
    });
  } finally {
    fs.rmSync(tlsDir, { recursive: true, force: true });
  }
} catch (_) {
}

function stop() {
  if (tlsServer) {
    tlsServer.close();
  }
  server.close(() => process.exit(0));
  setTimeout(() => process.exit(0), 500).unref();
}

process.on('SIGTERM', stop);
process.on('SIGINT', stop);
