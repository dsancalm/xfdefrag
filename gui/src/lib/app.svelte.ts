// What the window shows and the work behind it. Every action runs the engine
// (api.runEngine) and turns its JSON events into state; the screens only read.
//
// Real devices (Linux and macOS): the analysis opens the device once
// (api.openDrive: unmounts it and the system asks for the password) and the
// app keeps it open through plan, work, repair and re-analysis. It lets go,
// and mounts it again, only when the user goes back to the drive list or
// closes the window; and, unmounted, when the volume must be repaired with
// the system's own tools. If the user refuses the password, the window goes
// back to the drive list.

import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { listen } from '@tauri-apps/api/event';
import * as api from './api';
import type {
	Drive,
	Ev,
	FileEv,
	FormatEv,
	FormatSizesEv,
	Fragmentation,
	GapsEv,
	Info,
	MapEv,
	PlanEv,
	Problem,
	ProgressEv,
	RecheckEv,
	RecoverEv,
	ResultEv
} from './api';
import { clustersOf, gapsFor, smallestGap, type Gap } from './gaps';
import { setLang, t, type Key } from './i18n/index.svelte';
import { addToQueue, onlyThatFile, placeQueue, type CopySource } from './queue';
import { Remaining, type Work } from './remaining';

export type Screen = 'drives' | 'analysis' | 'plan' | 'progress' | 'result' | 'recover' | 'copy' | 'format';
export type FormatFs = 'exFAT' | 'FAT32';

/** The rules the engine applies to a label (rust/engine/src/format.rs), so
 * that the window can say what is wrong before asking: FAT32 up to 11
 * characters of printable ASCII (made upper case) without " * + , . / : ; < =
 * > ? [ \ ] |, not starting with a space; exFAT up to 11 UTF-16 characters
 * without control characters or " * / : < > ? \ |. */
