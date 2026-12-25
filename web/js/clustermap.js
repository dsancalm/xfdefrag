// SPDX-License-Identifier: MIT
// Cluster maps drawn on <canvas data-scene="...">, with the cell shapes of the
// app (see the cell() comment). The volumes are made up: they illustrate how
// xfdefrag works and are not measurements.
//
// Classes, as in classify() of the v1.3.0 CLI (src/report.c):
//   0 free, 1 in use, 2 in pieces, 3 system, 4 reading, 5 writing.
(function () {
  'use strict';

  var FREE = 0, USED = 1, FRAG = 2, SYS = 3, READ = 4, WRITE = 5;
  var GAP = 0.18;   // the space between two cells, as a share of their pitch
  var reduced = matchMedia('(prefers-reduced-motion: reduce)');

  function rng(seed) {
    var s = seed >>> 0;
    return function () { s = (Math.imul(s, 1664525) + 1013904223) >>> 0; return s / 4294967296; };
  }

  function colours(el) {
    var cs = getComputedStyle(el);
    function v(k) { return cs.getPropertyValue(k).trim(); }
    return { well: v('--map-well'), free: v('--map-free'), rim: v('--map-rim'), used: v('--map-used'), frag: v('--map-frag'),
      sys: v('--map-sys'), read: v('--map-read'), write: v('--map-write') };
  }

  // A box with softened corners, as in the app (square before Safari 16).
  function box(g, colour, x, y, w, h, r) {
    g.fillStyle = colour;
    g.beginPath();
    if (g.roundRect) g.roundRect(x, y, w, h, r); else g.rect(x, y, w, h);
    g.fill();
  }

  // Every class has its own shape, not only a colour:
  // in pieces = split in two; system = hatched; reading = hollow.
  function cell(g, col, cls, x, y, s) {
    var u = s / 8, r = u * 1.4;
    switch (cls) {
      case FREE:
        if (col.rim) { box(g, col.rim, x, y, s, s, r); x += 1; y += 1; s -= 2; r -= 1; }
        box(g, col.free, x, y, s, s, r); break;
      case USED: box(g, col.used, x, y, s, s, r); break;
      case FRAG: {
        var gap = Math.max(1, Math.round(u * 1.5)), h = (s - gap) / 2;
        box(g, col.frag, x, y, h, s, r / 2); box(g, col.frag, x + h + gap, y, h, s, r / 2); break;
      }
      case SYS: {
        box(g, col.sys, x, y, s, s, r);
        g.save(); g.beginPath(); g.rect(x, y, s, s); g.clip();
        g.strokeStyle = col.well; g.lineWidth = Math.max(1, u * 1.2);
        for (var k = -s; k < s; k += u * 3.2) { g.beginPath(); g.moveTo(x + k, y + s); g.lineTo(x + k + s, y); g.stroke(); }
        g.restore(); break;
      }
      case READ: {
        box(g, col.read, x, y, s, s, r);
        var b = Math.max(1.5, u * 2.2);
        box(g, col.well, x + b, y + b, s - 2 * b, s - 2 * b, r / 2); break;
      }
      case WRITE: box(g, col.write, x, y, s, s, r); break;
    }
  }

  // ------------------------------------------------------------------ scenes
  // Each scene builds a volume for a grid and returns the steps that change it.
  // A step is a function of p (0..1) that sets cells; the last call has p = 1.

  // A volume with fragmented files; the steps defragment them one by one,
  // largest first, each into the first free run where it fits (no -c, so the
  // old pieces leave holes behind, as the real thing does).
  function defragScene(cols, rows, seed, opts) {
    var n = cols * rows, r = rng(seed), c = new Uint8Array(n);
    var usedEnd = Math.floor(n * (opts.fill || 0.72));
    c[0] = c[1] = c[2] = SYS;
    for (var i = 3; i < n; i++) c[i] = i < usedEnd ? (r() < 0.06 ? FREE : USED) : (r() < 0.05 ? USED : FREE);
    var files = [], want = Math.max(3, Math.round(n / (opts.per || 70)));
    for (var f = 0; f < want; f++) {
      var size = 3 + Math.floor(r() * (opts.maxSize || 9)), parts = 2 + Math.floor(r() * 3), cells = [];
      for (var p = 0; p < parts && cells.length < size; p++) {
        var len = p === parts - 1 ? size - cells.length : Math.max(1, Math.round(size / parts));
        var at = 3 + Math.floor(r() * (usedEnd - 3 - len));
        for (var k = 0; k < len; k++) if (c[at + k] === USED) { c[at + k] = FRAG; cells.push(at + k); }
      }
      if (cells.length > 1) files.push(cells); else cells.forEach(function (x) { c[x] = USED; });
    }
    files.sort(function (a, b) { return b.length - a.length; });
    var steps = files.map(function (cells) {
      var target = null;
      return function (p, v) {
        if (!target) target = findRun(v, cells.length);
        if (!target) return;
        var k = Math.ceil(p * cells.length);
        for (var j = 0; j < cells.length; j++) {
          v[cells[j]] = p >= 1 ? FREE : j < k ? READ : FRAG;
          v[target + j] = p >= 1 ? USED : j < k ? WRITE : FREE;
        }
      };
    });
    return { cells: c, steps: steps };
  }

  // The cover's map has no system cells: its legend does not name them.
  function coverScene(cols, rows) {
    var s = defragScene(cols, rows, 23, { fill: 0.66, per: 20, maxSize: 6 });
    s.cells.fill(USED, 0, 3);
    return s;
  }

  function findRun(v, len) {
    var run = 0;
    for (var i = 0; i < v.length; i++) {
      run = v[i] === FREE ? run + 1 : 0;
      if (run === len) return i - len + 1;
    }
    return null;
  }

  // Free space in one block: a volume whose files are whole but whose free
  // space is in holes. Each step fills one hole with clusters taken from the
  // end of the data, until the free space is a single block.
  function gatherScene(cols, rows) {
    var n = cols * rows, r = rng(5), c = new Uint8Array(n);
    var end = Math.floor(n * 0.8), i = 3;
    c[0] = c[1] = c[2] = SYS;
    while (i < end) {
      var hole = r() < 0.22, len = hole ? 1 + Math.floor(r() * 4) : 3 + Math.floor(r() * 9);
      for (var k = 0; k < len && i < end; k++) c[i++] = hole ? FREE : USED;
    }
    var v = new Uint8Array(c), moves = [], tail = end - 1;
    for (var at = 3; at < tail; at++) {
      var src = [], dst = [];
      while (at < tail && v[at] === FREE) {
        while (tail > at && v[tail] !== USED) tail--;
        if (tail <= at) break;
        v[at] = USED; v[tail] = FREE;
        dst.push(at++); src.push(tail--);
      }
      if (dst.length) moves.push({ src: src, dst: dst });
    }
    var steps = moves.map(function (m) {
      return function (p, view) {
        var k = Math.ceil(p * m.dst.length);
        for (var j = 0; j < m.dst.length; j++) {
          view[m.src[j]] = p >= 1 ? FREE : j < k ? READ : USED;
          view[m.dst[j]] = p >= 1 ? USED : j < k ? WRITE : FREE;
        }
      };
    });
    return { cells: c, steps: steps };
  }

  // `fit`: the cells fill the width of the canvas exactly, from its left
  // edge, and as many rows as its height holds (a figure inside a tile).
  // Without it the map keeps its pitch and hugs the right edge of the page.
  // `button`: the scene is driven by that button (see control()).
  var SCENES = {
    cover: { pitch: 16, fit: true, button: 'simulate', build: coverScene, step: 420, delay: 900 },
    closing: { pitch: 15, build: function (cols, rows) { return defragScene(cols, rows, 23, { fill: 0.68, per: 44 }); }, step: 260, delay: 600 },
    gather: { pitch: 11, fit: true, build: gatherScene, step: 170, delay: 500 }
  };

  // ------------------------------------------------------------------- maps

  function Map(canvas) {
    this.canvas = canvas;
    this.scene = SCENES[canvas.dataset.scene];
    this.started = false;
    this.done = false;
    this.visible = false;
    this.elapsed = 0;
    if (this.scene.button) control(this, document.getElementById(this.scene.button));
    this.layout();
  }

  Map.prototype.layout = function () {
    var cv = this.canvas, sc = this.scene;
    var w = cv.clientWidth, h = cv.clientHeight;
    if (!w || !h) return;
    var cols = Math.max(8, Math.floor(w / sc.pitch));
    var rows = Math.max(4, Math.floor(h / (sc.fit ? w / (cols - GAP) : sc.pitch) + GAP));
    if (cols === this.cols && rows === this.rows) { this.draw(); return; }
    this.cols = cols; this.rows = rows;
    var built = sc.build(cols, rows);
    this.start = built.cells;
    this.steps = built.steps;
    this.view = new Uint8Array(built.cells);
    if (this.done || (reduced.matches && !this.paused)) this.finish();
    else this.replay(Math.max(0, this.elapsed - sc.delay));
    this.draw();
  };

  // Recompute the view after `t` ms of animation (used after a resize).
  Map.prototype.replay = function (t) {
    var sc = this.scene, v = this.view;
    v.set(this.start);
    var i = 0;
    for (; i < this.steps.length && t >= (i + 1) * sc.step; i++) this.steps[i](1, v);
    if (i < this.steps.length && t > i * sc.step) this.steps[i]((t - i * sc.step) / sc.step, v);
    if (i >= this.steps.length) this.done = true;
  };

  Map.prototype.finish = function () {
    this.view.set(this.start);
    for (var i = 0; i < this.steps.length; i++) this.steps[i](1, this.view);
    this.done = true;
  };

  Map.prototype.draw = function () {
    var cv = this.canvas, dpr = window.devicePixelRatio || 1;
    var w = cv.clientWidth, h = cv.clientHeight;
    if (!w || !h || !this.view) return;
    cv.width = Math.round(w * dpr); cv.height = Math.round(h * dpr);
    var g = cv.getContext('2d');
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.clearRect(0, 0, w, h);
    var col = colours(cv);
    var fit = this.scene.fit;
    var pitch = fit ? w / (this.cols - GAP) : Math.min(w / this.cols, h / this.rows);
    var gap = fit ? pitch * GAP : Math.max(1.5, pitch * GAP), s = pitch - gap;
    function px(v) { return Math.round(v * dpr) / dpr; }
    // Right-aligned, so the map hugs the edge of the page.
    var x0 = fit ? 0 : w - pitch * this.cols + gap;
    for (var i = 0; i < this.view.length; i++) {
      cell(g, col, this.view[i], px(x0 + (i % this.cols) * pitch), px(Math.floor(i / this.cols) * pitch), px(s));
    }
    if (this.show) this.show();
  };

  Map.prototype.tick = function (dt) {
    if (this.done || this.paused || !this.visible || document.hidden) return false;
    this.elapsed += dt;
    var t = this.elapsed - this.scene.delay;
    if (t <= 0) return true;
    this.replay(t);
    this.draw();
    return !this.done;
  };

  // The cover's map plays once it is on screen; its button pauses it, goes on
  // and plays it again. Under reduced motion it waits for the button, which
  // then shows the result at once.
  function control(map, button) {
    var label = button.children[1], percent = button.children[2], first = label.textContent;
    var status = document.getElementById('demo-status'), asked = false;
    var unit = document.documentElement.lang === 'es' ? '\u00a0%' : '%';
    map.paused = reduced.matches;
    function played() { return map.elapsed - map.scene.delay; }
    map.show = function () {
      var t = played(), running = t > 0 && !map.paused, words = button.dataset;
      button.className = map.done ? 'done' : running ? 'running' : '';
      label.textContent = map.done ? words.again : running ? words.pause : t > 0 ? words.resume : first;
      percent.textContent = running && !map.done ? Math.floor(100 * t / (map.steps.length * map.scene.step)) + unit : '';
      if (map.done && asked) { status.textContent = words.done; asked = false; }
    };
    button.addEventListener('click', function () {
      var running = !map.done && !map.paused && played() > 0;
      if (map.done) { map.done = false; map.elapsed = 0; map.view.set(map.start); }
      else if (reduced.matches) { asked = true; map.finish(); }
      map.paused = running || reduced.matches;
      if (!map.paused) {
        map.elapsed = Math.max(map.elapsed, map.scene.delay + 1);
        map.visible = asked = true;
        status.textContent = button.dataset.running;
      }
      map.draw();
      kick();
    });
  }

  // ------------------------------------------------------------------ wiring

  var maps = [];
  var last = 0, running = false;

  function frame(now) {
    var dt = last ? Math.min(64, now - last) : 16;
    last = now;
    var more = false;
    for (var i = 0; i < maps.length; i++) if (maps[i].tick(dt)) more = true;
    if (more) requestAnimationFrame(frame);
    else { running = false; last = 0; }
  }

  function kick() {
    if (running || reduced.matches) return;
    running = true;
    requestAnimationFrame(frame);
  }

  function init() {
    var canvases = document.querySelectorAll('canvas[data-scene]');
    for (var i = 0; i < canvases.length; i++) {
      if (SCENES[canvases[i].dataset.scene]) maps.push(new Map(canvases[i]));
    }
    if (!maps.length) return;

    if ('IntersectionObserver' in window) {
      var io = new IntersectionObserver(function (entries) {
        entries.forEach(function (e) {
          var m = maps.filter(function (x) { return x.canvas === e.target; })[0];
          if (m) m.visible = e.isIntersecting;
        });
        kick();
      }, { threshold: 0.35 });
      maps.forEach(function (m) { io.observe(m.canvas); });
    } else {
      maps.forEach(function (m) { m.visible = true; });
      kick();
    }

    document.addEventListener('visibilitychange', function () { if (!document.hidden) kick(); });

    var onReduced = function () {
      if (reduced.matches) maps.forEach(function (m) { m.finish(); m.draw(); });
    };
    // Safari 13 and older only have addListener.
    if (reduced.addEventListener) reduced.addEventListener('change', onReduced);
    else reduced.addListener(onReduced);

    // Redraw with the other palette when the theme changes.
    new MutationObserver(function () { maps.forEach(function (m) { m.draw(); }); })
      .observe(document.documentElement, { attributes: true, attributeFilter: ['class'] });

    if ('ResizeObserver' in window) {
      var ro = new ResizeObserver(function (entries) {
        entries.forEach(function (e) {
          var m = maps.filter(function (x) { return x.canvas === e.target; })[0];
          if (m) m.layout();
        });
      });
      maps.forEach(function (m) { ro.observe(m.canvas); });
    }
  }

  // Fonts change the layout, so wait for them before measuring.
  if (document.fonts && document.fonts.ready) document.fonts.ready.then(init);
  else init();
})();
