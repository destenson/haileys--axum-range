#!/usr/bin/env node
// Browser playback check for axum-range.
//
// Starts examples/media_server, opens a <video> element in Chromium and/or
// Google Chrome, and for each test file plays from the start, then seeks to
// several points and checks that playback resumes from each one. Every HTTP
// exchange for the media URL is recorded from the browser's side and checked
// for consistency (status, Content-Range and body length agree), and the
// server's own log of the same exchanges is saved alongside.
//
// Usage:
//   ./make-media.sh                     # once, needs ffmpeg with libx264
//   cargo build --example media_server
//   node run.js [--browsers chromium,chrome] [--headed]
//
// Exit status is non-zero if any scenario fails. A JSON report is written to
// browser-test/report.json.

const { chromium } = require('playwright');
const { spawn } = require('child_process');
const fs = require('fs');
const path = require('path');
const readline = require('readline');

const ROOT = path.resolve(__dirname, '..');
const MEDIA_DIR = path.join(__dirname, 'media');
const SERVER_BIN = path.join(ROOT, 'target', 'debug', 'examples', 'media_server');

const args = process.argv.slice(2);
const opt = (name, dflt) => {
  const i = args.indexOf(`--${name}`);
  return i >= 0 ? args[i + 1] : dflt;
};
const BROWSERS = opt('browsers', 'chromium,chrome').split(',');
const HEADED = args.includes('--headed');
const PORT = Number(opt('port', 3917));

// Each route is a different way production can wire the crate up.
const ROUTES = [
  { name: 'file', url: f => `/media/${f}` },
  { name: 'blocks-1MiB', url: f => `/blocks/1048576/${f}` },
];
const FILES = ['moov-end.mp4', 'faststart.mp4'];
const SEEKS = [10, 25, 3, 28.5, 15];

async function startServer() {
  if (!fs.existsSync(SERVER_BIN)) throw new Error(`build it first: cargo build --example media_server`);
  // The crate currently prints debug output; keep it out of the summary.
  const stderr = fs.openSync(path.join(__dirname, 'server-stderr.log'), 'w');
  const proc = spawn(SERVER_BIN, [MEDIA_DIR, String(PORT)], { stdio: ['ignore', 'pipe', stderr] });
  const log = [];
  const rl = readline.createInterface({ input: proc.stdout });
  await new Promise((resolve, reject) => {
    proc.on('exit', code => reject(new Error(`media_server exited with ${code}`)));
    rl.on('line', line => {
      try {
        const msg = JSON.parse(line);
        if (msg.listening) resolve();
        else log.push(msg);
      } catch {
        // non-JSON lines are the crate's own println! debug output
      }
    });
  });
  return { proc, log };
}

function launch(browser) {
  const base = { headless: !HEADED };
  if (browser === 'chrome') return chromium.launch({ ...base, channel: 'chrome' });
  return chromium.launch(base);
}

// Checks one browser-observed exchange for internal consistency. The body
// length is only checked for exchanges that completed; a cancelled one has its
// status and headers checked.
function checkExchange(x) {
  const problems = [];
  if (x.failure) problems.push(`request failed: ${x.failure}`);
  const req = /^bytes=(\d+)-(\d*)$/.exec(x.range || '');
  if (x.status === 206) {
    const m = /^bytes (\d+)-(\d+)\/(\d+)$/.exec(x.contentRange || '');
    if (!m) {
      problems.push(`206 without a valid Content-Range (${x.contentRange})`);
    } else {
      const [start, end, total] = [Number(m[1]), Number(m[2]), Number(m[3])];
      if (!(start <= end && end < total)) problems.push(`Content-Range ${x.contentRange} is out of bounds`);
      if (x.bodyLength != null && x.bodyLength !== end - start + 1)
        problems.push(`body is ${x.bodyLength} bytes but Content-Range ${x.contentRange} says ${end - start + 1}`);
      if (req && Number(req[1]) !== start) problems.push(`asked for ${x.range} but got ${x.contentRange}`);
      if (req && req[2] !== '' && end > Number(req[2])) problems.push(`asked for ${x.range} but got more: ${x.contentRange}`);
    }
  } else if (x.status === 200) {
    if (x.range && x.range !== 'bytes=0-') problems.push(`asked for ${x.range} but got a 200`);
  } else if (x.status != null) {
    problems.push(`unexpected status ${x.status}`);
  } else if (!x.cancelled && !x.failure) {
    problems.push('no response recorded');
  }
  return problems;
}

