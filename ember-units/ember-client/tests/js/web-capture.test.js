// The capture of a page for a native app (SPEC FR-L41.1 (4), assets/web-window/capture.js), in a
// real browser engine: the system's WebKit on macOS, Chrome elsewhere.
//
//   node --test ember-units/ember-client/tests/js/web-capture.test.js
'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const DIR = path.join(__dirname, 'web-capture');
const PAGE = path.join(DIR, 'page.html');
const SCRIPT = path.join(__dirname, '..', '..', 'assets', 'web-window', 'capture.js');

function captured() {
  if (process.platform === 'darwin') {
    return execFileSync('osascript', ['-l', 'JavaScript', path.join(DIR, 'webkit.js'), PAGE, SCRIPT], { encoding: 'utf8' });
  }
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'web-capture-'));
  try {
    // Chrome prints the document after load, so the page ends by becoming the script's value.
    const end = `<script>addEventListener('load', async () => {
      await document.getElementById('made').decode();
      const value = (0, eval)(${JSON.stringify(fs.readFileSync(SCRIPT, 'utf8')).replaceAll('<', '\\u003c')});
      document.documentElement.innerHTML = '<body>captured:' + btoa(unescape(encodeURIComponent(value))) + ':end</body>';
    });</script>`;
    const page = path.join(dir, 'page.html');
    fs.writeFileSync(page, fs.readFileSync(PAGE, 'utf8').replace('</body></html>', `${end}</body></html>`));
    const out = execFileSync(
      process.env.CHROME || 'google-chrome',
      ['--headless', '--no-sandbox', '--disable-gpu', `--user-data-dir=${dir}/profile`, '--virtual-time-budget=5000', '--dump-dom', `file://${page}`],
      { encoding: 'utf8', stdio: ['ignore', 'pipe', 'ignore'], timeout: 60_000 },
    );
    return Buffer.from(out.match(/captured:(.*?):end/)[1], 'base64').toString('utf8');
  } finally {
    fs.rmSync(dir, { recursive: true, force: true, maxRetries: 5 });
  }
}

const { base, html } = JSON.parse(captured());

test('what scripts drew is in the capture', () => {
  assert.match(base, /page\.html$/);
  assert.match(html, /<td>서울<\/td><td>42<\/td>/);
  assert.match(html, /<svg width="10" height="10"><rect/);
  assert.match(html, /\.wide \{[^}]*width: 80px/);
  assert.match(html, /\.adopted \{[^}]*color: red/);
});

test('a canvas and a picture made by script become images', () => {
  const plot = html.match(/<img[^>]*id="plot"[^>]*>/)[0];
  assert.match(plot, /class="wide"/);
  assert.match(plot, /src="data:image\/png;base64,/);
  assert.match(plot, /width="80" height="40" alt="막대"/);
  assert.match(html.match(/<img[^>]*id="made"[^>]*>/)[0], /src="data:image\/png;base64,/);
  assert.doesNotMatch(html, /<canvas|blob:/);
});

test('nothing typed, hidden, stored or written in a script is in the capture', () => {
  assert.deepEqual(html.match(/SECRET[\w-]*/g), null);
  assert.match(html, /<textarea id="memo"><\/textarea>/);
  // The names of what the app loses stay, for the report.
  assert.match(html, /<body onload="">/);
  assert.match(html, /<script><\/script>/);
});

test('a shadow root is named and its content is not there', () => {
  assert.match(html, /<sales-card id="card"><template shadowrootmode="open"><\/template><\/sales-card>/);
  assert.doesNotMatch(html, /그림자 안/);
  assert.equal(html.match(/<template/g).length, 1);
});

test('the words on buttons and boxes stay', () => {
  assert.match(html, /<input type="submit" value="보내기">/);
  assert.match(html, /<input type="checkbox" value="weekly" checked="">/);
});
