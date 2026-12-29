// SPDX-License-Identifier: MIT
// Browser checks for the landing page in web/, run by .github/workflows/pages.yml.
//
//   node .github/pages/check.cjs [SHOTS_DIR]
//
// Serves web/ at the root the way GitHub Pages does (404.html for any missing
// path) and checks, in Chromium:
//   - no console errors, CSP violations or failed requests, also from file://;
//   - axe-core finds no WCAG 2.2 A/AA violation, in the light and dark themes;
//   - both download buttons, the cover's and the last section's, offer the
//     right file for each system, and the cover's then explains the first run;
//   - the cover's simulation gets to its end and starts again;
//   - an enlarged screenshot and its close button fit in a laptop's window,
//     and a page in the dark theme prints in the light one;
//   - a menu shuts when the keyboard moves on from it;
//   - the page restored by the browser's back button has its menu shut and the
//     theme last chosen;
//   - with a script blocked, with fonts that never arrive or without storage the
//     page still works;
//   - on a phone (320 and 390 px) the page fits across, every control is 44 px
//     tall and the command blocks wrap;
//   - without JavaScript every download is listed and the hero links to them:
//     the app from the latest release, the CLI (deprecated) from v1.3.0;
//   - the 404 page loads its styles from a missing path at any depth.
// Then saves screenshots (desktop and phone, light, dark and reduced motion)
// to SHOTS_DIR for a person to look at; they never fail the run.
'use strict';

const http = require('http');
const fs = require('fs');
const path = require('path');
const { chromium } = require('playwright');
const { AxeBuilder } = require('@axe-core/playwright');

const WEB = path.resolve(__dirname, '..', '..', 'web');
const SHOTS = process.argv[2];
const REL = 'https://github.com/dsancalm/xfdefrag/releases/latest/download/';
// v1.3.0 is the last release with the CLI: its links stay pinned to it.
// shortcut: the program for Windows is only in a pre-release; use REL for it too once v1.9.0 is final
const appUrl = (f) => (f.endsWith('.exe') ? 'https://github.com/dsancalm/xfdefrag/releases/download/v1.9.0/' : REL) + f;
const CLI_REL = 'https://github.com/dsancalm/xfdefrag/releases/download/v1.3.0/';
const TYPES = { '.html': 'text/html; charset=utf-8', '.css': 'text/css', '.js': 'text/javascript', '.svg': 'image/svg+xml',
  '.png': 'image/png', '.webp': 'image/webp', '.avif': 'image/avif', '.woff2': 'font/woff2', '.json': 'application/json',
  '.txt': 'text/plain', '.xml': 'application/xml', '.py': 'text/plain' };

let failures = 0;
function fail(msg) { failures++; console.log('FAIL ' + msg); }
function ok(msg) { console.log('ok   ' + msg); }

function serve() {
  const server = http.createServer((req, res) => {
    let p = decodeURIComponent(new URL(req.url, 'http://x').pathname);
    p = path.join(WEB, p);
    if (!p.startsWith(WEB)) { res.writeHead(403); return res.end(); }
    if (fs.existsSync(p) && fs.statSync(p).isDirectory()) p = path.join(p, 'index.html');
    let status = 200;
    if (!fs.existsSync(p)) { status = 404; p = path.join(WEB, '404.html'); }
    res.writeHead(status, { 'Content-Type': TYPES[path.extname(p)] || 'application/octet-stream' });
    fs.createReadStream(p).pipe(res);
  });
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)));
}

