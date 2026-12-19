// What the window shows and the work behind it. Every action runs the engine
// (api.runCli) and turns its JSON events into state; the screens only read.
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
	CopyEv,
	Drive,
	Ev,
	FileEv,
	FormatEv,
	FormatSizesEv,
	Fragmentation,
	Info,
	MapEv,
	PlanEv,
	Problem,
	ProgressEv,
	RecheckEv,
	RecoverEv,
	ResultEv
} from './api';
import { setLang, t } from './i18n/index.svelte';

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
}

/** What one engine run said. */
interface Collected {
	exit: number;
	/** the engine sent "done" (as Rust saw it) */
	done: boolean;
	stderr: string;
	events: Ev[];
	errors: Problem[];
	warnings: Problem[];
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
	/** mounted again when going back to the list ('later'), nothing to
	 * mount, kept unmounted (the app found a problem), or mounting failed */
	remount: Released;
	/** the drive changed after the dry run: stopped as soon as that was seen */
	planChanged: boolean;
	copy?: { name: string; dir: string; size: number };
}

/** How release() left the drive: 'ok' (mounted again), 'none' (nothing to
 * mount: the app did not unmount it, or an image), 'kept' unmounted after a
 * run that found a problem, or mounting 'failed'; 'later': still held, it
 * is mounted again when going back to the list. */
export type Released = 'ok' | 'none' | 'kept' | 'failed' | 'later';

/** The line that says how the drive was left; with `mounted`, also that it
 * was mounted again. */
export function releasedNote(r: Released, mounted = false) {
	if (r === 'kept') return t('result.kept');
	if (r === 'failed') return t('result.notMounted');
	if (r === 'later') return t('result.mountLater');
	return mounted && r === 'ok' ? t('result.mounted') : '';
}

export interface CopySource {
	path: string;
	name: string;
	dir: string;
	size: number;
}

export const base = (p: string) => p.slice(p.lastIndexOf('/') + 1);
export const dirOf = (p: string) => p.slice(0, p.lastIndexOf('/')) || '/';

function analysisFrom(events: Ev[]): Analysis | null {
	const info = events.find((e) => e.event === 'info') as unknown as Info | undefined;
	if (!info) return null;
	return {
		info,
		frag: (events.find((e) => e.event === 'fragmentation') as unknown as Fragmentation) ?? null,
		files: events.filter((e) => e.event === 'file') as unknown as FileEv[],
		folders: events.filter((e) => e.event === 'folder').map((e) => e.path as string),
		map: (events.find((e) => e.event === 'map') as unknown as MapEv) ?? null
	};
}

class App {
	os = $state('linux');
	version = $state('');
	ready = $state(false);

	screen = $state<Screen>('drives');

	// 1 · drives
	drives = $state<Drive[]>([]);
	drivesLoading = $state(false);
	drivesProblem = $state<Problem | null>(null);
	showAll = $state(false);
	private listSeq = 0;

	// the drive being worked on
	drive = $state<Drive | null>(null);
	analysis = $state<Analysis | null>(null);
	busy = $state(false); // an engine run the screen waits for (analysis, plan, recover)
	problem = $state<Problem | null>(null);
	problemDuringWork = $state(false);
	details = $state('');
	/** how the drive was left with the problem shown (analysis or copy screen) */
	released = $state<Released>('ok');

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

	// 7 · copy
	copySource = $state<CopySource | null>(null);
	copyDest = $state('/');
	copyOverwrite = $state(false);
	copyProblem = $state<Problem | null>(null);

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
	/** what the last format made, shown on the analysis that follows it */
	formatted = $state<FormatEv | null>(null);

	// closing the window with work in progress
	closeAsked = $state(false);
	closing = $state(false);
	private current: Promise<api.RunEnd | null> | null = null;

