// The cluster map (canvas). One digit per cell, from the engine's "map"
// and "progress" events: 0 free, 1 in use, 2 in pieces, 3 system,
// 4 reading, 5 writing. The warning and activity classes also have a shape
// of their own, so they do not depend on colour alone.

interface Colours {
	well: string;
	free: string;
	used: string;
	frag: string;
	sys: string;
	read: string;
	write: string;
	target: string;
	edge: string;
}

function colours(el: Element): Colours {
	const cs = getComputedStyle(el);
	const v = (k: string) => cs.getPropertyValue(k).trim();
	return {
		well: v('--map-well'),
		free: v('--map-free'),
		used: v('--map-used'),
		frag: v('--map-frag'),
		sys: v('--map-sys'),
		read: v('--map-read'),
		write: v('--map-write'),
		target: v('--map-target'),
		edge: v('--input')
	};
}

/** Adds a box with softened corners to the path. */
function box(g: CanvasRenderingContext2D, x: number, y: number, w: number, h: number, r: number) {
	// roundRect came with WebKit 16 (macOS 13); before, the corners are square
	if (g.roundRect) g.roundRect(x, y, w, h, r);
	else g.rect(x, y, w, h);
}

function fill(g: CanvasRenderingContext2D, colour: string, x: number, y: number, w: number, h: number, r: number) {
	g.fillStyle = colour;
	g.beginPath();
	box(g, x, y, w, h, r);
	g.fill();
}

function cell(g: CanvasRenderingContext2D, col: Colours, cls: number, x: number, y: number, s: number) {
	const u = s / 8;
	const r = u * 1.4;
	switch (cls) {
		case 0:
			fill(g, col.free, x, y, s, s, r);
			break;
		case 1:
			fill(g, col.used, x, y, s, s, r);
			break;
		case 2: {
			// split in two
			const gap = Math.max(1, Math.round(u * 1.5));
			const h = (s - gap) / 2;
			fill(g, col.frag, x, y, h, s, r / 2);
			fill(g, col.frag, x + h + gap, y, h, s, r / 2);
			break;
		}
		case 3: {
			// hatched
			fill(g, col.sys, x, y, s, s, r);
			g.save();
			g.beginPath();
			g.rect(x, y, s, s);
			g.clip();
			g.strokeStyle = col.well;
			g.lineWidth = Math.max(1, u * 1.2);
			for (let k = -s; k < s; k += u * 3.2) {
				g.beginPath();
				g.moveTo(x + k, y + s);
				g.lineTo(x + k + s, y);
				g.stroke();
			}
			g.restore();
			break;
		}
		case 4: {
			// hollow
			fill(g, col.read, x, y, s, s, r);
			const b = Math.max(1.5, u * 2.2);
			fill(g, col.well, x + b, y + b, s - 2 * b, s - 2 * b, r / 2);
			break;
		}
		case 5:
			fill(g, col.write, x, y, s, s, r);
			break;
	}
}

export interface DrawOpts {
	cols: number;
	/** first and last cell of each stretch to outline (copy) */
	targets?: [number, number][];
	/** cells to mark with a dot: 1 (copy: the gaps the file fits in) */
	marks?: Uint8Array | null;
	/** the drive is being read and there are no cells yet: a sweep crosses the map */
	scan?: boolean;
	/** work under way: a cell changes when it does, never later in a sweep */
	live?: boolean;
	/** false: every change at once (the system asks for less motion) */
	motion?: boolean;
}

/** How much of the target colour covers its cells: enough to stand out among
 * marked cells. */
const TARGET_ALPHA = 0.5;

/** The dot on a marked cell, of side `s`, with a rim that sets it off from
 * any class of cell. */
function dot(g: CanvasRenderingContext2D, col: Colours, x: number, y: number, s: number) {
	for (const [fill, r] of [[col.well, 0.36], [col.target, 0.24]] as const) {
		g.fillStyle = fill;
		g.beginPath();
		g.arc(x + s / 2, y + s / 2, s * r, 0, 2 * Math.PI);
		g.fill();
	}
}