// Loads a page and reports console errors, CSP violations and failed requests.
// From file:// Chromium refuses web fonts (their origin is null), so the page
// falls back to system fonts there: those errors alone are expected.
async function load(context, url, label) {
  const page = await context.newPage();
  const problems = [];
  const fromDisk = url.startsWith('file:');
  const expected = (text) => fromDisk && /\.woff2\b|^Access to font/.test(text);
  page.on('console', (m) => {
    if (m.type() !== 'error' || expected(m.text() + ' ' + m.location().url)) return;
    // The 404 page itself is served with status 404, as GitHub Pages does.
    if (m.location().url === url && /status of 404/.test(m.text())) return;
    problems.push('console: ' + m.text());
  });
  page.on('pageerror', (e) => problems.push('exception: ' + e.message));
  page.on('requestfailed', (r) => { if (!expected(r.url())) problems.push('request failed: ' + r.url()); });
  page.on('response', (r) => {
    if (r.status() >= 400 && r.url() !== url) problems.push('HTTP ' + r.status() + ': ' + r.url());
  });
  await page.goto(url, { waitUntil: 'networkidle' });
  await page.evaluate(() => document.fonts.ready);
  if (problems.length) fail(label + ':\n  ' + problems.join('\n  '));
  else ok(label + ': loads cleanly');
  return page;
}

// Systems the download button must recognise. `uad` replaces
// navigator.userAgentData (null removes it, as in Firefox and Safari).
const UA = {
  mac: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
  linuxChrome: 'Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
  linuxFirefoxArm: 'Mozilla/5.0 (X11; Linux aarch64; rv:133.0) Gecko/20100101 Firefox/133.0',
  linuxFirefoxArm32: 'Mozilla/5.0 (X11; Linux armv7l; rv:133.0) Gecko/20100101 Firefox/133.0',
  linuxFirefox: 'Mozilla/5.0 (X11; Linux x86_64; rv:133.0) Gecko/20100101 Firefox/133.0',
  windows: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
  windowsFirefox: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0',
  android: 'Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Mobile Safari/537.36',
  iphone: 'Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Mobile/15E148 Safari/604.1',
  ipad: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 Safari/605.1.15',
  chromeos: 'Mozilla/5.0 (X11; CrOS x86_64 14541.0.0) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36',
};
const CASES = [
  { name: 'macOS', ua: UA.mac, uad: { platform: 'macOS', arch: 'arm', bits: '64' }, platform: 'MacIntel', file: 'xfdefrag-gui-macos-universal.dmg' },
  { name: 'Linux x86_64 (Chrome)', ua: UA.linuxChrome, uad: { platform: 'Linux', arch: 'x86', bits: '64' }, platform: 'Linux x86_64', file: 'xfdefrag-gui-linux-x86_64.AppImage', hint: false },
  { name: 'Linux ARM (Chrome, client hints)', ua: UA.linuxChrome, uad: { platform: 'Linux', arch: 'arm', bits: '64' }, platform: 'Linux x86_64', file: 'xfdefrag-gui-linux-arm64.AppImage', hint: false },
  { name: 'Linux ARM (Firefox)', ua: UA.linuxFirefoxArm, uad: null, platform: 'Linux aarch64', file: 'xfdefrag-gui-linux-arm64.AppImage', hint: false },
  { name: 'Linux, architecture unknown (Firefox)', ua: UA.linuxFirefox, uad: null, platform: 'Linux x86_64', file: 'xfdefrag-gui-linux-x86_64.AppImage', hint: true },
  { name: 'Linux 32-bit ARM (Firefox)', ua: UA.linuxFirefoxArm32, uad: null, platform: 'Linux armv7l', file: null, note: 'no-build' },
  { name: 'Linux RISC-V (Firefox)', ua: UA.linuxFirefox.replace('x86_64', 'riscv64'), uad: null, platform: 'Linux riscv64', file: null, note: 'no-build' },
  { name: 'Safari on a Mac', ua: UA.ipad, uad: null, platform: 'MacIntel', file: 'xfdefrag-gui-macos-universal.dmg' },
  { name: 'Windows', ua: UA.windows, uad: { platform: 'Windows', arch: 'x86', bits: '64' }, platform: 'Win32', file: 'xfdefrag-gui-windows-x86_64.exe', hint: false },
  { name: 'Windows (Firefox)', ua: UA.windowsFirefox, uad: null, platform: 'Win32', file: 'xfdefrag-gui-windows-x86_64.exe', hint: false },
  { name: 'Windows 32-bit (Chrome)', ua: UA.windows, uad: { platform: 'Windows', arch: 'x86', bits: '32' }, platform: 'Win32', file: null, note: 'no-build' },
  { name: 'Windows 32-bit (Firefox)', ua: UA.windowsFirefox.replace('Win64; x64; ', ''), uad: null, platform: 'Win32', file: null, note: 'no-build' },
  { name: 'Android', ua: UA.android, uad: { platform: 'Android', arch: 'arm', bits: '64' }, platform: 'Linux armv81', file: null },
  { name: 'iPhone', ua: UA.iphone, uad: null, platform: 'iPhone', file: null, touch: 5 },
  { name: 'iPad (desktop site)', ua: UA.ipad, uad: null, platform: 'MacIntel', file: null, touch: 5 },
  { name: 'ChromeOS', ua: UA.chromeos, uad: { platform: 'Chrome OS', arch: 'x86', bits: '64' }, platform: 'Linux x86_64', file: null },
];

