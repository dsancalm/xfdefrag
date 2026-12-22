// SPDX-License-Identifier: MIT
// The drive's gaps (free runs of clusters), as the engine's "gaps" event
// lists them: start, length, start, length… in disk order. No state here.

export interface Gap {
	/** first cluster */
	start: number;
	/** clusters */
	len: number;
}

/** The gaps that hold `n` clusters and reach clusters [from, to), in disk
 * order. A file of no clusters needs none. */
export function gapsFor(gaps: Uint32Array, n: number, from = 0, to = Infinity): Gap[] {
	const out: Gap[] = [];
	if (n === 0) return out;
	for (let i = 0; i < gaps.length; i += 2) {
		const start = gaps[i];
		const len = gaps[i + 1];
		if (len >= n && start < to && start + len > from) out.push({ start, len });
	}
	return out;
}

/** Of those, the smallest; the first one if several are as small (the
 * engine's own rule for a copy without --start). */
export function smallestGap(gaps: Uint32Array, n: number, from = 0, to = Infinity): Gap | null {
	return gapsFor(gaps, n, from, to).reduce<Gap | null>((best, g) => (best && best.len <= g.len ? best : g), null);
}

/** The map cell of cluster `c` (clusters are numbered from 2), with `per`
 * clusters to a cell. */
export const cellOf = (c: number, per: number) => Math.floor((c - 2) / per);

/** The clusters of map cell `cell`: [first, end). */
export const clustersOf = (cell: number, per: number): [number, number] => [2 + cell * per, 2 + (cell + 1) * per];