/** The cell under a pointer event on a map of `cols` columns. */
export function cellAt(e: MouseEvent, cols: number) {
	const pitch = (e.currentTarget as HTMLCanvasElement).clientWidth / cols;
	return Math.floor(e.offsetY / pitch) * cols + Math.min(cols - 1, Math.floor(e.offsetX / pitch));
}

/** What a cell takes to change, and what a change of the whole map takes to
 * cross it (ms). */
const CHANGE = 260;
const SWEEP = 460;
/** One pass of the reading sweep and one beat of a cell at work (ms). */
const SCAN = 1500;
const BEAT = 900;
/** Between frames while a few cells change (ms): next to the engine the map
 * must cost little. A sweep of the whole map, which is short, goes at full rate. */
const PACE = 60;

const clamp = (v: number) => Math.min(1, Math.max(0, v));
const easeOut = (v: number) => 1 - (1 - v) ** 3;

/** A map on a canvas, filling its width; it sets the canvas height. A cell
 * that changes fades from the old class to the new one, and a change of many
 * cells crosses the map from corner to corner. While a drive is worked on they
 * change at once, and only the cells that move are drawn: this runs next to the
 * engine, for hours. */
export class MapView {
	#canvas: HTMLCanvasElement;
	#g: CanvasRenderingContext2D;
	#col!: Colours;
	#opts: DrawOpts = { cols: 64 };
	#cells: Uint8Array;
	/** the class each cell leaves, and when it starts to */
	#was = new Uint8Array(0);
	#start = new Float64Array(0);
	/** 1: what is on the canvas is not the cell at rest */
	#moving = new Uint8Array(0);
	#targetsKey = '';
	#targetsStart = -Infinity;
	#scanStart = 0;
	#pitch = 0;
	#side = 0;
	#gap = 0;
	#dpr = 1;
	#raf = 0;
	#drawn = 0;
	#sweepEnd = 0;

	/** `from`: the cells the first change starts from. */
	constructor(canvas: HTMLCanvasElement, from: Uint8Array = new Uint8Array(0)) {
		this.#canvas = canvas;
		this.#g = canvas.getContext('2d')!;
		this.#cells = from;
	}