async function downloads(browser, base) {
  for (const c of CASES) {
    const context = await browser.newContext({ userAgent: c.ua });
    await context.addInitScript((c) => {
      Object.defineProperty(Navigator.prototype, 'platform', { get: () => c.platform });
      Object.defineProperty(Navigator.prototype, 'maxTouchPoints', { get: () => c.touch || 0 });
      const uad = c.uad && {
        platform: c.uad.platform, mobile: false, brands: [],
        getHighEntropyValues: () => Promise.resolve({ architecture: c.uad.arch, bitness: c.uad.bits, platform: c.uad.platform }),
      };
      Object.defineProperty(Navigator.prototype, 'userAgentData', { get: () => uad || undefined });
    }, c);
    const page = await context.newPage();
    await page.goto(base, { waitUntil: 'networkidle' });
    await page.waitForFunction(() => !!document.querySelector('[data-get] .get-links, [data-get] .get-note'));
    const got = await page.evaluate(() => ({
      cover: document.querySelector('.hero [data-get] .btn').getAttribute('href'),
      words: document.querySelector('.hero [data-get] .btn').textContent.trim(),
      coverHint: !!document.querySelector('#get-hint a'),
      href: document.querySelector('.dl-primary .btn').getAttribute('href'),
      hint: !!document.querySelector('[data-get] .get-note a'),
      mine: Array.from(document.querySelectorAll('#archivos tr.mine')).map((r) => r.dataset.os),
      note: (document.querySelector('[data-get] [data-note]') || {}).dataset?.note,
    }));
    const want = c.file ? appUrl(c.file) : '#archivos';
    const system = !c.file ? 'Ver las descargas' : c.file.endsWith('.dmg') ? 'Descargar para macOS' : c.file.endsWith('.exe') ? 'Descargar para Windows' : 'Descargar para Linux';
    if (got.href !== want) fail(`download for ${c.name}: ${got.href}, expected ${want}`);
    else if (got.cover !== (c.file ? want : '#descargar')) fail(`download for ${c.name} on the cover: ${got.cover}`);
    else if (!got.words.startsWith(system)) fail(`download for ${c.name} on the cover: says "${got.words}", expected "${system}"`);
    else if (got.coverHint !== !!c.hint) fail(`download for ${c.name} on the cover: ARM hint ${got.coverHint ? 'shown' : 'missing'}`);
    else if (c.hint !== undefined && got.hint !== c.hint) fail(`download for ${c.name}: ARM hint ${got.hint ? 'shown' : 'missing'}`);
    else if (c.note && got.note !== c.note) fail(`download for ${c.name}: note ${got.note}, expected ${c.note}`);
    else if (!c.file && got.mine.length) fail(`download for ${c.name}: marks ${got.mine} as the visitor's system`);
    else ok(`download for ${c.name}: ${c.file || 'all downloads'}${got.hint ? ' (with the ARM hint)' : ''}`);
    if (c.file) {
      await page.evaluate(() => document.querySelector('.hero [data-get] .btn').addEventListener('click', (e) => e.preventDefault()));
      await page.click('.hero [data-get] .btn');
      const to = await page.evaluate(() => { const a = document.querySelector('#get-hint a[href^="#"]'); return !!a && !!document.querySelector(a.hash); });
      if (to) ok(`${c.name}: the cover explains the first run after the download`); else fail(`${c.name}: no first-run link on the cover after the download`);
    }
    await context.close();
  }
}