	async init() {
		const p = await api.platform();
		setLang(p.lang);
		this.os = p.os;
		this.version = p.version;
		this.ready = true;
		await listen('close-requested', () => {
			if (this.closing) return;
			this.closeAsked = true;
		});
		await this.refresh();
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

	// ---- running the engine ---------------------------------------------

	private async collect(args: string[], onEvent?: (e: Ev) => void): Promise<Collected> {
		const c: Collected = { exit: -1, done: false, stderr: '', events: [], errors: [], warnings: [] };
		const dev = this.drive!.device;
		const start = (again = false) =>
			api.runCli(
				args,
				dev,
				(e) => {
					c.events.push(e);
					if (e.event === 'error') c.errors.push({ code: e.code, message: e.message });
					if (e.event === 'warning') c.warnings.push({ code: e.code, message: e.message });
					onEvent?.(e);
				},
				again
			);
		// The drive was unplugged and plugged in again (the old descriptor no
		// longer reads): open it again, which asks for the password again,
		// and run it again as the same run, so that a Stop pressed meanwhile
		// still stops it. Closing while the system asks: no new run, which stopAndClose
		// could not stop (its stop went to the run that failed).
		const run = start().catch(async (e) => {
			if (api.codeOf(e).code !== 'not_open' || this.closing) throw e;
			await api.openDrive(dev);
			if (this.closing) throw e;
			return start(true);
		});
		this.current = run.catch(() => null);
		const end = await run;
		this.current = null;
		c.exit = end.exit;
		c.done = end.done;
		c.stderr = end.stderr;
		return c;
	}

	private fail(p: Problem, details = '', duringWork = false) {
		this.problem = p;
		this.details = details || p.message;
		this.problemDuringWork = duringWork;
	}

	/** The engine run died (a panic, or the app was killed): it sent no "done". */
	private died(c: Collected) {
		return c.exit < 0 || !c.done;
	}

	/** How going back to the list will leave the held drive. */
	private async heldState(): Promise<Released> {
		if (!this.isDevice) return 'none';
		try {
			return await api.driveState(this.drive!.device);
		} catch {
			return 'none';
		}
	}

	private failFrom(c: Collected, duringWork = false) {
		const e = c.errors[c.errors.length - 1];
		if (e) this.fail(e, c.stderr, duringWork);
		else if (this.died(c))
			this.fail({ code: 'crashed', message: '' }, c.stderr, duringWork);
		else this.fail({ code: 'error', message: '' }, c.stderr, duringWork);
	}

	/** Lets go of the drive; with `remount`, mounts it again if the app
	 * unmounted it, unless it keeps it unmounted after a run that found a
	 * problem ('kept'). */
	private async release(remount: boolean): Promise<Released> {
		if (!this.isDevice) return 'none';
		try {
			return await api.releaseDrive(this.drive!.device, remount);
		} catch {
			return 'failed';
		}
	}

	/** Opens the drive for the runs that follow, once (nothing to do if it
	 * is open): the system asks for the password. If the user says no,
	 * nothing was changed and the window goes back to the drive list. */
	private async openDrive(): Promise<boolean> {
		if (!this.isDevice) return true;
		const run = api.openDrive(this.drive!.device);
		this.current = run.then(
			() => null,
			() => null
		);
		try {
			await run;
			return true;
		} catch (e) {
			const p = api.codeOf(e);
			if (p.code === 'permission' && !this.closing) {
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

	async refresh() {
		// Only the latest of overlapping calls sets the list.
		const n = ++this.listSeq;
		this.drivesLoading = true;
		this.drivesProblem = null;
		let drives: Drive[] = [];
		let problem: Problem | null = null;
		try {
			drives = await api.listDrives(this.showAll);
		} catch (e) {
			problem = api.codeOf(e);
		}
		if (n !== this.listSeq) return;
		this.drives = drives;
		this.drivesProblem = problem;
		this.drivesLoading = false;
	}

	async toggleAll(v: boolean) {
		this.showAll = v;
		await this.refresh();
	}

	async openImage() {
		const path = await openDialog({ multiple: false, directory: false });
		if (typeof path !== 'string') return;
		let size = 0;
		try {
			size = await api.fileSize(path);
		} catch {
			/* the engine says what is wrong */
		}
		const image = !(await api.isDevice(path));
		this.choose({ device: path, fs: '', label: base(path), mounted_at: '', size, removable: true, image });
	}

	choose(d: Drive) {
		this.drive = d;
		this.analysis = null;
		this.plan = null;
		this.work = null;
		this.consolidate = false;
		this.copySource = null;
		this.analyze();
	}

	async backToDrives() {
		if (this.busy) return;
		await this.release(true);
		this.repaired = null;
		this.formatted = null;
		this.drive = null;
		this.analysis = null;
		this.problem = null;
		this.released = 'ok';
		this.screen = 'drives';
		await this.refresh();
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

	/** check --map --json: the volume, what is in pieces, the folders, the map. */
	private async check(): Promise<Collected | null> {
		try {
			return await this.collect(['check', '--map', '--json', this.drive!.device]);
		} catch (e) {
			this.fail(api.codeOf(e));
			return null;
		}
	}

	async analyze() {
		this.screen = 'analysis';
		this.repaired = null;
		this.formatted = null;
		this.problem = null;
		this.released = 'ok';
		this.work = null;
		this.busy = true;
		if (this.drive!.image) {
			let onFat = false;
			try {
				onFat = await api.onFatVolume(this.drive!.device);
			} catch (e) {
				this.busy = false;
				this.fail(api.codeOf(e));
				return;
			}
			if (onFat) {
				// The engine would take it for a file on that drive and work on the drive.
				this.busy = false;
				this.fail({ code: 'image_on_fat', message: '' });
				return;
			}
		}
		// closing the window while the system asked: quit lets the drive go
		if (!(await this.openDrive()) || this.closing) {
			this.busy = false;
			return;
		}
		// busy until the drive is let go, so that no Retry or Back runs
		// while it is being mounted again
		const c = await this.check();
		if (!c) {
			this.busy = false;
			return;
		}
		const codes = c.warnings.map((w) => w.code);
		if (codes.includes('interrupted_run') || codes.includes('interrupted_clean')) {
			// Kept open (and unmounted) for the repair.
			this.busy = false;
			this.recoverKind = 'interrupted';
			this.recoverClean = !codes.includes('interrupted_run');
			this.screen = 'recover';
			return;
		}
		if (codes.includes('dirty') || c.errors.some((e) => e.code === 'dirty')) {
			await this.toDirty();
			this.busy = false;
			return;
		}
		const a = analysisFrom(c.events);
		if (c.exit !== 0 || !a) {
			this.analysis = null;
			this.busy = false;
			this.failFrom(c);
			return;
		}
		this.busy = false;
		this.analysis = a;
	}

	// ---- 3 · plan -------------------------------------------------------

	private consolidateArgs() {
		return this.consolidate ? ['-c'] : [];
	}

	async makePlan() {
		this.repaired = null;
		this.screen = 'plan';
		this.problem = null;
		this.released = 'ok';
		this.work = null;
		this.plan = null;
		this.planResult = null;
		this.busy = true;
		let c: Collected;
		try {
			c = await this.collect(['defrag', '-n', ...this.consolidateArgs(), '--json', this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.fail(api.codeOf(e));
			this.screen = 'analysis';
			return;
		}
		this.busy = false;
		const plan = c.events.find((e) => e.event === 'plan') as unknown as PlanEv | undefined;
		const res = c.events.find((e) => e.event === 'result') as unknown as ResultEv | undefined;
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
		if (a) this.analysis = { ...a, folders: this.analysis?.folders ?? [], map: a.map ?? this.analysis?.map ?? null };
		this.plan = plan;
		this.planResult = res ?? null;
	}

	// ---- 4 · work -------------------------------------------------------

	private startProgress(kind: 'defrag' | 'copy') {
		this.kind = kind;
		this.progress = null;
		this.cells = this.analysis?.map?.cells ?? '';
		this.stopping = false;
		this.finishing = false;
		this.speed = 0;
		this.samples = [];
		this.problem = null;
		this.released = 'ok';
		this.screen = 'progress';
	}

	private onProgress(p: ProgressEv) {
		this.progress = p;
		if (p.cells) this.cells = p.cells;
		if (p.stopping) this.stopping = true;
		// speed over the last ~3 s
		this.samples.push({ t: p.elapsed, b: p.bytes_copied });
		while (this.samples.length > 2 && p.elapsed - this.samples[0].t > 3) this.samples.shift();
		const a = this.samples[0];
		const dt = p.elapsed - a.t;
		if (dt > 0.5) this.speed = (p.bytes_copied - a.b) / dt;
	}

	async defragment() {
		const dry = this.plan;
		const before = this.analysis;
		this.startProgress('defrag');
		let mismatch = false;
		let c: Collected;
		try {
			c = await this.collect(['defrag', '-y', ...this.consolidateArgs(), '--json', this.drive!.device], (e) => {
				if (e.event === 'plan' && dry) {
					// Compare the counts of files only (the real run reserves room
					// for the on-disk journal, so bytes and steps may differ).
					if (e.defragment !== dry.defragment || e.mark_contiguous !== dry.mark_contiguous) {
						mismatch = true;
						api.stopCli();
					}
				}
				if (e.event === 'progress') this.onProgress(e as unknown as ProgressEv);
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
		api.stopCli();
	}

	/** After a run that may have written: read the volume again for the
	 * "now" figures; the drive stays held (mounted again when going back). */
	private async afterWork(kind: 'defrag' | 'copy', c: Collected, before: Analysis | null, mismatch = false) {
		this.finishing = true;
		const result = (c.events.find((e) => e.event === 'result') as unknown as ResultEv) ?? null;
		const recheck = (c.events.find((e) => e.event === 'recheck') as unknown as RecheckEv) ?? null;
		const last = this.progress;

		if (c.exit === 4) {
			// A write failed half-way: recover first, still held, unmounted.
			this.finishing = false;
			this.recoverKind = 'interrupted';
			this.recoverClean = false;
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
		if (this.died(c)) {
			// The engine run died (a panic), also after a changed plan (a move
			// may have been cut off): read the volume again, still held, which
			// shows the repair screen if a move was left half-done.
			this.finishing = false;
			await this.analyze();
			if (this.screen === 'analysis') this.failFrom(c, true);
			return;
		}

		let after: Analysis | null = null;
		if (c.exit === 0 || c.exit === 3) {
			const again = await this.check();
			after = again && again.exit === 0 ? analysisFrom(again.events) : null;
			if (after) this.analysis = after;
		}
		// Still held: mounted again when going back to the list.
		const remount = await this.heldState();
		this.released = remount;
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
			if (kind === 'copy') {
				this.copyProblem = c.errors[c.errors.length - 1] ?? { code: 'error', message: c.stderr };
				this.screen = 'copy';
				return;
			}
			this.failFrom(c, true);
			this.screen = 'analysis';
			return;
		}
		const copyEv = c.events.find((e) => e.event === 'copy') as unknown as CopyEv | undefined;
		this.work = {
			kind,
			exit: c.exit,
			result,
			recheck,
			failed: c.events.filter((e) => e.event === 'not_defragmented').length,
			elapsed: result?.elapsed ?? last?.elapsed ?? 0,
			before,
			after,
			remount,
			planChanged: mismatch,
			copy: copyEv ? { name: base(copyEv.dest), dir: dirOf(copyEv.dest), size: copyEv.size } : undefined
		};
		this.screen = 'result';
	}

	// ---- 6 · recover ----------------------------------------------------

	async recover() {
		this.problem = null;
		this.busy = true;
		let c: Collected;
		try {
			c = await this.collect(['recover', '--json', this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.fail(api.codeOf(e));
			return;
		}
		if (this.closing) {
			this.busy = false;
			return;
		}
		const r = c.events.find((e) => e.event === 'recover') as unknown as RecoverEv | undefined;
		if (c.exit !== 0) {
			this.failFrom(c);
			const code = c.errors[c.errors.length - 1]?.code;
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
		this.copyProblem = null;
		this.copyOverwrite = false;
		if (!this.analysis?.folders.includes(this.copyDest)) this.copyDest = '/';
		this.screen = 'copy';
	}

	async pickCopySource() {
		const path = await openDialog({ multiple: false, directory: false });
		if (typeof path !== 'string') return;
		let size = 0;
		try {
			size = await api.fileSize(path, this.drive!.device);
		} catch (e) {
			this.copyProblem = api.codeOf(e);
			this.copySource = null;
			return;
		}
		this.copyProblem = null;
		this.copySource = { path, name: base(path), dir: dirOf(path), size };
	}

	async copy() {
		const src = this.copySource;
		if (!src) return;
		const before = this.analysis;
		// the folder form (trailing '/'): the engine adds the file's name, and a
		// folder of that name is an error ('exists'), not a folder to copy into
		const dest = this.copyDest === '/' ? '/' : this.copyDest + '/';
		this.copyProblem = null;
		this.work = null;
		this.startProgress('copy');
		let c: Collected;
		try {
			c = await this.collect(
				[
					'copy',
					'-y',
					...(this.copyOverwrite ? ['--overwrite'] : []),
					'--json',
					src.path,
					`${this.drive!.device}:${dest}`
				],
				(e) => {
					if (e.event === 'progress') this.onProgress(e as unknown as ProgressEv);
				}
			);
		} catch (e) {
			this.copyProblem = api.codeOf(e);
			this.screen = 'copy';
			return;
		}
		await this.afterWork('copy', c, before);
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
			c = await this.collect(['format', '-n', '--json', this.drive!.device]);
		} catch (e) {
			this.busy = false;
			this.formatProblem = api.codeOf(e);
			return;
		}
		this.busy = false;
		if (c.exit !== 0) {
			this.formatProblem = c.errors[c.errors.length - 1] ?? { code: this.died(c) ? 'crashed' : 'error', message: c.stderr };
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
		this.formatUnit = 64 * 1024;
		this.formatUnit = this.unitFor(this.formatFs);
		this.formatLabel = this.analysis?.info.label || this.drive?.label || '';
		if (this.formatFs === 'FAT32') this.formatLabel = this.formatLabel.toUpperCase();
	}

	/** Formats the drive as chosen, then reads it again (still held: it is
	 * mounted again when going back to the list). */
	async format() {
		this.formatAsk = false;
		this.formatProblem = null;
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
					'--json',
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
		const made = (c.events.find((e) => e.event === 'format') as unknown as FormatEv) ?? null;
		if (c.exit !== 0 || !made) {
			this.formatProblem = c.errors[c.errors.length - 1] ?? { code: this.died(c) ? 'crashed' : 'error', message: c.stderr };
			this.released = await this.heldState();
			return;
		}
		this.analysis = null;
		this.drive = { ...this.drive!, fs: made.fs, label: made.label };
		await this.analyze();
		if (this.screen === 'analysis' && this.analysis) this.formatted = made;
	}

	// ---- closing --------------------------------------------------------

	async stopAndClose() {
		this.closing = true;
		api.stopCli();
		await this.current;
		// Rust lets go of the drive and mounts it again, unless the run
		// found a problem (a write failed half-way: it waits for recover).
		await api.quit();
	}
}

export const app = new App();
