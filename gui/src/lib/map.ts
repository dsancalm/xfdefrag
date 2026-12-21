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

function cell(g: CanvasRenderingContext2D, col: Colours, cls: number, x: number, y: number, s: number) {
	const u = s / 8;
	switch (cls) {
		case 0:
			g.fillStyle = col.free;
			g.fillRect(x, y, s, s);
			break;
		case 1:
			g.fillStyle = col.used;
			g.fillRect(x, y, s, s);
			break;
		case 2: {
			// split in two
			g.fillStyle = col.frag;
			const gap = Math.max(1, Math.round(u * 1.5));
			const h = (s - gap) / 2;
			g.fillRect(x, y, h, s);
			g.fillRect(x + h + gap, y, h, s);
			break;
		}
		case 3: {
			// hatched
			g.fillStyle = col.sys;
			g.fillRect(x, y, s, s);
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
			g.fillStyle = col.read;
			g.fillRect(x, y, s, s);
			const b = Math.max(1.5, u * 2.2);
			g.fillStyle = col.well;
			g.fillRect(x + b, y + b, s - 2 * b, s - 2 * b);
			break;
		}
		case 5:
			g.fillStyle = col.write;
			g.fillRect(x, y, s, s);
			break;
	}
}

export interface DrawOpts {
	cols: number;
	/** first and last cell of each stretch to outline (copy) */
	targets?: [number, number][];
	/** cells to mark with a dot: 1 (copy: the gaps the file fits in) */
	marks?: Uint8Array | null;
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

/** Draws `cells` filling the canvas width; sets the canvas height. */
export function drawMap(canvas: HTMLCanvasElement, cells: ArrayLike<number>, opts: DrawOpts) {
	const dpr = window.devicePixelRatio || 1;
	const cols = opts.cols;
	const w = canvas.clientWidth;
	if (!w) return;
	const pitch = w / cols;
	const rows = Math.max(1, Math.ceil(cells.length / cols));
	const h = Math.round(pitch * rows);
	canvas.style.height = h + 'px';
	canvas.width = Math.round(w * dpr);
	canvas.height = Math.round(h * dpr);
	const g = canvas.getContext('2d');
	if (!g) return;
	g.scale(dpr, dpr);
	const col = colours(canvas);
	const gap = Math.max(1.5, pitch * 0.18);
	const s = pitch - gap;
	const px = (v: number) => Math.round(v * dpr) / dpr;
	const targets = opts.targets ?? [];
	for (let i = 0; i < cells.length; i++) {
		// the targets' cells look alike, whatever else a cell holds
		const inTarget = targets.some(([a, b]) => i >= a && i <= b);
		cell(g, col, inTarget ? 0 : cells[i], px((i % cols) * pitch), px(Math.floor(i / cols) * pitch), px(s));
		if (opts.marks?.[i] && !inTarget) dot(g, col, px((i % cols) * pitch), px(Math.floor(i / cols) * pitch), px(s));
	}
	for (const [a, b] of targets) {
		g.save();
		g.fillStyle = col.target;
		g.globalAlpha = TARGET_ALPHA;
		for (let i = a; i <= b; i++)
			g.fillRect(px((i % cols) * pitch), px(Math.floor(i / cols) * pitch), px(s), px(s));
		g.restore();
		// Outline of the block, from cell a to cell b, like selected text.
		g.strokeStyle = col.target;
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
			g.strokeRect(0.5, 0.5, s - 1, s - 1);
		}
	}
}

export function parseCells(s: string): Uint8Array {
	const a = new Uint8Array(s.length);
	for (let i = 0; i < s.length; i++) a[i] = s.charCodeAt(i) - 48;
	return a;
}