export function labelOk(fs: FormatFs, label: string): boolean {
	if (fs === 'FAT32') {
		const l = label.replace(/ +$/, '');
		return l.length <= 11 && !l.startsWith(' ') && /^[\x20-\x7e]*$/.test(l) && !/["*+,./:;<=>?[\\\]|]/.test(l);
	}
	return label.length <= 11 && !/[\x00-\x1f"*/:<>?\\|]/.test(label);
}

export interface Analysis {
	info: Info;
	frag: Fragmentation | null;
	files: FileEv[];
	folders: string[];
	map: MapEv | null;
	/** the free runs (lib/gaps.ts) */
	gaps: Uint32Array;
	/** the volume says that it could not read or write some sectors */
	badSectors: boolean;
}

/** What one engine run said. */
interface Collected extends api.RunEnd {
	events: Ev[];
	errors: Problem[];
	warnings: Problem[];
}

/** The run's last error; without one, 'crashed' if it died (no "done": a
 * panic, or the app was killed), else 'error'. */
function problemOf(c: Collected): Problem {
	return c.errors.at(-1) ?? { code: c.done ? 'error' : 'crashed', message: c.log };
}

/** The problem in words: ours for its code, else the engine's. */
export function problemText(p: Problem): string {
	const key = `err.${p.code}` as Key;
	const s = t(key, { a: app.driveName });
	return s === key ? p.message || t('err.error') : s;
}

export interface WorkResult {
	kind: 'defrag' | 'copy';
	exit: number;
	result: ResultEv | null;
	recheck: RecheckEv | null;
	failed: number;
	elapsed: number;
	before: Analysis | null;
	/** the re-check after the work; null if it failed */
	after: Analysis | null;
	/** why, if it failed */
	unread: Problem | null;
	released: Released;
	/** the drive changed after the dry run: stopped as soon as that was seen */
	planChanged: boolean;
	/** copy: the files copied, in order, and those of the queue that were not */
	copied: CopySource[];
	left: CopySource[];
	/** stopped with a file half-way, which was undone */
	undone: boolean;
	/** the folder they went to */
	dest: string;
}

/** How going back to the list will leave the held drive: mounted again
 * ('later'), kept unmounted after a run that found a problem ('kept'), or
 * nothing to mount ('none': the app did not unmount it, or an image). */
export type Released = 'later' | 'kept' | 'none';

/** The line that says how going back to the list will leave the drive. */
export function releasedNote(r: Released) {
	if (r === 'kept') return t('result.kept');
	return r === 'later' ? t('result.mountLater') : '';
}

/** How long the drive list waits before it is read again. */
const SCAN_EVERY = 3000;

export const base = (p: string) => p.slice(p.lastIndexOf('/') + 1);
export const dirOf = (p: string) => p.slice(0, p.lastIndexOf('/')) || '/';

/** The first `name` event of a run. */
function first<T>(events: Ev[], name: string): T | null {
	return (events.find((e) => e.event === name) as T | undefined) ?? null;
}

function analysisFrom(events: Ev[]): Analysis | null {
	const info = first<Info>(events, 'info');
	if (!info) return null;
	return {
		info,
		frag: first<Fragmentation>(events, 'fragmentation'),
		files: events.filter((e) => e.event === 'file') as unknown as FileEv[],
		folders: events.filter((e) => e.event === 'folder').map((e) => e.path as string),
		map: first<MapEv>(events, 'map'),
		gaps: Uint32Array.from(first<GapsEv>(events, 'gaps')?.runs ?? []),
		badSectors: events.some((e) => e.event === 'warning' && e.code === 'media_failure')
	};
}

class App {
	version = $state('');
	ready = $state(false);

	screen = $state<Screen>('drives');

	// 1 · drives
	drives = $state<Drive[]>([]);
	/** not read yet since the last drive was let go of; later reads go unseen */
	drivesLoading = $state(true);
	drivesProblem = $state<Problem | null>(null);
	showAll = $state(false);
	/** the drive just let go of that could not be mounted again */
	notMounted = $state<{ name: string; drive: Drive; problem: Problem } | null>(null);
	private listSeq = 0;

	// the drive being worked on
	drive = $state<Drive | null>(null);
	analysis = $state<Analysis | null>(null);
	busy = $state(false); // an engine run the screen waits for (analysis, plan, recover, format)
	problem = $state<Problem | null>(null);
	problemDuringWork = $state(false);
	details = $state('');
	/** how the drive was left with the problem shown (analysis or copy screen) */
	released = $state<Released>('none');

	// 2–3 · plan
	consolidate = $state(false);
	plan = $state<PlanEv | null>(null);
	planResult = $state<ResultEv | null>(null);

	// 4 · progress
	kind = $state<'defrag' | 'copy'>('defrag');
	progress = $state<ProgressEv | null>(null);
	cells = $state<string>('');
	stopping = $state(false);
	finishing = $state(false);
	speed = $state(0);
	/** seconds that the work will still take; null while that is not known */
	left = $state<number | null>(null);
	private remaining!: Remaining;
	/** when the work began and when it last copied something (performance.now) */
	startedAt = 0;
	copiedAt = 0;
	private samples: { t: number; b: number }[] = [];

	// 5 · result
	work = $state<WorkResult | null>(null);

	// 6 · recover; 'fsck': a repair only the system's repair can finish
	recoverKind = $state<'interrupted' | 'dirty' | 'fsck'>('interrupted');
	// the interrupted run's volume was marked clean since (macOS does so
	// when the drive is plugged in again)
	recoverClean = $state(false);
	// what the last repair did, shown on the analysis that follows it
	repaired = $state<RecoverEv | null>(null);

	// 7 · copy: the files to copy, in the order they go; one run of the
	// engine each, so that a cut or a stop never touches more than one
	copyQueue = $state<CopySource[]>([]);
	/** the one being copied (its place in this work, from 0) and how many */
	copyAt = $state(0);
	copyCount = $state(0);
	copyName = $state('');
	/** a problem of the drive ended the last work with `done` of `of` copied:
	 * they left the queue, so the screens that follow say so */
	copyCut = $state<{ done: number; of: number } | null>(null);
	copyDest = $state('/');
	copyOverwrite = $state(false);
	copyProblem = $state<Problem | null>(null);
	/** where each file of the queue goes, or what stops it */
	copyPlaces = $derived(
		this.analysis ? placeQueue(this.copyQueue, this.analysis.gaps, this.analysis.info.cluster_size, this.fs !== 'exFAT') : []
	);
	/** the start of the gap the user chose; null: the smallest that fits */
	private copyPick = $state<number | null>(null);
	/** the gaps the chosen file fits in, in disk order */
	copyGaps = $derived(this.analysis ? gapsFor(this.analysis.gaps, this.copyClusters) : []);
	private copySmallest = $derived(this.analysis && smallestGap(this.analysis.gaps, this.copyClusters));
	/** the one it goes to: the file starts where the gap starts */
	copyGap = $derived<Gap | null>(this.copyGaps.find((g) => g.start === this.copyPick) ?? this.copySmallest);
	/** it is the one the app proposes */
	copyGapAuto = $derived(this.copyGap?.start === this.copySmallest?.start);

	// 8 · format: the sizes that fit (format -n), what is chosen, progress
	formatSizes = $state<Partial<Record<FormatFs, FormatSizesEv>>>({});
	formatFs = $state<FormatFs>('exFAT');
	formatUnit = $state(64 * 1024);
	formatLabel = $state('');
	formatAsk = $state(false); // the confirmation dialog
	formatting = $state(false);
	formatDone = $state(0); // bytes written so far
	formatTotal = $state(0);
	formatProblem = $state<Problem | null>(null);
	/** it failed once it had begun to write */
	formatHalf = $state(false);
	/** what the last format made, shown on the analysis that follows it */
	formatted = $state<FormatEv | null>(null);

	// closing the window with work in progress
	closeAsked = $state(false);
	closing = $state(false);
	private current: Promise<unknown> | null = null;
	/** the last drive being let go of: it may take a while to mount */
	private leaving: Promise<Problem | null> | null = null;

	/** Something is running that closing the window would cut. */
	get working() {
		return this.busy || this.screen === 'progress';
	}

	async init() {
		const p = await api.platform();
		setLang(p.lang);
		this.version = p.version;
		this.ready = true;
		await listen('close-requested', () => {
			if (this.closing) return;
			// it ended while the request was on its way
			if (this.working) this.closeAsked = true;
			else this.stopAndClose();
		});
	}

	get isDevice() {
		return !!this.drive && !this.drive.image;
	}

	/** The drive's name as shown in the header and in messages: its label
	 * (check decodes it when the list had none), else its device path. */
	get driveName() {
		return this.analysis?.info.label || this.drive?.label || this.drive?.device || '';
	}

	/** The drive's fs as precisely as known (check gives FAT32). */
	get fs() {
		return this.analysis?.info.fs || this.drive?.fs || '';
	}

	/** How many clusters the file to copy takes; 0 with several, which go
	 * where the engine puts them: the gap is chosen only for one. */
	get copyClusters() {
		const [f, ...more] = this.copyQueue;
		return f && !more.length ? Math.ceil(f.size / (this.analysis?.info.cluster_size ?? 1)) : 0;
	}

	// ---- running the engine ---------------------------------------------

	private async collect(args: string[], onEvent?: (e: Ev) => void): Promise<Collected> {
		const events: Ev[] = [];
		const errors: Problem[] = [];
		const warnings: Problem[] = [];
		const dev = this.drive!.device;
		const start = (again = false) =>
			api.runEngine(
				args,
				dev,
				(e) => {
					// not the progress: four maps a second, for hours
					if (e.event !== 'progress') events.push(e);
					if (e.event === 'error') errors.push({ code: e.code, message: e.message });
					if (e.event === 'warning') warnings.push({ code: e.code, message: e.message });
					onEvent?.(e);
				},
				again
			);
		// The drive was unplugged and plugged in again (the old descriptor no
		// longer reads): open it again, which asks for the password again,
		// and run it again as the same run, so that a Stop pressed meanwhile
		// still stops it. Closing while the system asks: no new run, which
		// stopAndClose could not stop (its stop went to the run that failed).
		// Never for a format: another drive may have the name by now, and what
		// the user agreed to erase is not that one.
		const wipes = args[0] === 'format' && args.includes('-y');
		const run = start().catch(async (e) => {
			if (api.codeOf(e).code !== 'not_open' || wipes || this.closing) throw e;
			await api.openDrive(dev);
			if (this.closing) throw e;
			return start(true);
		});
		this.current = run.catch(() => null);
		const end = await run;
		this.current = null;
		return { ...end, events, errors, warnings };
	}

	private fail(p: Problem, details = '', duringWork = false) {
		this.problem = p;
		this.details = details || p.message;
		this.problemDuringWork = duringWork;
	}

	/** How going back to the list will leave the held drive. */
	private async heldState(): Promise<Released> {
		return this.isDevice ? api.driveState(this.drive!.device).catch(() => 'none' as const) : 'none';
	}

	private failFrom(c: Collected, duringWork = false) {
		this.fail(problemOf(c), c.log, duringWork);
	}

	/** Lets go of the drive; with `remount`, mounts it again if the app
	 * unmounted it, unless it keeps it unmounted after a run that found a
	 * problem ('kept'). */
	private async release(remount: boolean): Promise<Problem | null> {
		if (!this.isDevice) return null;
		return api.releaseDrive(this.drive!.device, remount).then(() => null, api.codeOf);
	}

	/** Opens the drive for the runs that follow, once (nothing to do if it
	 * is open): the system asks for the password. If the user says no,
	 * nothing was changed and the window goes back to the drive list. */
	private async openDrive(): Promise<boolean> {
		if (!this.isDevice) return true;
		const run = api.openDrive(this.drive!.device);
		this.current = run.catch(() => null);
		try {
			await run;
			return true;
		} catch (e) {
			const p = api.codeOf(e);
			if (p.code === 'cancelled' && !this.closing) {
				this.drive = null;
				this.analysis = null;
				this.problem = null;
				this.screen = 'drives';
			} else {
				this.fail(p);
			}
			return false;
		} finally {
			this.current = null;
		}
	}

	// ---- 1 · drives -----------------------------------------------------

	/** Reads the list now and every SCAN_EVERY after the last read ended, until
	 * the function it returns is called: for as long as the list shows. */
	watchDrives(): () => void {
		let timer: ReturnType<typeof setTimeout>;
		let watching = true;
		const scan = async () => {
			await this.refresh();
			if (watching) timer = setTimeout(scan, SCAN_EVERY);
		};
		scan();
		return () => {
			watching = false;
			clearTimeout(timer);
		};
	}

	/** Reads the list. What shows stays until there is an answer. */
	async refresh() {
		// Only the latest of overlapping calls sets the list.
		const n = ++this.listSeq;
		let drives: Drive[] = [];
		let problem: Problem | null = null;
		await this.leaving;
		try {
			drives = await api.listDrives(this.showAll);
		} catch (e) {
			problem = api.codeOf(e);
		}
		if (n !== this.listSeq) return;
		this.drives = drives;
		this.drivesProblem = problem;
		this.drivesLoading = false;
		// Mounted by now, or unplugged: nothing left to say. Off the list only
		// because internal disks are not shown, it is still not mounted.
		const left = this.notMounted?.drive;
		if (!left || problem) return;
		const now = drives.find((d) => d.device === left.device);
		if (now ? now.mounted_at : this.showAll || left.removable) this.notMounted = null;
	}

	async toggleAll(v: boolean) {
		this.showAll = v;
		await this.refresh();
	}

	private picking = false;

	/** The system's file dialog. It does not block the window, so only one is
	 * open at a time, and once the user has gone to another screen what they
	 * choose in it no longer counts. */
	private async pick(multiple: boolean): Promise<string[]> {
		if (this.picking) return [];
		this.picking = true;
		const from = this.screen;
		try {
			const paths = await openDialog({ multiple, directory: false });
			return paths && this.screen === from ? [paths].flat() : [];
		} finally {
			this.picking = false;
		}
	}

	async openImage() {
		const [path] = await this.pick(false);
		if (!path) return;
		// a file that cannot be read: the engine says what is wrong
		const size = await api.fileSize(path).catch(() => 0);
		const image = !(await api.isDevice(path));
		if (this.screen !== 'drives') return;
		this.choose({ device: path, fs: '', label: base(path), mounted_at: '', size, removable: true, image });
	}

	choose(d: Drive) {
		this.drive = d;
		this.analysis = null;
		this.plan = null;
		this.work = null;
		this.consolidate = false;
		this.copyQueue = [];
		this.copyCut = null;
		this.analyze();
	}

	async backToDrives() {
		if (this.busy) return;
		// The list comes at once and is read when the drive is mounted again.
		const name = this.driveName;
		const drive = this.drive!;
		this.leaving = this.release(true);
		this.drives = [];
		this.drivesProblem = null;
		this.drivesLoading = true;
		// what was said of another drive is still so
		if (this.notMounted?.drive.device === drive.device) this.notMounted = null;
		this.repaired = null;
		this.formatted = null;
		this.drive = null;
		this.analysis = null;
		this.problem = null;
		this.released = 'none';
		this.screen = 'drives';
		const problem = await this.leaving;
		if (problem) this.notMounted = { name, drive, problem };
	}

	// ---- 2 · analysis ---------------------------------------------------

	/** The volume is marked dirty: the repair screen, left unmounted for
	 * fsck. On macOS a mounted volume shows it only to a run that unmounts
	 * it (defrag -y, copy -y), so work ends here too; plan checks it in case
	 * the unmounted volume became dirty after the check. */
	private async toDirty() {
		await this.release(false);
		this.recoverKind = 'dirty';
		this.screen = 'recover';
	}

	/** check --map --gaps: the volume, what is in pieces, the folders, the
	 * map, the free runs. */
	private async check(): Promise<Collected | null> {
		try {
			return await this.collect(['check', '--map', '--gaps', this.drive!.device]);
		} catch (e) {
			this.fail(api.codeOf(e));
			return null;
		}
	}

	async analyze() {
		this.screen = 'analysis';
		this.forgetCopyProblems();
		this.repaired = null;
		this.formatted = null;
		this.problem = null;
		this.problemDuringWork = false;
		this.released = 'none';
		this.work = null;
		this.busy = true;
		await this.leaving;
		try {
			if (this.drive!.image) {
				let onFat: boolean;
				try {
					onFat = await api.onFatVolume(this.drive!.device);
				} catch (e) {
					this.fail(api.codeOf(e));
					return;
				}
				if (onFat) {
					// The engine would take it for a file on that drive and work on the drive.
					this.fail({ code: 'image_on_fat', message: '' });
					return;
				}
			}
			// closing the window while the system asked: quit lets the drive go
			if (!(await this.openDrive()) || this.closing) return;
			// busy also while toDirty lets the drive go: no Retry or Back meanwhile
			const c = await this.check();
			if (!c) return;
			const codes = c.warnings.map((w) => w.code);
			if (codes.includes('interrupted_run') || codes.includes('interrupted_clean')) {
				// Kept open (and unmounted) for the repair.
				this.recoverKind = 'interrupted';
				this.recoverClean = !codes.includes('interrupted_run');
				this.screen = 'recover';
				return;
			}
			// a run cut off on another computer: only that one can finish the
			// repair, or the system
			const elsewhere = c.warnings.find((w) => w.code === 'journal' || w.code === 'inconsistent');
			if (elsewhere) {
				await this.release(false);
				this.recoverKind = 'fsck';
				this.fail(elsewhere.code === 'journal' ? elsewhere : { ...elsewhere, code: 'journal_stale' });
				this.screen = 'recover';
				return;
			}
			if (codes.includes('dirty') || c.errors.some((e) => e.code === 'dirty')) {
				await this.toDirty();
				return;
			}
			const a = analysisFrom(c.events);
			if (c.exit !== 0 || !a) {
				this.analysis = null;
				this.failFrom(c);
				this.released = await this.heldState();
				return;
			}
			this.analysis = a;
		} finally {
			this.busy = false;
		}
	}

	// ---- 3 · plan -------------------------------------------------------

	async makePlan() {
		this.repaired = null;
		this.formatted = null;
		this.screen = 'plan';
		this.problem = null;
		this.released = 'none';
		this.work = null;
		this.plan = null;
		this.planResult = null;
		this.busy = true;
		let c: Collected;
		try {
			c = await this.collect(['defrag', '-n', ...(this.consolidate ? ['-c'] : []), this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.fail(api.codeOf(e));
			this.screen = 'analysis';
			return;
		}
		this.busy = false;
		const plan = first<PlanEv>(c.events, 'plan');
		const res = first<ResultEv>(c.events, 'result');
		if (c.errors.some((e) => e.code === 'dirty')) {
			await this.toDirty();
			return;
		}
		if (c.exit !== 0 || !plan) {
			this.failFrom(c);
			this.screen = 'analysis';
			return;
		}
		const a = analysisFrom(c.events);
		// With nothing to do the dry run sends no map: keep the analysis one.
		if (a)
			this.analysis = {
				...a,
				folders: this.analysis?.folders ?? [],
				map: a.map ?? this.analysis?.map ?? null,
				gaps: this.analysis?.gaps ?? a.gaps
			};
		this.plan = plan;
		this.planResult = res;
	}

	// ---- 4 · work -------------------------------------------------------

	private startProgress(kind: 'defrag' | 'copy', total: Work) {
		this.kind = kind;
		this.progress = null;
		this.cells = this.analysis?.map?.cells ?? '';
		this.stopping = false;
		this.finishing = false;
		this.speed = 0;
		this.left = null;
		this.remaining = new Remaining(total);
		this.samples = [];
		this.startedAt = this.copiedAt = performance.now();
		this.problem = null;
		this.released = 'none';
		this.screen = 'progress';
	}

	private onProgress(p: ProgressEv, steps: number) {
		this.progress = p;
		this.left = this.remaining.at(p.elapsed, { written: p.bytes_copied, verified: p.bytes_verified ?? 0, steps });
		if (p.cells) this.cells = p.cells;
		if (p.stopping) this.stopping = true;
		// speed over the last ~3 s; while a piece is read back nothing is copied
		if (p.bytes_copied === this.samples.at(-1)?.b) return;
		this.copiedAt = performance.now();
		this.samples.push({ t: p.elapsed, b: p.bytes_copied });
		while (this.samples.length > 2 && p.elapsed - this.samples[0].t > 3) this.samples.shift();
		const a = this.samples[0];
		const dt = p.elapsed - a.t;
		if (dt > 0.5) this.speed = (p.bytes_copied - a.b) / dt;
	}

	async defragment() {
		const dry = this.plan;
		const before = this.analysis;
		const { bytes_copied = 0, steps = 0, marked_contiguous = 0 } = this.planResult ?? {};
		this.startProgress('defrag', { written: bytes_copied, verified: bytes_copied, steps: steps + marked_contiguous });
		let mismatch = false;
		let c: Collected;
		try {
			c = await this.collect(['defrag', '-y', ...(this.consolidate ? ['-c'] : []), this.drive!.device], (e) => {
				if (e.event === 'plan' && dry) {
					// Compare the counts of files only (the real run reserves room
					// for the on-disk journal, so bytes and steps may differ).
					if (e.defragment !== dry.defragment || e.mark_contiguous !== dry.mark_contiguous) {
						mismatch = true;
						api.stopEngine();
					}
				}
				if (e.event !== 'progress') return;
				const p = e as unknown as ProgressEv;
				// marking a file is not one of the engine's `steps`, but takes as long
				this.onProgress(p, (p.steps ?? 0) + (p.item && p.phase === 'mark_contiguous' ? p.item - 1 : 0));
			});
		} catch (e) {
			this.fail(api.codeOf(e));
			this.screen = 'analysis';
			return;
		}
		await this.afterWork('defrag', c, before, mismatch);
	}

	stop() {
		if (this.stopping) return;
		this.stopping = true;
		api.stopEngine();
	}

	/** After a run that may have written: read the volume again for the
	 * "now" figures; the drive stays held (mounted again when going back). */
	private async afterWork(
		kind: 'defrag' | 'copy',
		c: Collected,
		before: Analysis | null,
		mismatch = false,
		files: Pick<WorkResult, 'copied' | 'left' | 'undone' | 'dest'> = { copied: [], left: [], undone: false, dest: '' }
	) {
		this.finishing = true;
		const result = first<ResultEv>(c.events, 'result');
		const recheck = first<RecheckEv>(c.events, 'recheck');
		// the last event of a copy comes before it is flushed and read back
		const elapsed = result?.elapsed ?? (performance.now() - this.startedAt) / 1000;

		if (c.exit === 4) {
			// A write failed half-way: recover first, still held, unmounted.
			this.finishing = false;
			this.recoverKind = 'interrupted';
			this.recoverClean = false;
			this.failFrom(c, true);
			this.screen = 'recover';
			return;
		}
		if (this.closing) return;
		if (c.errors.some((e) => e.code === 'dirty')) {
			// Marked dirty: refused before defragmenting or copying (on macOS
			// the first run to see it).
			this.finishing = false;
			await this.toDirty();
			return;
		}
		if (!c.done) {
			// The engine run died (a panic), also after a changed plan (a move
			// may have been cut off): read the volume again, still held, which
			// shows the repair screen if a move was left half-done.
			this.finishing = false;
			await this.analyze();
			if (this.screen === 'analysis' || this.screen === 'recover') this.failFrom(c, true);
			return;
		}

		let after: Analysis | null = null;
		let unread: Problem | null = null;
		// the file grew, or the gap is no longer free: what is shown is out of
		// date (only with one file: in a queue it went elsewhere)
		const gapTaken = c.errors.some((e) => e.code === 'gap_taken');
		if (gapTaken) {
			const [f] = this.copyQueue;
			const size = await api.fileSize(f.path, this.drive!.device).catch(() => f.size);
			this.copyQueue = [{ ...f, size }];
		}
		if (c.exit === 0 || c.exit === 3 || result || files.copied.length || gapTaken) {
			const again = await this.check();
			after = again && again.exit === 0 ? analysisFrom(again.events) : null;
			if (!after) unread = again ? problemOf(again) : this.problem;
			this.problem = null;
			// without it there is no map: the old one is not the drive's any more
			this.analysis = after;
		}
		// Still held: mounted again when going back to the list.
		const released = await this.heldState();
		this.released = released;
		this.finishing = false;

		// The stop sent on a changed plan may arrive after some moves, or
		// after a short run has finished: then show what was done. A run that
		// ended with an error before stopping shows that error.
		const wrote = !!result && (result.steps > 0 || result.marked_contiguous > 0);
		if (mismatch && c.exit === 3 && !wrote) {
			this.fail({ code: 'plan_changed', message: '' }, '', true);
			this.screen = 'analysis';
			return;
		}
		if (c.exit !== 0 && c.exit !== 3) {
			if (kind === 'copy' && this.analysis) {
				// a problem of one file is said next to it, in the queue
				this.copyProblem = onlyThatFile(c.errors) ? null : problemOf(c);
				this.screen = 'copy';
				return;
			}
			this.failFrom(c, true);
			this.screen = 'analysis';
			return;
		}
		this.work = {
			kind,
			exit: c.exit,
			result,
			recheck,
			failed: c.events.filter((e) => e.event === 'not_defragmented').length,
			elapsed,
			before,
			after,
			unread,
			released,
			planChanged: mismatch,
			...files
		};
		this.screen = 'result';
	}

	// ---- 6 · recover ----------------------------------------------------

	async recover() {
		this.problem = null;
		this.busy = true;
		let c: Collected;
		try {
			c = await this.collect(['recover', this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.fail(api.codeOf(e));
			return;
		}
		if (this.closing) {
			this.busy = false;
			return;
		}
		const r = first<RecoverEv>(c.events, 'recover');
		if (c.exit !== 0) {
			this.failFrom(c);
			const code = c.errors.at(-1)?.code;
			if (c.exit === 1 && (code === 'inconsistent' || code === 'journal')) {
				// recover cannot do it (a retry fails the same way): let go of
				// it for the system's repair, busy until then so that no Retry
				// runs meanwhile.
				await this.release(false);
				this.recoverKind = 'fsck';
			}
			this.busy = false;
			return;
		}
		if (r && r.dirty) {
			// Still dirty: left unmounted for fsck.
			await this.toDirty();
			this.busy = false;
			return;
		}
		this.busy = false;
		// Kept open: analyze() reads it again without a mount in between.
		await this.analyze();
		if (r?.found && this.screen === 'analysis' && this.analysis) this.repaired = r;
	}

	// ---- 7 · copy -------------------------------------------------------

	openCopy() {
		this.repaired = null;
		this.formatted = null;
		this.copyProblem = null;
		this.copyOverwrite = false;
		this.copyPick = null;
		if (!this.analysis?.folders.includes(this.copyDest)) this.copyDest = '/';
		this.screen = 'copy';
	}

	/** Adds the files the user picks to the queue. One that cannot be read
	 * is said and left out; the others go in. */
	async pickCopySources() {
		const paths = await this.pick(true);
		if (!paths.length) return;
		this.copyProblem = null;
		const picked: CopySource[] = [];
		for (const path of paths) {
			try {
				const size = await api.fileSize(path, this.drive!.device);
				picked.push({ path, name: base(path), dir: dirOf(path), size });
			} catch (e) {
				const p = api.codeOf(e);
				const all: (string | undefined)[] = [this.copyProblem?.message, path, p.message];
				this.copyProblem = { ...p, message: all.filter(Boolean).join('\n') };
			}
		}
		if (this.screen !== 'copy') return;
		this.copyPick = null;
		this.copyQueue = addToQueue(this.copyQueue, picked);
	}

	/** Something the last errors may have depended on is different now. */
	forgetCopyProblems() {
		this.copyQueue = this.copyQueue.map(({ problem: _, ...f }) => f);
	}

	removeCopySource(path: string) {
		this.copyPick = null;
		this.copyCut = null; // it says that the others are in the queue
		this.copyQueue = this.copyQueue.filter((f) => f.path !== path);
	}

	/** Chooses the gap at map cell `cell`; the smallest the file fits in, if
	 * the cell reaches several. */
	pickGapAt(cell: number) {
		const a = this.analysis;
		if (!a?.map) return;
		const g = smallestGap(a.gaps, this.copyClusters, ...clustersOf(cell, a.map.per));
		if (g) this.copyPick = g.start;
	}

	/** Chooses the gap `by` places further on the drive (-1, 1). */
	stepGap(by: number) {
		const g = this.copyGaps[this.copyGaps.findIndex((x) => x.start === this.copyGap?.start) + by];
		if (g) this.copyPick = g.start;
	}

	resetGap() {
		this.copyPick = null;
	}

	/** Copies the queue, one file after another. A file that fails for a
	 * reason of its own is skipped; a problem of the drive ends the work. The
	 * files copied leave the queue; the others stay in it. */
	async copy() {
		this.forgetCopyProblems();
		const files = this.copyQueue;
		if (!files.length) return;
		// where the map shows them; 0, an empty file, takes no clusters
		const starts = this.copyGap ? [this.copyGap.start] : this.copyPlaces.map((p) => p.start);
		const before = this.analysis;
		const total = files.reduce((n, f) => n + f.size, 0);
		// the folder form (trailing '/'): the engine adds the file's name, and a
		// folder of that name is an error ('exists'), not a folder to copy into
		const dest = this.copyDest === '/' ? '/' : this.copyDest + '/';
		this.copyProblem = null;
		this.work = null;
		this.copyCut = null;
		this.copyCount = files.length;
		this.startProgress('copy', { written: total, verified: total, steps: files.length });
		const t0 = performance.now();
		const copied: CopySource[] = [];
		const left: CopySource[] = [];
		let offset = 0; // bytes of the files before this one, copied or not
		let end!: Collected; // the run that says how the work ended
		let undone = false;
		for (const [i, f] of files.entries()) {
			this.copyAt = i;
			this.copyName = f.name;
			this.samples = []; // one that failed half-way counts as a whole one
			const waited = (performance.now() - t0) / 1000;
			const run = (start: number) =>
				this.collect(
					[
						'copy',
						'-y',
						...(this.copyOverwrite ? ['--overwrite'] : []),
						...(start ? ['--start', String(start)] : []),
						f.path,
						`${this.drive!.device}:${dest}`
					],
					(e) => {
						if (e.event !== 'progress') return;
						const p = e as unknown as ProgressEv;
						this.onProgress(
							{
								...p,
								bytes_copied: offset + p.bytes_copied,
								bytes_verified: offset + (p.bytes_verified ?? 0),
								bytes_total: total,
								elapsed: waited + p.elapsed
							},
							i + 1
						);
					}
				);
			let c: Collected;
			try {
				c = await run(starts[i]);
				if (files.length > 1 && c.errors.some((e) => e.code === 'gap_taken')) {
					// the folder grew into it with an earlier file, and nothing was
					// written: this one goes to the smallest gap there is now
					c = this.stopping || this.closing ? { ...c, exit: 3, errors: [] } : await run(0);
				}
			} catch (e) {
				this.copyQueue = [...left, ...files.slice(i)];
				if (copied.length) this.copyCut = { done: copied.length, of: files.length };
				this.copyProblem = api.codeOf(e);
				this.screen = 'copy';
				return;
			}
			offset += f.size;
			if (c.exit !== 0) this.remaining.jump(); // the rest of it was not copied
			if (c.exit === 0) {
				copied.push(f);
				end = c;
			} else if (c.done && onlyThatFile(c.errors)) {
				left.push({ ...f, problem: problemOf(c) });
				if (!copied.length) end = c;
			} else {
				left.push(...files.slice(i));
				end = c;
				undone = c.exit === 3;
				if (!undone && copied.length) this.copyCut = { done: copied.length, of: files.length };
				break;
			}
			if ((this.stopping || this.closing) && i + 1 < files.length) {
				// stopped just as this file ended: the next one does not start
				left.push(...files.slice(i + 1));
				end = { ...c, exit: 3 };
				break;
			}
		}
		this.copyQueue = left;
		await this.afterWork('copy', end, before, false, { copied, left, undone, dest: this.copyDest });
	}

	// ---- 8 · format -----------------------------------------------------

	/** The size to start with for `fs`: the one chosen if it fits, else the
	 * engine's default (64 KB, or the largest below it that fits). */
	private unitFor(fs: FormatFs) {
		const s = this.formatSizes[fs];
		if (s?.sizes.some((x) => x.ok && x.unit === this.formatUnit)) return this.formatUnit;
		return s?.default ?? 64 * 1024;
	}

	setFormatFs(fs: FormatFs) {
		this.formatFs = fs;
		this.formatUnit = this.unitFor(fs);
	}

	/** The format screen: asks the engine which cluster sizes fit (format
	 * -n, which writes nothing), on the drive already open, or opens it. */
	async openFormat() {
		this.repaired = null;
		this.formatted = null;
		this.formatProblem = null;
		this.formatHalf = false;
		this.formatAsk = false;
		this.formatSizes = {};
		this.screen = 'format';
		this.busy = true;
		if (!(await this.openDrive()) || this.closing) {
			this.busy = false;
			if (this.problem) {
				this.formatProblem = this.problem;
				this.problem = null;
			}
			return;
		}
		let c: Collected;
		try {
			c = await this.collect(['format', '-n', this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.formatProblem = api.codeOf(e);
			return;
		}
		this.busy = false;
		if (c.exit !== 0) {
			this.formatProblem = problemOf(c);
			return;
		}
		const sizes: Partial<Record<FormatFs, FormatSizesEv>> = {};
		for (const e of c.events) if (e.event === 'format_sizes') sizes[e.fs as FormatFs] = e as unknown as FormatSizesEv;
		this.formatSizes = sizes;
		// Keep the drive's file system if it is one of the two and fits; else
		// exFAT (any size of drive), else FAT32.
		const now = this.fs === 'FAT32' || this.fs === 'exFAT' ? (this.fs as FormatFs) : 'exFAT';
		const fits = (fs: FormatFs) => sizes[fs]?.default != null;
		this.formatFs = fits(now) ? now : fits('exFAT') ? 'exFAT' : 'FAT32';
		this.formatUnit = sizes[this.formatFs]?.default ?? 64 * 1024;
		this.formatLabel = this.analysis?.info.label || this.drive?.label || '';
		if (this.formatFs === 'FAT32') this.formatLabel = this.formatLabel.toUpperCase();
	}

	/** Formats the drive as chosen, then reads it again (still held: it is
	 * mounted again when going back to the list). */
	async format() {
		this.formatAsk = false;
		this.formatProblem = null;
		this.formatHalf = false;
		this.formatting = true;
		this.formatDone = 0;
		this.formatTotal = 0;
		this.busy = true;
		let c: Collected;
		try {
			c = await this.collect(
				[
					'format',
					'-y',
					'--type',
					this.formatFs === 'FAT32' ? 'fat32' : 'exfat',
					'--unit',
					String(this.formatUnit),
					'--label',
					this.formatLabel,
					this.drive!.device
				],
				(e) => {
					if (e.event === 'progress' && e.phase === 'format') {
						this.formatDone = e.bytes_copied;
						this.formatTotal = e.bytes_total;
					}
				}
			);
		} catch (e) {
			this.formatting = false;
			this.busy = false;
			this.formatProblem = api.codeOf(e);
			return;
		}
		this.formatting = false;
		this.busy = false;
		if (this.closing) return;
		const made = first<FormatEv>(c.events, 'format');
		if (c.exit !== 0 || !made) {
			this.formatProblem = problemOf(c);
			// said just before writing: what was on the drive may be gone
			this.formatHalf = !!made;
			if (made) this.analysis = null;
			this.released = await this.heldState();
			return;
		}
		this.analysis = null;
		this.copyCut = null;
		this.drive = { ...this.drive!, fs: made.fs, label: made.label };
		await this.analyze();
		if (this.screen === 'analysis' && this.analysis) this.formatted = made;
	}

	// ---- closing --------------------------------------------------------

	async stopAndClose() {
		this.closing = true;
		api.stopEngine();
		await this.current;
		// Rust lets go of the drive and mounts it again, unless it must stay
		// unmounted (keep policy in src-tauri/src/engine.rs).
		await api.quit();
	}
}

export const app = new App();
