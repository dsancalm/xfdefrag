// SPDX-License-Identifier: MIT
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { addToQueue, onlyThatFile, placeQueue, type CopySource } from './queue.ts';

const KB = 1024;
const GIB = 1024 ** 3;
const file = (name: string, size: number, dir = '/home/ana'): CopySource => ({ path: `${dir}/${name}`, name, dir, size });
/** start, length pairs from [start, length] */
const gaps = (...g: [number, number][]) => Uint32Array.from(g.flat());
const places = (q: CopySource[], g: Uint32Array, fat32 = false) => placeQueue(q, g, KB, fat32);

test('largest first: small files do not use up the gaps the large ones need', () => {
	// gaps of 10 and 8 clusters hold 8 + (5 + 5); in the order picked, the
	// first 5 would take the gap of 8 and the last file would not fit
	const g = gaps([2, 10], [20, 8]);
	const picked = [file('a', 5 * KB), file('b', 8 * KB), file('c', 5 * KB)];
	assert.deepEqual(
		places(picked, g).map((p) => p.obstacle),
		[null, null, 'no_space']
	);
	const queue = addToQueue([], picked);
	assert.deepEqual(
		places(queue, g).map((p) => [p.start, p.len, p.obstacle]),
		[
			[20, 8, null],
			[2, 5, null],
			[7, 5, null]
		]
	);
});

test('files that fit one by one may not fit together, and the queue says which', () => {
	const g = gaps([2, 10]);
	const queue = [file('a', 6 * KB), file('b', 6 * KB), file('c', 4 * KB)];
	assert.deepEqual(
		places(queue, g).map((p) => p.obstacle),
		[null, 'no_space', null]
	);
	assert.deepEqual([...g], [2, 10], 'the analysis was changed');
});

test('two files of one name cannot go to one folder: the second would replace the first', () => {
	const queue = [file('Disco.iso', KB), file('DISCO.ISO', KB, '/home/ana/otra')];
	assert.deepEqual(
		places(queue, gaps([2, 10])).map((p) => p.obstacle),
		[null, 'same_name']
	);
	// é in one piece (Linux) and as e + accent (macOS) are the same name
	const accents = [file('caf\u00e9', KB), file('cafe\u0301', KB, '/otra')];
	assert.equal(places(accents, gaps([2, 10]))[1].obstacle, 'same_name');
});

test('4 GiB is the limit of FAT32 only', () => {
	const g = gaps([2, 8 * 1024 * 1024]);
	assert.equal(places([file('a', 4 * GIB)], g, true)[0].obstacle, 'too_large');
	assert.equal(places([file('a', 4 * GIB - 1)], g, true)[0].obstacle, null);
	assert.equal(places([file('a', 4 * GIB)], g, false)[0].obstacle, null);
});

test('an empty file needs no room, also on a full drive', () => {
	assert.equal(places([file('vacio', 0)], gaps())[0].obstacle, null);
});

test('picking a file again does not queue it twice, and forgets its last error', () => {
	const failed = { ...file('a', KB), problem: { code: 'exists', message: '' } };
	assert.deepEqual(addToQueue([failed], [file('a', KB)]), [file('a', KB)]);
});

test('only a problem of the file itself lets the queue go on', () => {
	const e = (code: string) => ({ code, message: '' });
	assert.ok(onlyThatFile([e('exists')]));
	assert.ok(!onlyThatFile([e('io')]));
	// the file failed and undoing it failed too: the drive needs repair
	assert.ok(!onlyThatFile([e('source_io'), e('io')]));
	// it died without a word
	assert.ok(!onlyThatFile([]));
});