	set(cells: Uint8Array, opts: DrawOpts) {
		const now = performance.now();
		const n = cells.length;
		const old = this.#cells.length === n ? this.#cells : new Uint8Array(n);
		if (this.#start.length !== n) {
			this.#was = new Uint8Array(n);
			this.#start = new Float64Array(n).fill(-CHANGE);
			this.#moving = new Uint8Array(n);
		}
		if (opts.motion) {
			let changed = 0;
			for (let i = 0; i < n; i++) if (cells[i] !== old[i]) changed++;
			const spread = !opts.live && changed > n / 20 ? SWEEP : 0;
			if (spread) this.#sweepEnd = now + SWEEP + CHANGE;
			for (let i = 0; i < n; i++) {
				if (cells[i] === old[i]) continue;
				this.#was[i] = old[i];
				this.#start[i] = now + spread * this.#along(i, n, opts.cols);
				// until it is drawn: a hidden window has no frames, and by the
				// next one the change may be over
				this.#moving[i] = 1;
			}
		} else this.#start.fill(-CHANGE);
		const key = String(opts.targets ?? '');
		// nothing but the cells changed: those that did are enough
		const few = opts.motion && this.#pitch > 0 && old === this.#cells && key === this.#targetsKey && opts.marks === this.#opts.marks;
		if (key !== this.#targetsKey) this.#targetsStart = opts.motion ? now : -Infinity;
		this.#targetsKey = key;
		if (opts.scan && !this.#opts.scan) this.#scanStart = now;
		this.#cells = cells;
		this.#opts = opts;
		if (few) this.#next();
		else this.resize();
	}

	/** Fits the canvas and draws all of it: new cells, size or theme. */
	resize() {
		const w = this.#canvas.clientWidth;
		if (!w) return;
		const { cols } = this.#opts;
		this.#dpr = window.devicePixelRatio || 1;
		this.#pitch = w / cols;
		this.#gap = Math.max(1.5, this.#pitch * 0.18);
		this.#side = this.#px(this.#pitch - this.#gap);
		const h = Math.round(this.#pitch * Math.max(1, Math.ceil(this.#cells.length / cols)));
		const [cw, ch] = [Math.round(w * this.#dpr), Math.round(h * this.#dpr)];
		if (this.#canvas.width !== cw || this.#canvas.height !== ch) {
			this.#canvas.style.height = h + 'px';
			this.#canvas.width = cw;
			this.#canvas.height = ch;
		}
		this.#g.setTransform(this.#dpr, 0, 0, this.#dpr, 0, 0);
		this.#col = colours(this.#canvas);
		this.#frame(true);
	}

	destroy() {
		cancelAnimationFrame(this.#raf);
	}

	#px(v: number) {
		return Math.round(v * this.#dpr) / this.#dpr;
	}

	/** How far cell i is along the diagonal: 0 to 1. */
	#along(i: number, n: number, cols: number) {
		return ((i % cols) / cols + i / n) / 2;
	}

	#frame(all: boolean) {
		cancelAnimationFrame(this.#raf);
		const now = performance.now();
		const { targets = [], marks } = this.#opts;
		const targetsIn = easeOut(clamp((now - this.#targetsStart) / CHANGE));
		// the outline and the dots lie across cells: with them, all is drawn again
		const whole = all || targets.length > 0 || !!marks;
		if (whole) this.#g.clearRect(0, 0, this.#canvas.width, this.#canvas.height);
		let more = targets.length > 0 && targetsIn < 1;
		for (let i = 0; i < this.#cells.length; i++) more = this.#cell(i, now, whole) || more;
		for (const [a, b] of targets) this.#target(a, b, targetsIn);
		this.#drawn = now;
		if (more) this.#next();
	}

	/** Asks for the next frame. */
	#next() {
		cancelAnimationFrame(this.#raf);
		this.#raf = requestAnimationFrame((now) => {
			if (now < this.#sweepEnd || this.#opts.targets?.length || now - this.#drawn >= PACE) this.#frame(false);
			else this.#next();
		});
	}

	/** Draws cell i if it has to; true if it goes on moving. */
	#cell(i: number, now: number, whole: boolean): boolean {
		const { cols, targets = [], marks, scan, motion } = this.#opts;
		const g = this.#g;
		const s = this.#side;
		const cls = this.#cells[i];
		const t = clamp((now - this.#start[i]) / CHANGE);
		// the reading sweep: a band that lights up and fades behind its front
		let lit = 0;
		if (scan && motion) {
			const front = (((now - this.#scanStart) % SCAN) / SCAN) * 1.4;
			const behind = front - this.#along(i, this.#cells.length, cols);
			lit = behind >= 0 && behind < 0.3 ? (1 - behind / 0.3) * 0.45 : 0;
		}
		const beats = motion && cls >= 4;
		const moves = t < 1 || lit > 0 || beats;
		if (moves || whole || this.#moving[i]) {
			const x = this.#px((i % cols) * this.#pitch);
			const y = this.#px(Math.floor(i / cols) * this.#pitch);
			// a pixel more: at a scale of 1.25 or 1.5 the edges are not whole pixels
			const m = 1 / this.#dpr;
			if (!whole) g.clearRect(x - m, y - m, s + 2 * m, s + 2 * m);
			// the targets' cells look alike, whatever else a cell holds
			const inTarget = targets.some(([a, b]) => i >= a && i <= b);
			if (t < 1) {
				const k = easeOut(t);
				g.globalAlpha = 1 - k;
				cell(g, this.#col, this.#was[i], x, y, s);
				g.globalAlpha = k;
				const d = (s * (1 - k)) / 4;
				cell(g, this.#col, inTarget ? 0 : cls, x + d, y + d, s - 2 * d);
			} else {
				g.globalAlpha = beats ? 0.8 + 0.2 * Math.cos(((now - this.#start[i] - CHANGE) / BEAT) * 2 * Math.PI) : 1;
				cell(g, this.#col, inTarget ? 0 : cls, x, y, s);
			}
			if (lit) {
				g.globalAlpha = lit;
				cell(g, this.#col, 1, x, y, s);
			}
			g.globalAlpha = 1;
			if (marks?.[i] && !inTarget) dot(g, this.#col, x, y, s);
			this.#moving[i] = moves ? 1 : 0;
		}
		return moves || (!!scan && !!motion);
	}

	/** The stretch from cell a to cell b, `alpha` of the way in. */
	#target(a: number, b: number, alpha: number) {
		const g = this.#g;
		const { cols } = this.#opts;
		const [pitch, gap, s] = [this.#pitch, this.#gap, this.#side];
		g.save();
		g.globalAlpha = TARGET_ALPHA * alpha;
		for (let i = a; i <= b; i++)
			fill(g, this.#col.target, this.#px((i % cols) * pitch), this.#px(Math.floor(i / cols) * pitch), s, s, s * 0.17);
		// Outline of the block, from cell a to cell b, like selected text.
		g.globalAlpha = alpha;
		g.strokeStyle = this.#col.target;
		g.lineWidth = 2;
		g.setLineDash([5, 3]);
		const r0 = Math.floor(a / cols);
		const r1 = Math.floor(b / cols);
		const x0 = (a % cols) * pitch - gap / 2;
		const xEnd = ((b % cols) + 1) * pitch - gap / 2;
		const top0 = r0 * pitch - gap / 2;
		const top1 = (r0 + 1) * pitch - gap / 2;
		const bot = (r1 + 1) * pitch - gap / 2;
		const L = -gap / 2 + 1;
		const R = cols * pitch - gap / 2 - 1;
		g.beginPath();
		if (r1 === r0) {
			g.rect(x0, top0, xEnd - x0, bot - top0);
		} else if (r1 === r0 + 1 && xEnd <= x0) {
			// the end of one row and the start of the next: they do not touch
			g.rect(x0, top0, R - x0, top1 - top0);
			g.rect(L, top1, xEnd - L, bot - top1);
		} else {
			const mid = r1 * pitch - gap / 2;
			g.moveTo(x0, top0);
			g.lineTo(R, top0);
			g.lineTo(R, mid);
			g.lineTo(xEnd, mid);
			g.lineTo(xEnd, bot);
			g.lineTo(L, bot);
			g.lineTo(L, top1);
			g.lineTo(x0, top1);
			g.closePath();
		}
		g.stroke();
		g.restore();
	}
}

/** A cell class, 't' (the outline) or 'g' (a marked cell). */
export type Swatch = number | 't' | 'g';

/** A 10 px legend swatch. */
export function drawSwatch(canvas: HTMLCanvasElement, cls: Swatch) {
	const dpr = window.devicePixelRatio || 1;
	const s = 10;
	canvas.width = s * dpr;
	canvas.height = s * dpr;
	const g = canvas.getContext('2d');
	if (!g) return;
	g.scale(dpr, dpr);
	const col = colours(canvas);
	if (cls === 't') {
		g.fillStyle = col.target;
		g.globalAlpha = TARGET_ALPHA;
		g.fillRect(0, 0, s, s);
		g.globalAlpha = 1;
		g.strokeStyle = col.target;
		g.lineWidth = 1.5;
		g.setLineDash([3, 2]);
		g.strokeRect(0.75, 0.75, s - 1.5, s - 1.5);
	} else if (cls === 'g') {
		cell(g, col, 0, 0, 0, s);
		dot(g, col, 0, 0, s);
	} else {
		cell(g, col, cls, 0, 0, s);
		if (cls === 0) {
			// free: a rim, or on its own it hardly shows on the page
			g.strokeStyle = col.edge;
			g.lineWidth = 1;
			g.beginPath();
			box(g, 0.5, 0.5, s - 1, s - 1, 1.5);
			g.stroke();
		}
	}
}

export function parseCells(s: string): Uint8Array {
	const a = new Uint8Array(s.length);
	for (let i = 0; i < s.length; i++) a[i] = s.charCodeAt(i) - 48;
	return a;
}