async function runScenario(browser, route, file) {
  const context = await browser.newContext();
  const page = await context.newPage();
  const mediaUrl = `http://127.0.0.1:${PORT}${route.url(file)}`;
  const exchanges = [];
  const pending = [];

  // Response headers are captured as soon as they arrive, so an exchange the
  // player later cancels (normal after a seek) is still checked.
  const byRequest = new Map();
  const record = req => {
    let x = byRequest.get(req);
    if (!x) {
      x = { range: req.headers()['range'] || null };
      byRequest.set(req, x);
      exchanges.push(x);
    }
    return x;
  };
  page.on('response', resp => {
    const req = resp.request();
    if (!req.url().startsWith(mediaUrl)) return;
    const x = record(req);
    pending.push(resp.allHeaders().then(rh => {
      x.status = resp.status();
      x.contentRange = rh['content-range'] || null;
      x.contentLength = rh['content-length'] || null;
    }));
  });
  page.on('requestfinished', req => {
    if (!req.url().startsWith(mediaUrl)) return;
    const x = record(req);
    pending.push(req.sizes().then(sz => { x.bodyLength = sz.responseBodySize; }).catch(() => {}));
  });
  page.on('requestfailed', req => {
    if (!req.url().startsWith(mediaUrl)) return;
    const x = record(req);
    const f = req.failure() && req.failure().errorText;
    if (f === 'net::ERR_ABORTED') x.cancelled = true;
    else x.failure = f;
  });

  const steps = [];
  let ok = true;
  const fail = msg => { ok = false; steps.push({ ok: false, msg }); };
  const pass = msg => steps.push({ ok: true, msg });

  try {
    await page.goto(`http://127.0.0.1:${PORT}/player?src=${encodeURIComponent(route.url(file))}`);
    const meta = await page.evaluate(() => new Promise(resolve => {
      const v = document.getElementById('v');
      const done = () => resolve({ duration: v.duration, w: v.videoWidth, h: v.videoHeight, error: v.error && v.error.message });
      if (v.readyState >= 1) done();
      v.addEventListener('loadedmetadata', done, { once: true });
      v.addEventListener('error', done, { once: true });
      setTimeout(() => resolve({ timeout: true, error: v.error && v.error.message }), 15000);
    }));
    if (meta.error || meta.timeout) throw new Error(`metadata did not load: ${JSON.stringify(meta)}`);
    if (Math.abs(meta.duration - 30) > 0.5 || meta.w !== 1280 || meta.h !== 720)
      fail(`metadata wrong: ${JSON.stringify(meta)}`);
    else pass(`metadata: ${meta.duration.toFixed(2)}s ${meta.w}x${meta.h}`);

    // Play from the start, then seek around. After each seek, playback has to
    // actually advance from the new position, with frames being decoded.
    const targets = [null, ...SEEKS];
    for (const t of targets) {
      const r = await page.evaluate(async (t) => {
        const v = document.getElementById('v');
        const q0 = v.getVideoPlaybackQuality().totalVideoFrames;
        if (t !== null) {
          const seeked = new Promise((res, rej) => {
            v.addEventListener('seeked', res, { once: true });
            setTimeout(() => rej(new Error('seeked timeout')), 15000);
          });
          v.currentTime = t;
          await seeked;
        }
        await Promise.race([
          v.play(),
          new Promise((_, rej) => setTimeout(() => rej(new Error('play() did not start within 15s')), 15000)),
        ]);
        const start = v.currentTime;
        const deadline = performance.now() + 15000;
        while (v.currentTime < start + 1.0 && performance.now() < deadline && !v.error) {
          await new Promise(r => setTimeout(r, 50));
        }
        v.pause();
        // Sample the frame to make sure something real was decoded.
        const c = document.createElement('canvas');
        c.width = 64; c.height = 36;
        const g = c.getContext('2d');
        g.drawImage(v, 0, 0, 64, 36);
        const px = g.getImageData(0, 0, 64, 36).data;
        let sum = 0, sq = 0;
        for (let i = 0; i < px.length; i += 4) { const y = px[i] + px[i + 1] + px[i + 2]; sum += y; sq += y * y; }
        const n = px.length / 4, mean = sum / n, variance = sq / n - mean * mean;
        return {
          target: t, start, end: v.currentTime,
          framesDecoded: v.getVideoPlaybackQuality().totalVideoFrames - q0,
          error: v.error && v.error.message, variance,
        };
      }, t);
      const label = t === null ? 'play from start' : `seek to ${t}s`;
      const advanced = r.end - r.start;
      if (r.error) fail(`${label}: media error ${r.error}`);
      else if (t !== null && Math.abs(r.start - t) > 1.5) fail(`${label}: landed at ${r.start.toFixed(2)}s`);
      else if (advanced < 0.9) fail(`${label}: playback stalled (advanced ${advanced.toFixed(2)}s)`);
      else if (r.framesDecoded < 10) fail(`${label}: only ${r.framesDecoded} frames decoded`);
      else if (r.variance < 100) fail(`${label}: frame looks blank (variance ${r.variance.toFixed(0)})`);
      else pass(`${label}: played ${r.start.toFixed(2)}s to ${r.end.toFixed(2)}s, ${r.framesDecoded} frames decoded`);
    }
  } catch (e) {
    fail(String(e.message || e));
  }

  await Promise.all(pending);
  await context.close();

  for (const x of exchanges) {
    for (const p of checkExchange(x)) fail(`exchange ${x.range || '(no Range)'}: ${p}`);
  }
  return { file, route: route.name, ok, steps, exchanges };
}