// Under reduced motion the simulation shows its end with one press.
async function cover(browser, pages) {
  for (const [lang, url] of pages) {
    const context = await browser.newContext({ reducedMotion: 'reduce' });
    const page = await context.newPage();
    await page.goto(url, { waitUntil: 'networkidle' });
    await page.evaluate(() => document.fonts.ready);
    const label = () => page.evaluate(() => document.querySelector('#simulate').innerText.trim());
    const said = [await label()];
    for (let i = 0; i < 2; i++) { await page.click('#simulate'); said.push(await label()); }
    const status = await page.evaluate(() => document.querySelector('#demo-status').textContent);
    if (said[0] === said[1] || said[0] !== said[2] || !status) fail(`${lang}: simulation: ${said.join(' > ')}, "${status}"`);
    else ok(`${lang}: the simulation ends and starts again`);
    await context.close();
  }
}

// On a low window (a laptop) the close button must not end up over the
// screenshot, and light text on white paper cannot be read.
async function viewer(browser, base) {
  const context = await browser.newContext({ viewport: { width: 1366, height: 650 }, colorScheme: 'dark', reducedMotion: 'reduce' });
  const page = await context.newPage();
  await page.goto(base, { waitUntil: 'networkidle' });
  await page.click('.zoom');
  const got = await page.evaluate(() => {
    const box = (s) => document.querySelector('.viewer ' + s).getBoundingClientRect();
    const print = (e) => { dispatchEvent(new Event(e)); return document.documentElement.classList.contains('dark'); };
    return { image: box('img').bottom, close: box('.close').top, end: box('.close').bottom, dark: [print('beforeprint'), print('afterprint')] };
  });
  if (got.close < got.image || got.end > 650) fail(`enlarged screenshot: ends at ${got.image}px, its close button is at ${got.close}px`);
  else ok('an enlarged screenshot fits, with its close button under it');
  if (got.dark[0] || !got.dark[1]) fail(`printing in the dark theme: ${got.dark}`); else ok('the dark theme prints in the light one');
  await context.close();
}

// Back from the other language the browser may show the page as it was left:
// its menu has to be shut, and the theme be the one chosen meanwhile.
async function comeBack(browser, base) {
  const context = await browser.newContext({ colorScheme: 'light' });
  const page = await context.newPage();
  await page.goto(base, { waitUntil: 'networkidle' });
  await page.focus('.languages summary');
  await page.keyboard.press('Enter');
  await page.waitForTimeout(300);
  for (let i = 0; i < 3; i++) await page.keyboard.press('Tab');
  if (await page.evaluate(() => document.activeElement.id !== 'theme' || document.querySelector('.languages').open)) fail('the language menu stays open behind the keyboard');
  else ok('a menu shuts when the keyboard moves on');
  await page.click('.languages summary');
  const got = await page.evaluate(() => {
    localStorage.setItem('xfdefrag-tema', 'oscuro');
    dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    return { open: document.querySelector('.languages').open, dark: document.documentElement.classList.contains('dark') };
  });
  if (got.open || !got.dark) fail(`coming back from the other language: ${JSON.stringify(got)}`);
  else ok('coming back from the other language: menu shut, theme up to date');
  await context.close();
}

