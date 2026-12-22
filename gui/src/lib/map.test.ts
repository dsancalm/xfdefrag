// SPDX-License-Identifier: MIT
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MapView } from './map.ts';

// A canvas that counts the boxes it fills, and a clock that the test moves.
let now = 0;
let frame: ((t: number) => void) | null = null;
let fills = 0;
/** how opaque the last box was: 1 for a cell at rest */
let alpha = 0;
const g = new Proxy({ roundRect() {} } as Record<string, unknown>, {
	get: (o, k: string) => o[k] ?? (k === 'fill' ? () => (fills++, (alpha = Number(o.globalAlpha))) : () => {}),
	set: (o, k: string, v) => ((o[k] = v), true)
});
const canvas = { clientWidth: 640, width: 0, height: 0, style: {}, getContext: () => g } as unknown as HTMLCanvasElement;
Object.assign(globalThis, {
	window: { devicePixelRatio: 1 },
	getComputedStyle: () => ({ getPropertyValue: () => '#000' }),
	requestAnimationFrame: (f: (t: number) => void) => ((frame = f), 1),
	cancelAnimationFrame: () => (frame = null)
});
performance.now = () => now;

/** Runs frames until none is asked for, or for `ms`; the boxes filled. */
function run(ms: number) {
	const before = fills;
	for (const end = now + ms; frame && now < end; ) {
		now += 16;
		const f = frame;
		frame = null;
		f(now);
	}
	return fills - before;
}

const full = () => new Uint8Array(2048).fill(1);

test('a map at rest asks for no frames: an open window must not use the processor', () => {
	const v = new MapView(canvas);
	v.set(full(), { cols: 64, motion: true });
	run(5000);
	assert.equal(frame, null);
});

test('while a drive is worked on only the cells that change are drawn', () => {
	const v = new MapView(canvas, full());
	v.set(full(), { cols: 64, motion: true });
	run(5000);
	const cells = full();
	cells[10] = 0;
	fills = 0;
	v.set(cells, { cols: 64, motion: true });
	run(5000);
	const n = fills;
	assert.ok(n > 0 && n < 40, String(n));
	assert.equal(frame, null);
	assert.equal(alpha, 1, 'the cell was left half faded');
});

test('a cell at work keeps beating until it is done, at a pace that leaves the processor to the engine', () => {
	const v = new MapView(canvas, full());
	const cells = full();
	cells[10] = 5;
	v.set(cells, { cols: 64, motion: true });
	run(1000);
	const n = run(1000);
	assert.ok(n > 5 && n < 20, `${n} frames in a second`);
	assert.notEqual(frame, null);
	v.set(full(), { cols: 64, motion: true });
	run(5000);
	assert.equal(frame, null);
});

test('with less motion asked for, the new map is there at once', () => {
	const v = new MapView(canvas);
	fills = 0;
	const cells = full();
	cells[10] = 5;
	v.set(cells, { cols: 64, motion: false, scan: true });
	assert.equal(fills, 2048);
	assert.equal(frame, null);
});

test('less motion asked for in the middle of a change ends it', () => {
	const v = new MapView(canvas);
	v.set(full(), { cols: 64, motion: true });
	run(100);
	assert.notEqual(frame, null);
	v.set(full(), { cols: 64, motion: false });
	assert.equal(frame, null);
	assert.equal(alpha, 1);
});

test('a new map crosses the canvas: when its first cells are there, the last have not started', () => {
	const v = new MapView(canvas);
	v.set(full(), { cols: 64, motion: true });
	run(300);
	assert.ok(alpha < 0.5, String(alpha));
});

test('while a drive is worked on a big change shows at once: late, it would seem to happen where nothing is being done', () => {
	const v = new MapView(canvas);
	v.set(full(), { cols: 64, motion: true, live: true });
	run(400);
	assert.equal(frame, null);
	assert.equal(alpha, 1);
});

test('while the drive is read the sweep goes on, and it ends with the reading', () => {
	const v = new MapView(canvas);
	v.set(new Uint8Array(2048), { cols: 64, motion: true, scan: true });
	run(3000);
	assert.ok(run(1000) > 0);
	assert.notEqual(frame, null);
	v.set(full(), { cols: 64, motion: true });
	run(5000);
	assert.equal(frame, null);
	assert.equal(alpha, 1);
});

test('a cell that changed while the window was hidden is drawn when it is back', () => {
	const v = new MapView(canvas, full());
	v.set(full(), { cols: 64, motion: true, live: true });
	run(5000);
	const cells = full();
	cells[10] = 0;
	v.set(cells, { cols: 64, motion: true, live: true });
	now += 1000; // no frames
	assert.ok(run(5000) > 0);
});
