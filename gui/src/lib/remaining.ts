// SPDX-License-Identifier: MIT
// How long the work under way will still take (ADR-025). Plain arithmetic,
// without the window or the engine.

/** An amount of work: bytes written, bytes read back to check them, and
 * steps: moves, files marked or files opened, each of which takes a while
 * whatever its size. */
export interface Work {
	written: number;
	verified: number;
	steps: number;
}
const KINDS = ['written', 'verified', 'steps'] as const;
const sum = (f: (k: keyof Work) => number) => KINDS.reduce((n, k) => n + f(k), 0);

/** What each costs, next to a byte written, until it is measured. */
const GUESS: Work = { written: 1, verified: 0.5, steps: 2 * 1024 ** 2 };
/** The pace is that of the last seconds, about this many. */
const MEMORY = 30;
/** Nothing is said before measuring for this many seconds. */
const ENOUGH = 3;
/** Once measured, a piece counts at most this many times what it should have
 * taken: the drive stopping for a while says nothing about the rest. */
const HICCUP = 3;
/** What was said counts down by itself until it is off by more than this
 * part of what is left: otherwise it would go up and down all the time. */
const SLACK = 0.1;

export class Remaining {
	/** seconds spent on each kind, and what was done of it in them */
	private spent: Work = { written: 0, verified: 0, steps: 0 };
	private made: Work = { written: 0, verified: 0, steps: 0 };
	private last: { t: number; done: Work } | null = null;
	/** when the work will be over, as last said */
	private end = 0;

	private total: Work;

	constructor(total: Work) {
		this.total = total;
	}

	/** The seconds left with `done` done at second `t`; null while they cannot
	 * be told. */
	at(t: number, done: Work): number | null {
		if (!this.last || this.measure(t - this.last.t, done, this.last.done)) this.last = { t, done };
		if (sum((k) => this.spent[k]) < ENOUGH) return null;
		const pace = this.pace();
		const left = sum((k) => Math.max(0, this.total[k] - done[k]) * pace[k]);
		if (Math.abs(t + left - this.end) > left * SLACK) this.end = t + left;
		return left ? this.end - t : null;
	}

	/** What is done jumps before the next `at` (a file is left out): that is
	 * not to be taken for speed. */
	jump() {
		this.last = null;
	}

	/** `secs` took it from `before` to `done`. Nobody says how much of them
	 * went to each kind: they are shared out by what each should have taken.
	 * False if nothing new was done: that time goes with what comes next. */
	private measure(secs: number, done: Work, before: Work): boolean {
		const pace = this.pace();
		const made = (k: keyof Work) => Math.max(0, done[k] - before[k]);
		const all = sum((k) => made(k) * pace[k]);
		if (!all) return false;
		// the first step is no hiccup: what one takes can be far from the guess
		const newStep = made('steps') > 0 && !this.spent.steps;
		const measured = sum((k) => this.spent[k]) >= ENOUGH;
		const counted = measured && !newStep ? Math.min(secs, HICCUP * all) : secs;
		for (const k of KINDS) {
			const share = (made(k) * pace[k]) / all;
			// by the whole time, or a drive now far slower would be taken for one that hiccups
			const fade = Math.exp((-share * Math.min(secs, MEMORY)) / MEMORY);
			this.spent[k] = this.spent[k] * fade + share * counted;
			this.made[k] = this.made[k] * fade + made(k);
		}
		return true;
	}

	/** Seconds per unit of each kind; one not seen yet costs what is guessed
	 * from the others. */
	private pace(): Work {
		const unit = sum((k) => this.spent[k]) / sum((k) => this.made[k] * GUESS[k]) || 1;
		const of = (k: keyof Work) => (this.spent[k] ? this.spent[k] / this.made[k] : unit * GUESS[k]);
		return { written: of('written'), verified: of('verified'), steps: of('steps') };
	}
}
