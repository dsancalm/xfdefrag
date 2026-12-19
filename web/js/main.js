// SPDX-License-Identifier: MIT
// Theme switch, language strip, download button for the visitor's system,
// header that steps aside, steps list, copy buttons, screenshot viewer and
// chart bars. The page works without it: every download is already listed in
// the HTML.
(function () {
  'use strict';

  var root = document.documentElement;
  var lang = root.lang;

  function store(key, value) {
    try {
      if (value === undefined) return localStorage.getItem(key);
      localStorage.setItem(key, value);
    } catch (e) { /* storage blocked: the choice lasts for this page only */ }
    return null;
  }

  // ------------------------------------------------------------------ theme

  var themeButton = document.getElementById('theme');
  var systemDark = matchMedia('(prefers-color-scheme: dark)');

  // <picture data-themed> has dark <source>s with a prefers-color-scheme
  // query; when the visitor picks a theme by hand, force them on or off.
  function syncTheme() {
    var dark = root.classList.contains('dark');
    var saved = store('xfdefrag-tema');
    document.querySelectorAll('picture[data-themed] source[media]').forEach(function (s) {
      s.media = saved ? (dark ? 'all' : 'not all') : '(prefers-color-scheme: dark)';
    });
    if (themeButton) themeButton.setAttribute('aria-label', themeButton.dataset[dark ? 'labelLight' : 'labelDark']);
  }

  var reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
  if (themeButton) {
    themeButton.addEventListener('click', function () {
      var dark = !root.classList.contains('dark');
      var apply = function () {
        root.classList.toggle('dark', dark);
        store('xfdefrag-tema', dark ? 'oscuro' : 'claro');
        syncTheme();
      };
      // The other theme cross-fades in, header and all, where the browser has
      // view transitions; elsewhere the change is immediate, as before.
      if (document.startViewTransition && !reducedMotion.matches) {
        try { document.startViewTransition(apply); return; } catch (e) { /* fall through */ }
      }
      apply();
    });
  }
  var onSystemTheme = function (e) {
    if (store('xfdefrag-tema')) return;
    root.classList.toggle('dark', e.matches);
    syncTheme();
  };
  // Safari 13 and older only have addListener.
  if (systemDark.addEventListener) systemDark.addEventListener('change', onSystemTheme);
  else systemDark.addListener(onSystemTheme);
  syncTheme();

  // --------------------------------------------------------- language strip
  // No automatic redirect: a strip offers the other language when the
  // browser's own languages suggest it.

  var strip = document.getElementById('lang-strip');
  if (strip && !store('xfdefrag-idioma-visto')) {
    var langs = navigator.languages && navigator.languages.length ? navigator.languages : [navigator.language || ''];
    var wantsEs = /^es\b/i.test(langs[0]);
    var anyEs = langs.some(function (l) { return /^es\b/i.test(l); });
    if (lang === 'es' ? !anyEs : wantsEs) strip.hidden = false;
    document.getElementById('lang-close').addEventListener('click', function () {
      strip.hidden = true;
      store('xfdefrag-idioma-visto', '1');
    });
  }

  // --------------------------------------------------------------- download

  // Resolves to mac, linux-x64, linux-arm64, linux-other (no build for that
  // processor) or other. Firefox names the architecture in the user agent;
  // Chromium's reduced user agent always says x86_64, and only User-Agent
  // Client Hints tell the real one. `sure` is false when a Linux machine
  // could be ARM but the browser does not say.
  function detect() {
    var ua = navigator.userAgent || '';
    var uad = navigator.userAgentData;
    var platform = (uad && uad.platform) || navigator.platform || '';
    var result = function (os, sure) { return Promise.resolve({ os: os, sure: sure !== false }); };

    if (/Android/i.test(ua) || platform === 'Android') return result('other');
    if (/iPhone|iPad|iPod/.test(ua)) return result('other');
    if (/Macintosh/.test(ua) && navigator.maxTouchPoints > 1) return result('other'); // iPad asking for the desktop site
    if (/CrOS/.test(ua) || /Chrome ?OS/i.test(platform)) return result('other');
    if (/Mac/.test(platform) || /Macintosh/.test(ua)) return result('mac');
    if (!/Linux/i.test(platform) && !/Linux/.test(ua)) return result('other');

    var hint = ua + ' ' + (navigator.platform || '');
    if (/armv[67]|armv8l|armhf|\bi[3-6]86\b/i.test(hint) && !/x86_64|aarch64/i.test(hint)) return result('linux-other'); // 32-bit: no build
    if (/aarch64|arm64|armv8/i.test(hint)) return result('linux-arm64');
    if (uad && uad.getHighEntropyValues) {
      return uad.getHighEntropyValues(['architecture', 'bitness']).then(function (v) {
        if (v.bitness === '32') return { os: 'linux-other', sure: true };
        if (v.architecture === 'arm') return { os: 'linux-arm64', sure: true };
        if (v.architecture === 'x86') return { os: 'linux-x64', sure: true };
        return { os: 'linux-x64', sure: false };
      }, function () { return { os: 'linux-x64', sure: false }; });
    }
    return result('linux-x64', false);
  }

  detect().then(function (found) {
    var tpl = document.getElementById('get-' + found.os);
    var hint = !found.sure && found.os === 'linux-x64' ? document.getElementById('get-arm-hint') : null;
    document.querySelectorAll('[data-get]').forEach(function (box) {
      if (!tpl) return;
      box.textContent = '';
      box.appendChild(tpl.content.cloneNode(true));
      if (hint) box.appendChild(hint.content.cloneNode(true));
    });
    var row = document.querySelector('#archivos tr[data-os="' + found.os + '"]');
    if (row) row.classList.add('mine');
  });

  // ------------------------------------------------------------------ header
  // Hidden while the reader scrolls down, back on the first scroll up, and
  // always there while something in it has the focus.

  var header = document.querySelector('.top');
  if (header) {
    var lastY = window.scrollY, ticking = false;
    window.addEventListener('scroll', function () {
      if (ticking) return;
      ticking = true;
      requestAnimationFrame(function () {
        var y = window.scrollY;
        if (Math.abs(y - lastY) > 4) {
          header.classList.toggle('away', y > lastY && y > 320 && !header.contains(document.activeElement));
          lastY = y;
        }
        ticking = false;
      });
    }, { passive: true });
    header.addEventListener('focusin', function () { header.classList.remove('away'); });
  }

  // -------------------------------------------------------------- steps list
  // The list next to "how it works" marks the step whose screen is in the
  // middle of the window.

  var stepLinks = document.querySelectorAll('.work-index a');
  if (stepLinks.length && 'IntersectionObserver' in window) {
    var mark = function (id) {
      stepLinks.forEach(function (a) {
        if (a.hash === '#' + id) a.setAttribute('aria-current', 'step');
        else a.removeAttribute('aria-current');
      });
    };
    mark(stepLinks[0].hash.slice(1));
    var steps = new IntersectionObserver(function (entries) {
      entries.forEach(function (e) { if (e.isIntersecting) mark(e.target.id); });
    }, { rootMargin: '-45% 0px -45% 0px' });
    stepLinks.forEach(function (a) {
      var step = document.getElementById(a.hash.slice(1));
      if (step) steps.observe(step);
    });
  }

  // ------------------------------------------------------------ copy buttons

  // A changed aria-label is not always read out, so the result also goes to
  // a live region.
  var status = document.getElementById('copy-status');
  document.querySelectorAll('.copy').forEach(function (button) {
    var label = button.getAttribute('aria-label');
    button.addEventListener('click', function () {
      var text = button.parentNode.querySelector('pre').textContent;
      var done = function () {
        button.classList.add('ok');
        button.setAttribute('aria-label', button.dataset.done);
        if (status) status.textContent = button.dataset.done;
        setTimeout(function () {
          button.classList.remove('ok');
          button.setAttribute('aria-label', label);
          if (status) status.textContent = '';
        }, 1800);
      };
      if (navigator.clipboard && window.isSecureContext) {
        navigator.clipboard.writeText(text).then(done, function () { selectText(button); });
      } else {
        selectText(button);
      }
    });
  });

  // Without the clipboard API (a page opened from disk), select the commands
  // so that Ctrl-C / Cmd-C copies them.
  function selectText(button) {
    var range = document.createRange();
    range.selectNodeContents(button.parentNode.querySelector('pre'));
    var sel = getSelection();
    sel.removeAllRanges();
    sel.addRange(range);
  }

  // -------------------------------------------------------- screenshot viewer

  var viewer = document.getElementById('viewer');
  if (viewer && typeof viewer.showModal === 'function') {
    var holder = viewer.querySelector('.viewer-img');
    var caption = viewer.querySelector('figcaption');
    document.querySelectorAll('.zoom').forEach(function (link) {
      link.addEventListener('click', function (e) {
        if (e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey) return;
        e.preventDefault();
        var picture = document.createElement('picture');
        ['avif', 'webp'].forEach(function (type) {
          var s = document.createElement('source');
          s.type = 'image/' + type;
          s.srcset = link.dataset.big + '.' + type;
          picture.appendChild(s);
        });
        var img = document.createElement('img');
        img.src = link.getAttribute('href');
        img.alt = link.querySelector('img').alt;
        img.width = 2080;
        img.height = 1360;
        picture.appendChild(img);
        holder.replaceChildren(picture);
        caption.textContent = link.parentNode.querySelector('figcaption').textContent;
        viewer.showModal();
      });
    });
    viewer.querySelector('.close').addEventListener('click', function () { viewer.close(); });
    // A click on the backdrop (outside the figure) closes it too.
    viewer.addEventListener('click', function (e) { if (e.target === viewer) viewer.close(); });
  }

  // -------------------------------------------------------------- chart bars

  document.querySelectorAll('.bars').forEach(function (table) {
    var bars = table.querySelectorAll('.bar[data-v]');
    var max = 0;
    bars.forEach(function (b) { max = Math.max(max, +b.dataset.v); });
    bars.forEach(function (b) {
      b.querySelector('i').style.width = 'calc(' + (+b.dataset.v / max) + ' * (100% - 3em))';
    });
  });
})();
