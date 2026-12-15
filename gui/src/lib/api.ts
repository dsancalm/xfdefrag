// The Rust side (src-tauri) and the CLI's JSON events (docs/json.md).
import { Channel, invoke } from '@tauri-apps/api/core';

export interface Drive {
	device: string;
	/** FAT12, FAT16, FAT32, FAT (exact type known after check) or exFAT; '' for an image not yet read */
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
export interface ProgressEv {
	phase: string;
	path: string;
	item: number;
	items: number;
	bytes_copied: number;
	bytes_total?: number;
	files_done: number;
	files_packed: number;
	steps: number;
	elapsed: number;
	stopping: boolean;
	cells?: string;
}
export interface RecheckEv {
	consistent: boolean;
	fragmented: number;
}
export interface RecoverEv {
	found: boolean;
	dirty: boolean;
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
}

export const platform = () => invoke<Platform>('platform');
export const listDrives = (all: boolean) => invoke<Drive[]>('list_drives', { all });
export const stopCli = () => invoke<void>('stop_cli');
export const releaseDrive = (device: string, remount: boolean) =>
	invoke<boolean>('release_drive', { device, remount });
export const fileSize = (path: string) => invoke<number>('file_size', { path });
export const quit = (remount: boolean) => invoke<void>('quit', { remount });

/** Runs the CLI; `onEvent` gets each JSON line as it comes. Rejects with a
 * code (permission, busy, no_udisks…) if the app could not even start it. */
export async function runCli(
	args: string[],
	device: string | null,
	onEvent: (e: Ev) => void
): Promise<RunEnd> {
	const ch = new Channel<Ev>();
	// The channel's last messages can arrive after the command has
	// returned: wait for "done" (always the CLI's last line), or a moment
	// if it never comes (the CLI died).
	let gotDone: () => void = () => {};
	const done = new Promise<void>((r) => (gotDone = r));
	ch.onmessage = (e) => {
		onEvent(e);
		if (e.event === 'done') gotDone();
	};
	const end = await invoke<RunEnd>('run_cli', { args, device, onEvent: ch });
	await Promise.race([done, new Promise((r) => setTimeout(r, 3000))]);
	return end;
}

/** Problem codes from a rejected invoke ("cli_failed: …" → cli_failed). */
export function codeOf(e: unknown): Problem {
	const s = String(e);
	const code = s.split(':')[0].trim();
	return { code, message: s === code ? '' : s };
}
