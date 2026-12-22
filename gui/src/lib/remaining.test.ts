// SPDX-License-Identifier: MIT
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { Remaining, type Work } from './remaining.ts';

const MB = 1e6;
/** What a drive takes, in seconds: for a MB written, a MB read back and a step. */
type Drive = Work;
const disk: Drive = { written: 0.06, verified: 0.03, steps: 0.11 };
const stick: Drive = { written: 0.2, verified: 0.04, steps: 0.3 };

/** Moves files of these sizes (MB), one step each, on `drive`. For each
 * thing done: what was said to be left, and what really was. */
function run(sizes: number[], drive: Drive) {
	const all = sizes.reduce((a, b) => a + b, 0);
	const total = { written: all * MB, verified: all * MB, steps: sizes.length };
	const r = new Remaining(total);
	const done: Work = { written: 0, verified: 0, steps: 0 };
	const said: { t: number; left: number | null }[] = [{ t: 0, left: r.at(0, { ...done }) }];
	let t = 0;
	const add = (what: keyof Work, n: number, secs: number) => {
		done[what] += n;
		said.push({ t: (t += secs), left: r.at(t, { ...done }) });
	};
	for (const size of sizes) {
		// in pieces, as the engine does
		for (const what of ['written', 'verified'] as const)
			for (let i = 0; i < 10; i++) add(what, (size * MB) / 10, (size * drive[what]) / 10);
		add('steps', 1, drive.steps);
	}
	return said.map((s) => ({ ...s, true: t - s.t, whole: t }));
}
/** How far off it is on average, over the length of the work. */
const off = (said: ReturnType<typeof run>) => {
	const known = said.filter((s) => s.left !== null);
	assert.ok(known.length > said.length / 2, 'it is hardly ever said');
	return known.reduce((n, s) => n + Math.abs(s.left! - s.true), 0) / known.length / said[0].whole;
};

test('large files first and then thousands of small ones: the small ones are not free', () => {
	// the order the engine follows. By bytes alone it would be nearly over
	// after the large ones, with most of the time still ahead
	const sizes = [...Array(20).fill(50), ...Array(5000).fill(0.02)];
	for (const drive of [disk, stick]) assert.ok(off(run(sizes, drive)) < 0.1, String(off(run(sizes, drive))));
});

test('a drive that takes seconds to open each file: known from the first one on', () => {
	const said = run([500, ...Array(60).fill(1)], { ...disk, steps: 4 });
	const third = said.find((s) => s.t > 60)!;
	assert.ok(Math.abs(third.left! - third.true) < third.true * 0.2, `${third.left} s, not ${third.true}`);
});

test('a drive that slows down: in a few minutes the time left is that of now', () => {
	const r = new Remaining({ written: 20_000 * MB, verified: 0, steps: 0 });
	let left: number | null = null;
	let done = 0;
	for (let t = 0; t <= 300; t++) {
		left = r.at(t, { written: done, verified: 0, steps: 0 });
		done += t < 100 ? 80 * MB : 4 * MB; // its fast memory is full
	}
	const now = (20_000 * MB - done) / (4 * MB);
	assert.ok(Math.abs(left! - now) < now * 0.15, `${left} s, not ${now}`);
});

test('nothing is said before there is something to go by, nor once the plan is used up', () => {
	const r = new Remaining({ written: 10 * MB, verified: 0, steps: 0 });
	const at = (t: number, mb: number) => r.at(t, { written: mb * MB, verified: 0, steps: 0 });
	assert.equal(at(0, 0), null);
	assert.equal(at(60, 0), null, 'nothing has been done yet');
	assert.ok(at(61, 5));
	assert.equal(at(70, 10), null);
	assert.equal(at(80, 12), null, 'more than planned: it is not over, and nobody knows');
});

test('time in which nothing is done makes it longer', () => {
	const r = new Remaining({ written: 100 * MB, verified: 0, steps: 0 });
	const at = (t: number, mb: number) => r.at(t, { written: mb * MB, verified: 0, steps: 0 })!;
	at(0, 0);
	const before = at(10, 50);
	at(20, 50); // the drive takes in what it was given
	assert.ok(at(21, 51) > before);
});

test('a drive that stops for a while is not a slow drive: the time left does not go to hours', () => {
	const r = new Remaining({ written: 20_000 * MB, verified: 0, steps: 0 });
	const before = 15_000 / 20;
	let t = 0;
	for (let mb = 0; mb < 20_000; mb += 5) {
		const left = r.at(t, { written: mb * MB, verified: 0, steps: 0 });
		if (mb > 5000) assert.ok(left! < before * 1.1, `${left} s at ${t}`);
		t += mb === 5000 ? 60 : 0.25; // 20 MB a second, and one minute without a word
	}
});

test('the time left counts down: it does not go up and down with every piece', () => {
	const r = new Remaining({ written: 4000 * MB, verified: 0, steps: 0 });
	let t = 0;
	let last = Infinity;
	let ups = 0;
	for (let i = 0; i < 4000; i++) {
		const left = r.at(t, { written: i * MB, verified: 0, steps: 0 });
		if (left !== null) {
			if (left > last) ups++;
			last = left;
		}
		t += i % 2 ? 0.1 : 0.3; // no two pieces take the same
	}
	assert.ok(ups < 5, `${ups} times up`);
});