// What can go wrong on the way: a script that a blocker stops must leave no dead
// button, the map must not wait for the fonts, and without storage the theme
// chosen by hand reaches the screenshots too.
async function trouble(browser, base) {
  const open = async (block, how) => {
    const page = await (await browser.newContext({ colorScheme: 'light' })).newPage();
    if (block) await page.route(block, how);
    else await page.addInitScript(() => Object.defineProperty(window, 'localStorage', { get() { throw new Error('blocked'); } }));
    await page.goto(base, { waitUntil: 'domcontentloaded' });
    return page;
  };
  for (const script of ['main.js', 'clustermap.js']) {
    const page = await open('**/' + script, (route) => route.abort());
    const dead = await page.evaluate(() => ['#simulate', '#theme', '.copy'].filter((s) => document.querySelector(s).offsetParent));
    if (dead.length) fail(`${script} blocked: still shows ${dead}`); else ok(`${script} blocked: no dead buttons`);
  }
  let page = await open('**/*.woff2', () => {});
  if (await page.evaluate(() => document.querySelector('#demo canvas').width === 300)) fail('fonts that never arrive: no map on the cover');
  else ok('fonts that never arrive: the map is drawn');
  page = await open();
  await page.click('#theme');
  const media = await page.waitForFunction(() => document.documentElement.classList.contains('dark') && document.querySelector('picture[data-themed] source').media).then((m) => m.jsonValue());
  if (media !== 'all') fail(`without storage: the dark theme leaves the screenshots on "${media}"`); else ok('without storage: the theme reaches the screenshots');
}

// A phone is not a narrow desktop: the page has to fit across, every control
// outside running text to be 44 px tall (a thumb, not a cursor), and a command
// to read inside its block instead of scrolling off the edge.
const CONTROLS = {
  '.nav a': 'section link', '.tool': 'header control', '.foot ul a': 'footer link',
  '.files a': 'download link', '.get-links a': 'secondary download', '.sums a': 'checksum link',
  '.copy': 'copy button',
};

async function fit(browser, base) {
  for (const [lang, url] of [['es', base], ['en', base + 'en/']]) {
    for (const width of [320, 390]) {
      const context = await browser.newContext({ viewport: { width, height: 844 }, hasTouch: true, isMobile: true });
      const page = await context.newPage();
      await page.goto(url, { waitUntil: 'networkidle' });
      await page.evaluate(() => document.fonts.ready);
      const got = await page.evaluate(({ CONTROLS, width }) => {
        const small = [];
        for (const sel of Object.keys(CONTROLS)) {
          document.querySelectorAll(sel).forEach((el) => {
            if (!el.offsetParent) return;
            const box = el.getBoundingClientRect();
            if (box.height < 43.5) small.push(`${CONTROLS[sel]} ${Math.round(box.height)}px`);
          });
        }
        return {
          // Not innerWidth: on a phone it grows with what sticks out.
          wide: document.documentElement.scrollWidth - width,
          small: [...new Set(small)],
          code: Array.from(document.querySelectorAll('.code pre')).filter((p) => p.scrollWidth > p.clientWidth).length,
        };
      }, { CONTROLS, width });
      if (got.wide > 0) fail(`${lang} at ${width}px: the page is ${got.wide}px wider than the screen`);
      else if (got.small.length) fail(`${lang} at ${width}px: controls under 44px: ${got.small.join(', ')}`);
      else if (got.code) fail(`${lang} at ${width}px: ${got.code} block(s) of commands scroll sideways`);
      else ok(`${lang} at ${width}px: fits, controls 44px tall, commands wrap`);
      await context.close();
    }
  }
}

