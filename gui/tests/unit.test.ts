// SPDX-License-Identifier: MIT
import test from 'node:test';
import assert from 'node:assert/strict';
import { largestFreeRun, parseCells } from '../src/lib/map.ts';
import { es } from '../src/lib/i18n/es.ts';
import { en } from '../src/lib/i18n/en.ts';

test('parseCells converts ASCII digit string into numeric cell array', () => {
	assert.deepEqual(Array.from(parseCells('012345')), [0, 1, 2, 3, 4, 5]);
	assert.deepEqual(Array.from(parseCells('')), []);
});

test('largestFreeRun finds the longest contiguous run of free (0) cells', () => {
	assert.equal(largestFreeRun([1, 2, 3]), null);
	assert.deepEqual(largestFreeRun([0, 0, 0]), [0, 2]);
	assert.deepEqual(largestFreeRun([1, 0, 0, 2, 0, 0, 0, 0, 1, 0]), [4, 7]);
	assert.deepEqual(largestFreeRun([0, 0, 1, 0, 0]), [0, 1]);
});

test('i18n es and en have identical keys and matching placeholders', () => {
	const esKeys = Object.keys(es).sort();
	const enKeys = Object.keys(en).sort();
	assert.deepEqual(enKeys, esKeys);

	const placeholders = (s: string) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort();
	for (const k of esKeys) {
		const key = k as keyof typeof es;
		assert.ok(es[key].length > 0, `empty es string for ${k}`);
		assert.ok(en[key].length > 0, `empty en string for ${k}`);
		assert.deepEqual(
			placeholders(en[key]),
			placeholders(es[key]),
			`placeholder mismatch for ${k}`
		);
	}
});
