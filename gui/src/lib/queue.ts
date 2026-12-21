// The copy queue: which files go, in what order and whether each one fits.
// Plain functions, without the window or the engine.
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

/** FAT and exFAT do not tell upper from lower case. */
const key = (name: string) => name.normalize('NFC').toUpperCase();

/** The queue with `picked` added, largest first: each file takes the
 * smallest gap where it fits, and in that order the small ones do not use up
 * the gaps the large ones need. A file already in it is not added twice. */
export function addToQueue(queue: CopySource[], picked: CopySource[]): CopySource[] {
	const byPath = new Map([...queue, ...picked].map((f) => [f.path, f]));
	return [...byPath.values()].sort((a, b) => b.size - a.size);
}

/** What stops each file (null: nothing), copied in this order into the free
 * `gaps` (start, length, start, length… in clusters), each one into the smallest where it fits, as the
 * engine does (best_fit_in in rust/engine/src/copy.rs). All of them share a
 * destination folder, so two files of the same name cannot both go. */
export function obstacles(queue: CopySource[], gaps: ArrayLike<number>, cluster: number, fat32: boolean): (Obstacle | null)[] {
	const free = Array.from(gaps).filter((_, i) => i % 2);
	const names = new Set<string>();
	return queue.map((f) => {
		if (names.has(key(f.name))) return 'same_name';
		names.add(key(f.name));
		if (fat32 && f.size >= 4 * 1024 ** 3) return 'too_large';
		const need = Math.ceil(f.size / cluster);
		if (need === 0) return null;
		let best = -1;
		free.forEach((n, i) => {
			if (n >= need && (best < 0 || n < free[best])) best = i;
		});
		if (best < 0) return 'no_space';
		free[best] -= need;
		return null;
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