(async () => {
  for (const f of FILES) {
    if (!fs.existsSync(path.join(MEDIA_DIR, f))) {
      console.error(`missing ${f}; run ./make-media.sh first`);
      process.exit(2);
    }
  }
  const server = await startServer();
  const results = [];
  try {
    for (const name of BROWSERS) {
      const browser = await launch(name);
      const version = browser.version();
      const codecs = await (async () => {
        const p = await browser.newPage();
        const r = await p.evaluate(() => document.createElement('video').canPlayType('video/mp4; codecs="avc1.4D401F, mp4a.40.2"'));
        await p.close();
        return r;
      })();
      console.log(`\n== ${name} ${version} (${HEADED ? 'headed' : 'headless'}), H.264+AAC canPlayType: "${codecs}"`);
      for (const route of ROUTES) {
        for (const file of FILES) {
          const r = await runScenario(browser, route, file);
          r.browser = `${name} ${version}`;
          r.mode = HEADED ? 'headed' : 'headless';
          results.push(r);
          console.log(`${r.ok ? 'PASS' : 'FAIL'}  ${route.name.padEnd(12)} ${file}`);
          for (const s of r.steps) console.log(`      ${s.ok ? 'ok ' : 'BAD'} ${s.msg}`);
          const summary = r.exchanges.map(x => x.cancelled
            ? `${x.range || '-'} (cancelled)`
            : `${x.range || '-'} -> ${x.status} ${x.contentRange || ''}`.trim());
          console.log(`      requests: ${summary.join(' | ')}`);
        }
      }
      await browser.close();
    }
  } finally {
    server.proc.kill();
  }
  fs.writeFileSync(path.join(__dirname, 'report.json'), JSON.stringify({ results, serverLog: server.log }, null, 2));
  const failed = results.filter(r => !r.ok).length;
  console.log(`\n${results.length - failed}/${results.length} scenarios passed. Report: browser-test/report.json`);
  process.exit(failed ? 1 : 0);
})().catch(e => { console.error(e); process.exit(1); });
