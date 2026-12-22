// SPDX-License-Identifier: MIT
// The copy queue: which files go, in what order, where each one fits and
// what stops it. Plain functions, without the window or the engine.
import type { Problem } from './api';

/** A file on this computer, to copy onto the drive. */
export interface CopySource {
	path: string;
	name: string;
	dir: string;
	size: number;
	/** why the last try did not copy it */
	problem?: Problem;
}

/** Why a file of the queue cannot be copied as things are. */
export type Obstacle = 'same_name' | 'too_large' | 'no_space';

/** Where a file of the queue would go: `len` clusters from `start` (0 of
 * them if it is empty), or what stops it. */
export interface Place {
	start: number;
	len: number;
	obstacle: Obstacle | null;
}

/** FAT and exFAT do not tell upper from lower case. */
const key = (name: string) => name.normalize('NFC').toUpperCase();

/** The queue with `picked` added, largest first: each file takes the
 * smallest gap it fits in, and in that order the small ones do not use up
 * the gaps the large ones need. A file already in it is not added twice. */
export function addToQueue(queue: CopySource[], picked: CopySource[]): CopySource[] {
	const byPath = new Map([...queue, ...picked].map((f) => [f.path, f]));
	return [...byPath.values()].sort((a, b) => b.size - a.size);
}

/** Where each file goes, copied in this order into the free `gaps`
 * (lib/gaps.ts). A folder that grows may still take one of those clusters. All
 * of them share a destination folder, so of several files of the same name
 * only the first can go. */
export function placeQueue(queue: CopySource[], gaps: Uint32Array, cluster: number, fat32: boolean): Place[] {
	const free = Uint32Array.from(gaps);
	const names = new Set<string>();
	return queue.map((f) => {
		const len = Math.ceil(f.size / cluster);
		const no = (obstacle: Obstacle): Place => ({ start: 0, len, obstacle });
		if (names.has(key(f.name))) return no('same_name');
		names.add(key(f.name));
		if (fat32 && f.size >= 4 * 1024 ** 3) return no('too_large');
		if (len === 0) return { start: 0, len, obstacle: null };
		// smallestGap's rule, without its objects: a drive in pieces can have
		// 100,000 gaps, and this runs for every file
		let best = -1;
		for (let i = 0; i < free.length; i += 2)
			if (free[i + 1] >= len && (best < 0 || free[i + 1] < free[best + 1])) best = i;
		if (best < 0) return no('no_space');
		const start = free[best];
		free[best] += len;
		free[best + 1] -= len;
		return { start, len, obstacle: null };
	});
}

/** The engine's errors that say something about that file alone: the drive
 * is as it was and the rest of the queue can go on. */
const OF_THE_FILE = new Set([
	'exists',
	'invalid_name',
	'no_space',
	'no_such_file',
	'source_io',
	'source_on_dest',
	'source_permission',
	'too_large'
]);

export function onlyThatFile(errors: Problem[]): boolean {
	return errors.length > 0 && errors.every((e) => OF_THE_FILE.has(e.code));
}