async function main() {
  const server = await serve();
  const base = `http://127.0.0.1:${server.address().port}/`;
  const browser = await chromium.launch();
  const pages = [['es', base], ['en', base + 'en/']];

  // Clean loads, over HTTP and from disk.
  for (const [lang, url] of pages) {
    const context = await browser.newContext();
    await load(context, url, `${lang} page`);
    await context.close();
  }
  for (const file of ['index.html', 'en/index.html']) {
    const context = await browser.newContext();
    await load(context, 'file://' + path.join(WEB, file), `${file} from disk`);
    await context.close();
  }

  // 404 page, from a missing path two levels down.
  {
    const context = await browser.newContext();
    const page = await load(context, base + 'no/such/page', '404 page');
    const styled = await page.evaluate(() => getComputedStyle(document.body).fontFamily.includes('Atkinson'));
    if (!styled) fail('404 page: site.css did not load'); else ok('404 page: styled');
    await context.close();
  }

  // Accessibility.
  for (const [lang, url] of pages) {
    for (const scheme of ['light', 'dark']) {
      const context = await browser.newContext({ colorScheme: scheme, reducedMotion: 'reduce' });
      const page = await context.newPage();
      await page.goto(url, { waitUntil: 'networkidle' });
      await page.evaluate(() => document.fonts.ready);
      const result = await new AxeBuilder({ page }).withTags(['wcag2a', 'wcag2aa', 'wcag21a', 'wcag21aa', 'wcag22aa']).analyze();
      if (result.violations.length) {
        fail(`axe ${lang} ${scheme}:\n  ` + result.violations.map((v) =>
          `${v.id}: ${v.help} (${v.nodes.map((n) => n.target.join(' ')).slice(0, 4).join(', ')})`).join('\n  '));
      } else ok(`axe ${lang} ${scheme}: no violations`);
      await context.close();
    }
  }

  await downloads(browser, base);
  await cover(browser, pages);
  await viewer(browser, base);
  await comeBack(browser, base);
  await trouble(browser, base);
  await fit(browser, base);

  // Without JavaScript.
  for (const [lang, url] of pages) {
    const context = await browser.newContext({ javaScriptEnabled: false });
    const page = await context.newPage();
    await page.goto(url, { waitUntil: 'networkidle' });
    const got = await page.evaluate(() => {
      const links = (sel) => Array.from(document.querySelectorAll(sel)).filter((a) => a.offsetParent).map((a) => a.href);
      return { hero: document.querySelector('.hero [data-get] .btn').getAttribute('href'), app: links('#archivos a'), cli: links('#cli-archivos a') };
    });
    const app = ['xfdefrag-gui-windows-x86_64.exe', 'xfdefrag-gui-macos-universal.dmg', 'xfdefrag-gui-linux-x86_64.AppImage', 'xfdefrag-gui-linux-arm64.AppImage'].map(appUrl);
    const cli = ['xfdefrag-macos-universal.tar.gz', 'xfdefrag-linux-x86_64.tar.gz', 'xfdefrag-linux-arm64.tar.gz'].map((f) => CLI_REL + f);
    if (got.hero !== '#descargar' || app.some((u) => !got.app.includes(u)) || cli.some((u) => !got.cli.includes(u))) {
      fail(`${lang} without JavaScript: ${JSON.stringify(got)}`);
    } else ok(`${lang} without JavaScript: the ${app.length} app downloads and the ${cli.length} CLI ones of v1.3.0 listed`);
    await context.close();
  }

  // Screenshots for review.
  if (SHOTS) {
    fs.mkdirSync(SHOTS, { recursive: true });
    const views = [['desktop', { width: 1440, height: 900 }], ['phone', { width: 390, height: 844 }]];
    for (const [lang, url] of pages) {
      for (const [name, viewport] of views) {
        for (const [mode, opts] of [['light', { colorScheme: 'light' }], ['dark', { colorScheme: 'dark' }], ['reduced', { reducedMotion: 'reduce' }]]) {
          const context = await browser.newContext({ viewport, deviceScaleFactor: 1, ...opts });
          const page = await context.newPage();
          await page.goto(url, { waitUntil: 'networkidle' });
          await page.evaluate(() => document.fonts.ready);
          // Scroll through once so lazy images load, then back to the top.
          await page.evaluate(async () => {
            for (let y = 0; y < document.body.scrollHeight; y += innerHeight / 2) { scrollTo(0, y); await new Promise((r) => setTimeout(r, 120)); }
            scrollTo(0, 0);
          });
          await page.waitForTimeout(mode === 'reduced' ? 500 : 8000);
          await page.screenshot({ path: path.join(SHOTS, `${lang}-${name}-${mode}.png`), fullPage: true });
          await context.close();
        }
      }
    }
    ok('screenshots saved to ' + SHOTS);
  }

  await browser.close();
  server.close();
  if (failures) { console.log(`\n${failures} check(s) failed`); process.exit(1); }
  console.log('\nall checks passed');
}

main().catch((e) => { console.error(e); process.exit(1); });
