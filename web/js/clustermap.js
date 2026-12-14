// SPDX-License-Identifier: MIT
// Cluster maps drawn on <canvas data-scene="...">, with the cell shapes of the
// app (see the cell() comment). The volumes are made up: they illustrate how
// xfdefrag works and are not measurements.
//
// Classes, as in the CLI's classify() (src/report.c):
//   0 free, 1 in use, 2 in pieces, 3 system, 4 reading, 5 writing.
(function () {
  'use strict';

  var FREE = 0, USED = 1, FRAG = 2, SYS = 3, READ = 4, WRITE = 5;
  var reduced = matchMedia('(prefers-reduced-motion: reduce)');

  function rng(seed) {
    var s = seed >>> 0;
    return function () { s = (Math.imul(s, 1664525) + 1013904223) >>> 0; return s / 4294967296; };
  }

  function colours(el) {
    var cs = getComputedStyle(el);
    function v(k) { return cs.getPropertyValue(k).trim(); }
    return { well: v('--map-well'), free: v('--map-free'), used: v('--map-used'), frag: v('--map-frag'),
      sys: v('--map-sys'), read: v('--map-read'), write: v('--map-write') };
  }

  // Every class has its own shape, not only a colour:
  // in pieces = split in two; system = hatched; reading = hollow.
  function cell(g, col, cls, x, y, s) {
    var u = s / 8;
    switch (cls) {
      case FREE: g.fillStyle = col.free; g.fillRect(x, y, s, s); break;
      case USED: g.fillStyle = col.used; g.fillRect(x, y, s, s); break;
      case FRAG: {
        g.fillStyle = col.frag;
        var gap = Math.max(1, Math.round(u * 1.5)), h = (s - gap) / 2;
        g.fillRect(x, y, h, s); g.fillRect(x + h + gap, y, h, s); break;
      }
      case SYS: {
        g.fillStyle = col.sys; g.fillRect(x, y, s, s);
        g.save(); g.beginPath(); g.rect(x, y, s, s); g.clip();
        g.strokeStyle = col.well; g.lineWidth = Math.max(1, u * 1.2);
        for (var k = -s; k < s; k += u * 3.2) { g.beginPath(); g.moveTo(x + k, y + s); g.lineTo(x + k + s, y); g.stroke(); }
        g.restore(); break;
      }
      case READ: {
        g.fillStyle = col.read; g.fillRect(x, y, s, s);
        var b = Math.max(1.5, u * 2.2);
        g.fillStyle = col.well; g.fillRect(x + b, y + b, s - 2 * b, s - 2 * b); break;
      }
      case WRITE: g.fillStyle = col.write; g.fillRect(x, y, s, s); break;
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

  function findRun(v, len) {
    var run = 0;
    for (var i = 0; i < v.length; i++) {
      run = v[i] === FREE ? run + 1 : 0;
      if (run === len) return i - len + 1;
    }
    return null;
  }

  // Analyse: a sweep reveals what each cell holds.
  function analyzeScene(cols, rows) {
    var base = defragScene(cols, rows, 7, { fill: 0.8, per: 26, maxSize: 5 }).cells;
    var c = new Uint8Array(base.length);
    for (var i = 0; i < c.length; i++) c[i] = FREE;
    return { cells: c, steps: [function (p, v) {
      var upto = Math.ceil(p * cols);
      for (var i = 0; i < v.length; i++) if (i % cols < upto) v[i] = base[i];
    }] };
  }

  // Move: one file in three pieces is read and written into free space.
  function moveScene(cols, rows) {
    var n = cols * rows, c = new Uint8Array(n);
    for (var i = 0; i < n; i++) c[i] = i % cols < Math.floor(cols * 0.68) ? USED : FREE;
    var pieces = [2, 3, 7, 8, 9, 13, 14].map(function (x) { return x + cols; });
    pieces.forEach(function (x) { c[x] = FRAG; });
    var target = cols + Math.floor(cols * 0.68) + 1;
    return { cells: c, steps: [function (p, v) {
      var k = Math.ceil(p * pieces.length);
      for (var j = 0; j < pieces.length; j++) {
        v[pieces[j]] = p >= 1 ? FREE : j < k ? READ : FRAG;
        v[target + j] = p >= 1 ? USED : j < k ? WRITE : FREE;
      }
    }] };
  }

  // Verify: what was written is read back, cell by cell.
  function verifyScene(cols, rows) {
    var n = cols * rows, c = new Uint8Array(n), start = cols + Math.floor(cols * 0.68) + 1;
    for (var i = 0; i < n; i++) c[i] = i % cols < Math.floor(cols * 0.68) ? USED : FREE;
    [2, 3, 7, 8, 9, 13, 14].forEach(function (x) { c[x + cols] = FREE; });
    for (var j = 0; j < 7; j++) c[start + j] = USED;
    return { cells: c, steps: [function (p, v) {
      var k = Math.floor(p * 8);
      for (var j = 0; j < 7; j++) v[start + j] = p < 1 && j === k ? READ : USED;
    }] };
  }

  // The closing strip: a defragmented volume, data first and free space after.
  function orderedScene(cols, rows) {
    var n = cols * rows, c = new Uint8Array(n), r = rng(3);
    for (var i = 0; i < n; i++) {
      var col = i % cols;
      c[i] = col < 3 && i < cols ? SYS : col < cols * 0.7 ? USED : col < cols * 0.74 && r() < 0.5 ? USED : FREE;
    }
    return { cells: c, steps: [] };
  }

  var SCENES = {
    hero: { pitch: 13, build: function (cols, rows) { return defragScene(cols, rows, 11, { fill: 0.72 }); }, step: 320, delay: 1000 },
    analyze: { pitch: 12, rows: 5, build: analyzeScene, step: 1500, delay: 200 },
    move: { pitch: 12, rows: 5, build: moveScene, step: 1600, delay: 300 },
    verify: { pitch: 12, rows: 5, build: verifyScene, step: 1400, delay: 300 },
    ordered: { pitch: 9, rows: 2, build: orderedScene, step: 0, delay: 0 }
  };

  // ------------------------------------------------------------------- maps

  function Map(canvas) {
    this.canvas = canvas;
    this.scene = SCENES[canvas.dataset.scene];
    this.started = false;
    this.done = false;
    this.visible = false;
    this.elapsed = 0;
    this.layout();
  }

  Map.prototype.layout = function () {
    var cv = this.canvas, sc = this.scene;
    var w = cv.clientWidth, h = cv.clientHeight;
    if (!w || !h) return;
    var cols = Math.max(8, Math.floor(w / sc.pitch));
    var rows = sc.rows || Math.max(4, Math.floor(h / sc.pitch));
    if (cols === this.cols && rows === this.rows) { this.draw(); return; }
    this.cols = cols; this.rows = rows;
    var built = sc.build(cols, rows);
    this.start = built.cells;
    this.steps = built.steps;
    this.view = new Uint8Array(built.cells);
    if (this.done || reduced.matches) this.finish();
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
    var pitch = Math.min(w / this.cols, h / this.rows);
    var gap = Math.max(1.5, pitch * 0.18), s = pitch - gap;
    function px(v) { return Math.round(v * dpr) / dpr; }
    // Right-aligned, so the map hugs the edge of the page.
    var x0 = w - pitch * this.cols + gap;
    for (var i = 0; i < this.view.length; i++) {
      cell(g, col, this.view[i], px(x0 + (i % this.cols) * pitch), px(Math.floor(i / this.cols) * pitch), px(s));
    }
  };

  Map.prototype.tick = function (dt) {
    if (this.done || !this.visible || document.hidden) return false;
    this.elapsed += dt;
    var t = this.elapsed - this.scene.delay;
    if (t <= 0) return true;
    this.replay(t);
    this.draw();
    return !this.done;
  };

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
