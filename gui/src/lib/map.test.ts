import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MapView } from './map.ts';

// A canvas that counts the boxes it fills, and a clock that the test moves.
let now = 0;
let frame: ((t: number) => void) | null = null;
let fills = 0;
const g = new Proxy({ roundRect() {} } as Record<string, unknown>, {
	get: (o, k: string) => o[k] ?? (k === 'fill' ? () => fills++ : () => {}),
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
