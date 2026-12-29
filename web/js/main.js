// SPDX-License-Identifier: MIT
// Theme switch, language menu, download button for the visitor's system,
// header that steps aside, steps list, figures that play once, copy buttons,
// screenshot viewer and chart bars. The page works without it: every download
// is already listed in the HTML.
(function () {
  'use strict';

  var root = document.documentElement;

  function store(key, value) {
    try {
      if (value === undefined) return localStorage.getItem(key);
      localStorage.setItem(key, value);
    } catch (e) { /* storage blocked: the choice lasts for this page only */ }
    return null;
  }

  // ------------------------------------------------------------------ theme

  var saved = store('xfdefrag-tema');
  var themeButton = document.getElementById('theme');
  var systemDark = matchMedia('(prefers-color-scheme: dark)');

  // <picture data-themed> has dark <source>s with a prefers-color-scheme
  // query, and so do the two theme-color <meta>s (light, then dark); when the
  // visitor picks a theme by hand, force them on or off.
  function syncTheme() {
    var dark = root.classList.contains('dark');
    document.querySelectorAll('picture[data-themed] source[media]').forEach(function (s) {
      s.media = saved ? (dark ? 'all' : 'not all') : '(prefers-color-scheme: dark)';
    });
    document.querySelectorAll('meta[name="theme-color"]').forEach(function (m, i) {
      m.setAttribute('media', saved ? (dark === (i === 1) ? 'all' : 'not all') : '(prefers-color-scheme: ' + (i ? 'dark' : 'light') + ')');
    });
    if (themeButton) themeButton.setAttribute('aria-label', themeButton.dataset[dark ? 'labelLight' : 'labelDark']);
  }

  var reducedMotion = matchMedia('(prefers-reduced-motion: reduce)');
  if (themeButton) {
    themeButton.addEventListener('click', function () {
      var dark = !root.classList.contains('dark');
      var apply = function () {
        root.classList.toggle('dark', dark);
        saved = dark ? 'oscuro' : 'claro';
        store('xfdefrag-tema', saved);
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
    if (saved) return;
    root.classList.toggle('dark', e.matches);
    syncTheme();
  };
  // Safari 13 and older only have addListener.
  if (systemDark.addEventListener) systemDark.addEventListener('change', onSystemTheme);
  else systemDark.addListener(onSystemTheme);
  syncTheme();

  const menu = document.querySelector('.menu');
  const nav = document.getElementById('navigation');
  const languages = document.querySelector('.languages');
  function toggleMenu(open) {
    nav.classList.toggle('open', open);
    menu.setAttribute('aria-expanded', String(open));
  }
  menu.addEventListener('click', () => {
    toggleMenu(!nav.classList.contains('open'));
    if (nav.classList.contains('open')) nav.querySelector('a').focus();
  });
  document.addEventListener('click', e => {
    if (!menu.contains(e.target)) toggleMenu(false);
    if (!languages.contains(e.target)) languages.open = false;
  });
  // The keyboard moved on: an open menu would stay over the page.
  document.addEventListener('focusin', e => {
    if (!menu.contains(e.target) && !nav.contains(e.target)) toggleMenu(false);
    if (!languages.contains(e.target)) languages.open = false;
  });
  document.addEventListener('keydown', e => {
    if (e.key !== 'Escape') return;
    if (nav.classList.contains('open')) { toggleMenu(false); menu.focus(); }
    if (languages.open) { languages.open = false; languages.querySelector('summary').focus(); }
  });

  // Back from the other language, the browser may bring the page as it was
  // left: with its menu open, and in the theme it had then.
  window.addEventListener('pageshow', e => {
    if (!e.persisted) return;
    toggleMenu(false);
    languages.open = false;
    saved = store('xfdefrag-tema') || saved;
    root.classList.toggle('dark', saved ? saved === 'oscuro' : systemDark.matches);
    syncTheme();
  });

  // --------------------------------------------------------------- download

  // Resolves to windows, mac, linux-x64, linux-arm64, no-build (none for that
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
    if (/Win/.test(platform)) {
      if (uad && uad.getHighEntropyValues) {
        return uad.getHighEntropyValues(['bitness']).then(function (v) {
          return result(v.bitness === '32' ? 'no-build' : 'windows');
        }, function () { return result('windows'); });
      }
      return result(/Win64|WOW64/.test(ua) ? 'windows' : 'no-build');
    }
    if (/Mac/.test(platform) || /Macintosh/.test(ua)) return result('mac');
    if (!/Linux/i.test(platform) && !/Linux/.test(ua)) return result('other');

    var hint = ua + ' ' + (navigator.platform || '');
    if (/armv[67]|armv8l|armhf|\bi[3-6]86\b|riscv|ppc|loong/i.test(hint) && !/x86_64|aarch64/i.test(hint)) return result('no-build');
    if (/aarch64|arm64|armv8/i.test(hint)) return result('linux-arm64');
    if (uad && uad.getHighEntropyValues) {
      return uad.getHighEntropyValues(['architecture', 'bitness']).then(function (v) {
        if (v.bitness === '32') return { os: 'no-build', sure: true };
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
    document.querySelectorAll('.dl-primary[data-get]').forEach(function (box) {
      box.textContent = '';
      box.appendChild(tpl.content.cloneNode(true));
      if (hint) box.appendChild(hint.content.cloneNode(true));
    });
    var row = document.querySelector('#archivos tr[data-os="' + found.os + '"]');
    if (row) row.classList.add('mine');
    // The button of the cover takes the words of that system's, and its file;
    // without one it goes on to the whole section, with its note.
    const primary = document.querySelector('.actions .btn');
    const note = document.getElementById('get-hint');
    const button = tpl.content.querySelector('.btn');
    primary.replaceChildren(...button.cloneNode(true).childNodes);
    if (row) primary.href = button.href;
    if (hint) note.append(...hint.content.cloneNode(true).querySelector('p').childNodes);
    // No system opens the file as it comes: say so once it is on its way.
    if (row) {
      primary.addEventListener('click', () => {
        note.replaceChildren(document.getElementById('get-' + found.os.split('-')[0] + '-first').content.cloneNode(true));
      });
    }
  });

  // ------------------------------------------------------------------ header
  // Hidden while the reader scrolls down, back on the first scroll up, and
  // always there while a menu of it is open or the keyboard is in it.

  var header = document.querySelector('.top');
  if (header) {
    var lastY = window.scrollY, ticking = false;
    window.addEventListener('scroll', function () {
      if (ticking) return;
      ticking = true;
      requestAnimationFrame(function () {
        var y = window.scrollY;
        if (Math.abs(y - lastY) > 4) {
          header.classList.toggle('away', y > lastY && y > 320 && !header.querySelector(':focus-visible, [open], .open'));
          lastY = y;
        }
        ticking = false;
      });
    }, { passive: true });
    header.addEventListener('focusin', function () { header.classList.remove('away'); });
  }

  // -------------------------------------------------------------- steps list
  // The list next to "how it works" marks the last step that has reached the
  // middle of the window, also after a jump to the top.

  var stepLinks = document.querySelectorAll('.work-index a');
  if (stepLinks.length && 'IntersectionObserver' in window) {
    var mark = function (id) {
      stepLinks.forEach(function (a) {
        if (a.hash === '#' + id) a.setAttribute('aria-current', 'step');
        else a.removeAttribute('aria-current');
      });
    };
    mark(stepLinks[0].hash.slice(1));
    var steps = new IntersectionObserver(function () {
      var reached = Array.from(stepLinks).filter(function (a) { return document.querySelector(a.hash).getBoundingClientRect().top < innerHeight * 0.55; });
      mark((reached.pop() || stepLinks[0]).hash.slice(1));
    }, { rootMargin: '-45% 0px -45% 0px' });
    stepLinks.forEach(function (a) {
      var step = document.getElementById(a.hash.slice(1));
      if (step) steps.observe(step);
    });
    steps.observe(document.querySelector('.hero'));
  }

  // --------------------------------------------------------------- figures
  // The figure of the exFAT flag reads its clusters, and the chart draws its
  // bars, once: when they are well inside the window.

  var figures = document.querySelectorAll('.chain, .bars');
  if (figures.length && 'IntersectionObserver' in window) {
    var play = new IntersectionObserver(function (entries) {
      entries.forEach(function (e) {
        if (!e.isIntersecting) return;
        e.target.classList.add('play');
        play.unobserve(e.target);
      });
    }, { rootMargin: '0px 0px -25%' });
    figures.forEach(function (c) { play.observe(c); });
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
        var shot = link.querySelector('img');
        var img = document.createElement('img');
        // The one on the page (light or dark), at twice its size.
        img.src = shot.currentSrc.replace(/(-2x)?\.(avif|webp)$/, '-2x.$2') || link.href;
        // Until that one arrives, the one already loaded.
        img.style.background = 'url("' + shot.currentSrc + '") 0 0 / 100% 100%';
        img.alt = shot.alt;
        img.width = 2080;
        img.height = 1360;
        holder.replaceChildren(img);
        holder.scrollTo(0, 0);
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
    table.querySelectorAll('.file').forEach(function (row, n) {
      row.querySelectorAll('i').forEach(function (i) { i.style.animationDelay = n * 40 + 'ms'; });
    });
  });
})();
