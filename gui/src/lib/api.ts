// The Rust side (src-tauri) and the engine's JSON events (rust/engine/src/lib.rs).
import { Channel, invoke } from '@tauri-apps/api/core';

export interface Drive {
	device: string;
	/** FAT12, FAT16 or FAT32 (Linux, when udisks2 knows it), FAT (macOS, or
	 * not known: the check gives it) or exFAT; '' for an image not yet read */
	fs: string;
	label: string;
	mounted_at: string;
	size: number;
	removable: boolean;
	/** a disk image file opened by the user (not from udisks2/list) */
	image?: boolean;
}

export interface Platform {
	lang: string;
	os: string;
	version: string;
}

export interface Info {
	device: string;
	fs: string;
	label: string;
	cluster_size: number;
	clusters: number;
	total_bytes: number;
	free_bytes: number;
	files: number;
	folders: number;
	free_pieces: number;
	largest_free: number;
	lost_clusters: number;
	bad_clusters: number;
	/** 'solid' only when sure the drive has no moving parts (engine event info) */
	media?: 'hdd' | 'solid' | 'unknown';
}
export interface Fragmentation {
	files: number;
	folders: number;
	bytes: number;
	pieces: number;
	unflagged: number;
	left_in_place: number;
	listed: number;
}
export interface FileEv {
	path: string;
	folder: boolean;
	size: number;
	pieces: number;
	movable: boolean;
	unflagged: boolean;
}
export interface MapEv {
	per: number;
	cluster_size: number;
	clusters: number;
	cells: string;
}
export interface PlanEv {
	defragment: number;
	mark_contiguous: number;
	consolidate: boolean;
	nothing_to_do: boolean;
	dry_run: boolean;
}
export interface ResultEv {
	dry_run: boolean;
	stopped: boolean;
	defragmented: number;
	failed: number;
	bytes_copied: number;
	steps: number;
	packed: number;
	marked_contiguous: number;
	elapsed: number;
}
/** defrag progress has the fields marked "defrag"; copy progress (phase
 * "copy") has bytes_total instead */
export interface ProgressEv {
	phase: string;
	/** defrag */
	path?: string;
	/** defrag */
	item?: number;
	/** defrag */
	items?: number;
	bytes_copied: number;
	/** copy */
	bytes_total?: number;
	/** defrag */
	files_done?: number;
	/** defrag */
	files_packed?: number;
	/** defrag */
	steps?: number;
	elapsed: number;
	stopping: boolean;
	/** defrag */
	cells?: string;
}
export interface CopyEv {
	source: string;
	dest: string;
	size: number;
	first_cluster: number;
	clusters: number;
	replace: boolean;
	dry_run: boolean;
}
export interface RecheckEv {
	consistent: boolean;
	fragmented: number;
}
export interface RecoverEv {
	found: boolean;
	dirty: boolean;
	/** with found */
	steps?: number;
	rolled_back?: boolean;
	released_clusters?: number;
	resynced?: boolean;
	/** the volume was changed since the cut (marked clean): the step was left as it was */
	system_changed?: boolean;
}
/** One cluster size of a format_sizes event (engine: format -n). */
export interface FormatSize {
	unit: number;
	ok: boolean;
	clusters?: number;
	/** 'unit': the file system has no such size, or it is below the
	 * sector size; 'too_small' / 'too_big': too few or too many clusters */
	reason?: 'unit' | 'too_small' | 'too_big';
}
export interface FormatSizesEv {
	fs: 'FAT32' | 'exFAT';
	sector_size: number;
	volume_bytes: number;
	/** 64 KB, or the largest below it that fits; null: none fits */
	default: number | null;
	sizes: FormatSize[];
}
export interface FormatEv {
	fs: 'FAT32' | 'exFAT';
	cluster_size: number;
	clusters: number;
	total_bytes: number;
	label: string;
	dry_run: boolean;
}
export interface Problem {
	code: string;
	message: string;
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type Ev = { v: number; event: string } & Record<string, any>;

export interface RunEnd {
	exit: number;
	stderr: string;
	/** the engine sent "done": false if it died */
	done: boolean;
}

export const platform = () => invoke<Platform>('platform');
export const listDrives = (all: boolean) => invoke<Drive[]>('list_drives', { all });
// Each run gets an id: a stop is for the latest run only, also if it comes
// before that run has started, and never stops a later one.
let runId = 0;
export const stopCli = () => invoke<void>('stop_cli', { id: runId });
/** Opens a real device once, asking the system for permission; rejects with
 * "permission" if the user said no. */
export const openDrive = (device: string) => invoke<void>('open_drive', { device });
/** How going back to the list will leave the drive. */
export const driveState = (device: string) => invoke<'later' | 'kept' | 'none'>('drive_state', { device });
export const releaseDrive = (device: string, remount: boolean) =>
	invoke<'ok' | 'none' | 'kept'>('release_drive', { device, remount });
/** With `device`, a file on that drive is refused (source_on_dest). */
export const fileSize = (path: string, device: string | null = null) =>
	invoke<number>('file_size', { path, device });
export const isDevice = (path: string) => invoke<boolean>('is_device', { path });
export const onFatVolume = (path: string) => invoke<boolean>('on_fat_volume', { path });
export const quit = () => invoke<void>('quit');
export const openRepo = () => invoke<void>('open_repo');

/** Runs the engine; `onEvent` gets each JSON line as it comes. Rejects with a
 * code (not_open, busy_app…) if the app could not even start it; `again`
 * starts that run once more, under the same id. */
export async function runCli(
	args: string[],
	device: string | null,
	onEvent: (e: Ev) => void,
	again = false
): Promise<RunEnd> {
	const ch = new Channel<Ev>();
	// The channel's last messages can arrive after the command has
	// returned: wait for "done" (always the engine's last event), or a
	// moment if it never comes (it died: end.done says so).
	let gotDone: () => void = () => {};
	const done = new Promise<void>((r) => (gotDone = r));
	ch.onmessage = (e) => {
		onEvent(e);
		if (e.event === 'done') gotDone();
	};
	const end = await invoke<RunEnd>('run_cli', { id: again ? runId : ++runId, args, device, onEvent: ch });
	await Promise.race([done, new Promise((r) => setTimeout(r, 3000))]);
	return end;
}

/** Problem codes from a rejected invoke ("open_failed: …" → open_failed);
 * any other text (an OS error) is code "error" with that text. */
export function codeOf(e: unknown): Problem {
	const s = String(e);
	const code = s.split(':')[0].trim();
	if (!/^[a-z_]+$/.test(code)) return { code: 'error', message: s };
	return { code, message: s === code ? '' : s };
}
