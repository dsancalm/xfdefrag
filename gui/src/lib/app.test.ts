// SPDX-License-Identifier: MIT
// The window's state and screens through the seam the app uses, Tauri's
// invoke: here each engine run is a list of events, and with XFD_ENGINE and
// XFD_IMAGE (xfdefrag-json and a rust/eq/mkimg.py image) the real engine.
import { after, beforeEach, test } from 'node:test';
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { copyFileSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createServer } from 'vite';

type E = { event: string; [k: string]: unknown };
type Run = (args: string[], send: (e: E) => void) => number | Promise<number>;

const vite = await createServer({ server: { middlewareMode: true, ws: false, watch: null }, appType: 'custom', logLevel: 'error' });
after(() => vite.close());

let engine: Run;
let picked: string[] = [];
/** What a command of the app answers in one test. */
let system: Record<string, () => unknown> = {};
const sizes: Record<string, number> = {};
const channels = new Map<number, (m: unknown) => void>();
Object.assign(globalThis, {
	window: globalThis,
	document: { documentElement: {} },
	__TAURI_INTERNALS__: {
		transformCallback: (f: (m: unknown) => void) => (channels.set(channels.size + 1, f), channels.size),
		unregisterCallback() {},
		async invoke(cmd: string, a: { path: string; args: string[]; onEvent: { id: number } }) {
			if (cmd in system) return system[cmd]();
			if (cmd === 'platform') return { lang: 'es', version: '' };
			if (cmd === 'list_drives') return [];
			if (cmd === 'file_size') return sizes[a.path] ?? 1;
			if (cmd === 'plugin:dialog|open') return picked;
			if (cmd !== 'run_engine') return null;
			let index = 0;
			const send = (e: E) => channels.get(a.onEvent.id)!({ index: index++, message: { v: 1, ...e } });
			const exit = await engine(a.args, send);
			send({ event: 'done', exit });
			return { exit, log: '', done: true };
		}
	}
});
const { app } = await vite.ssrLoadModule('/src/lib/app.svelte.ts');
const { render } = await vite.ssrLoadModule('svelte/server');
await app.init();

/** The text of the screen shown. */
async function screen(): Promise<string> {
	const file = app.screen[0].toUpperCase() + app.screen.slice(1);
	const { default: Screen } = await vite.ssrLoadModule(`/src/lib/screens/${file}.svelte`);
	return render(Screen).body.replace(/<!--.*?-->/gs, '').replace(/<(?:"[^"]*"|[^>"])*>/g, ' ').replace(/\s+/g, ' ');
}

/** A volume of 10 clusters of 1000 bytes: 5 in use, then 5 free. */
const check: Run = (_, send) => {
	send({ event: 'info', fs: 'exFAT', label: 'USB', cluster_size: 1000, total_bytes: 10_000, free_bytes: 5000, files: 1, folders: 0, free_pieces: 1, largest_free: 5000 });
	send({ event: 'fragmentation', files: 0, folders: 0, bytes: 0, pieces: 0, listed: 0 });
	send({ event: 'map', per: 1, cluster_size: 1000, cells: '1111100000' });
	send({ event: 'gaps', runs: [7, 5] });
	return 0;
};

const pause = (ms: number) => new Promise((r) => setTimeout(r, ms));
/** Lets the promises under way go on, also with the clock stopped. */
const settled = () => new Promise((r) => setImmediate(r));

async function openDrive(path = 'usb.img') {
	app.choose({ device: path, fs: '', label: '', mounted_at: '', size: 1, removable: true, image: true });
	while (app.busy) await new Promise((r) => setTimeout(r, 5));
	assert.ok(app.analysis, app.problem?.message);
}

const usb = { device: '/dev/sdb1', fs: 'exFAT', label: 'USB', mounted_at: '', size: 1, removable: true };
async function choose() {
	app.choose(usb);
	while (app.busy) await new Promise((r) => setTimeout(r, 5));
}

/** Copies files of these sizes; `copy` is the engine's part. */
async function copy(files: Record<string, number>, run: Run) {
	Object.assign(sizes, files);
	picked = Object.keys(files);
	app.openCopy();
	await app.pickCopySources();
	engine = (args, send) => (args[0] === 'copy' ? run(args, send) : check(args, send));
	await app.copy();
}
const progress = (bytes_copied: number, elapsed: number): E => ({ event: 'progress', phase: 'copy', bytes_copied, bytes_total: 0, elapsed, stopping: false, cells: '1111100000' });

beforeEach(async () => {
	system = {};
	engine = check;
	await openDrive();
});

test('the files a stopped queue did not copy are still in it', async () => {
	let n = 0;
	await copy({ '/a': 2000, '/b': 1000, '/c': 500 }, (_, send) => {
		if (n++ === 0) return 0;
		app.stop();
		send({ event: 'error', code: 'gap_taken', message: '' });
		return 1;
	});
	assert.deepEqual(app.copyQueue.map((f: { path: string }) => f.path), ['/b', '/c']);
});

test('the speed is never below zero, whatever happened to the file before', async () => {
	const speeds: number[] = [];
	let n = 0;
	await copy({ '/a': 2000, '/b': 1000 }, (_, send) => {
		send(n ? progress(0, 1) : progress(2000, 0));
		speeds.push(app.speed);
		if (n++) return 0;
		send({ event: 'error', code: 'source_io', message: '' });
		return 1;
	});
	assert.ok(speeds.every((v) => v >= 0), String(speeds));
});

test('a format is never sent twice: by then the name may be another drive', async () => {
	const sent: string[] = [];
	engine = (args, send) => {
		sent.push(args[0]);
		if (args[1] === '-y') throw 'not_open';
		return check(args, send);
	};
	await choose();
	sent.length = 0;
	await app.format();
	assert.deepEqual(sent, ['format']);
	assert.equal(app.formatProblem?.code, 'not_open');
});

test('a format that fails half-way does not go back to the files it erased', async () => {
	system.drive_state = () => 'kept';
	engine = (args, send) => {
		if (args[1] === '-n') return 0;
		send({ event: 'format', fs: 'exFAT', label: '', cluster_size: 1000 });
		send({ event: 'error', code: 'io', message: '' });
		return 2;
	};
	await app.openFormat();
	await app.format();
	assert.equal(app.screen, 'format');
	assert.equal(app.formatProblem?.code, 'io');
	assert.equal(app.analysis, null);
	const said = await screen();
	assert.match(said, /puede haberse perdido/);
	assert.doesNotMatch(said, /No se escribe nada/);
	assert.doesNotMatch(said, /Vuelve a analizarla/);
});

test('a file dialog left open does not take the user out of the work begun meanwhile', async () => {
	let choose!: (paths: string) => void;
	let asked = 0;
	system['plugin:dialog|open'] = () => (asked++, new Promise((r) => (choose = r)));
	await app.backToDrives();
	const first = app.openImage();
	await app.openImage();
	assert.equal(asked, 1);
	await openDrive('usb.img');
	choose('/other.img');
	await first;
	assert.equal(app.screen, 'analysis');
	assert.equal(app.drive?.device, 'usb.img');
});

test('going back shows the list at once, and reads it when the drive is mounted again', async () => {
	await app.refresh(); // read once already, as in use
	await choose();
	const did: string[] = [];
	let mounted!: () => void;
	system.release_drive = () => new Promise<void>((r) => (mounted = () => (did.push('mounted'), r())));
	system.list_drives = () => (did.push('listed'), []);
	const back = app.backToDrives();
	assert.equal(app.screen, 'drives');
	assert.match(await screen(), /Buscando unidades/);
	const unwatch = app.watchDrives();
	await pause(20);
	mounted();
	await back;
	await pause(20);
	unwatch();
	assert.deepEqual(did, ['mounted', 'listed']);
});

test('a drive plugged in shows up by itself, and one pulled out goes', async (t) => {
	let plugged = [usb];
	let asked = 0;
	system.list_drives = () => (asked++, plugged);
	await app.backToDrives();
	t.mock.timers.enable({ apis: ['setTimeout'] });
	const names = () => app.drives.map((d: { label: string }) => d.label);
	const unwatch = app.watchDrives();
	await settled();
	assert.deepEqual(names(), ['USB']);
	plugged = [usb, { ...usb, device: '/dev/sdc1', label: 'FOTOS' }];
	t.mock.timers.tick(2999);
	await settled();
	assert.equal(asked, 1);
	t.mock.timers.tick(1);
	await settled();
	assert.deepEqual(names(), ['USB', 'FOTOS']);
	plugged = [];
	t.mock.timers.tick(3000);
	await settled();
	assert.match(await screen(), /No hay ninguna unidad/);
	// off the list, a drive is being worked on: nothing looks for others
	unwatch();
	t.mock.timers.tick(30_000);
	await settled();
	assert.equal(asked, 3);
});

test('a search that takes long is waited for, not piled up', async (t) => {
	let asked = 0;
	let answer!: (d: unknown) => void;
	system.list_drives = () => (asked++, new Promise((r) => (answer = r)));
	await app.backToDrives();
	t.mock.timers.enable({ apis: ['setTimeout'] });
	const unwatch = app.watchDrives();
	await settled();
	t.mock.timers.tick(30_000);
	await settled();
	assert.equal(asked, 1);
	answer([usb]);
	await settled();
	// left while a search was under way: that one is the last
	t.mock.timers.tick(3000);
	await settled();
	assert.equal(asked, 2);
	unwatch();
	answer([]);
	await settled();
	t.mock.timers.tick(30_000);
	await settled();
	assert.equal(asked, 2);
});

test('looking again hides nothing on the screen; udisks2 back, the drives are back', async () => {
	system.list_drives = () => [usb];
	await app.backToDrives();
	await app.refresh();
	let answer!: () => void;
	system.list_drives = () => new Promise((_, no) => (answer = () => no('no_udisks')));
	const again = app.refresh();
	await settled();
	const during = await screen();
	assert.match(during, /USB/);
	assert.match(during, /Escaneando/);
	assert.doesNotMatch(during, /Buscando unidades/);
	answer();
	await again;
	system.list_drives = () => new Promise((r) => (answer = () => r([usb])));
	const back = app.refresh();
	await settled();
	// the reason stays until there is something else to say
	assert.match(await screen(), /No se pueden buscar unidades/);
	answer();
	await back;
	const said = await screen();
	assert.match(said, /USB/);
	assert.doesNotMatch(said, /No se pueden buscar/);
});

test('a drive that the system does not mount again is said, not left to be found out', async () => {
	system.release_drive = () => Promise.reject('remount_failed: no');
	system.list_drives = () => [usb];
	await choose();
	const name = app.driveName;
	await app.backToDrives();
	await app.refresh();
	const said = new RegExp(`No se pudo volver a montar ${name}`);
	assert.match(await screen(), said);
	// it is there until it is no longer so, not until the next look
	await app.refresh();
	assert.match(await screen(), said);
	system.list_drives = () => Promise.reject('no_udisks');
	await app.refresh();
	assert.match(await screen(), said);
	system.list_drives = () => [{ ...usb, mounted_at: '/media/USB' }];
	await app.refresh();
	assert.doesNotMatch(await screen(), said);
	// and unplugged, there is nothing to mount
	system.list_drives = () => [];
	await choose();
	await app.backToDrives();
	await app.refresh();
	assert.doesNotMatch(await screen(), said);
});

test('a drive left unmounted is still said after hiding internal disks, or using another drive', async () => {
	const inside = { ...usb, device: '/dev/sda3', label: 'DATOS', removable: false };
	system.list_drives = () => (app.showAll ? [inside, usb] : [usb]);
	system.release_drive = () => Promise.reject('remount_failed: no');
	await app.toggleAll(true);
	app.choose(inside);
	while (app.busy) await pause(5);
	const said = new RegExp(`No se pudo volver a montar ${app.driveName}`);
	await app.backToDrives();
	await app.refresh();
	assert.match(await screen(), said);
	await app.toggleAll(false);
	assert.match(await screen(), said);
	system.release_drive = () => null;
	await choose();
	const back = app.backToDrives();
	// not above a list still to be read: it may be mounted by now
	assert.doesNotMatch(await screen(), said);
	await back;
	await app.refresh();
	assert.match(await screen(), said);
	app.choose(inside);
	while (app.busy) await pause(5);
	await app.backToDrives();
	await app.toggleAll(true);
	assert.doesNotMatch(await screen(), said);
	await app.toggleAll(false);
});

test('a look under way does not undo what the switch asked for', async () => {
	let late!: (d: unknown) => void;
	system.list_drives = () => new Promise((r) => (late = r));
	const look = app.refresh();
	await settled();
	const first = late;
	system.list_drives = () => [usb, { ...usb, device: '/dev/sda3', removable: false }];
	await app.toggleAll(true);
	first([usb]);
	await look;
	assert.equal(app.drives.length, 2);
	await app.toggleAll(false);
});

test('a password not given goes back to the list; a system that refuses says why', async () => {
	system.open_drive = () => Promise.reject('cancelled');
	await choose();
	assert.equal(app.screen, 'drives');
	system.open_drive = () => Promise.reject('permission');
	await choose();
	const said = await screen();
	assert.match(said, /El sistema no da permiso/);
	// erasing everything mends nothing here
	assert.doesNotMatch(said, /Formatear/);
});

test('a volume that cannot be read can be formatted, and stays unmounted: both are said', async () => {
	system.drive_state = () => 'kept';
	engine = (_, send) => (send({ event: 'error', code: 'inconsistent', message: '' }), 1);
	await choose();
	const said = await screen();
	assert.match(said, /Formatear/);
	assert.match(said, /dejó la unidad sin montar/);
});

test('a job cut off on another computer is not sent to the system repair as if there were none', async () => {
	engine = (args, send) => {
		send({ event: 'warning', code: 'journal', message: '' });
		send({ event: 'warning', code: 'dirty', message: '' });
		return check(args, send);
	};
	await choose();
	assert.equal(app.screen, 'recover');
	assert.match(await screen(), /Abre XFDefrag en el ordenador que empezó el trabajo/);
});

test('a drive that fails half-way: the repair screen says what happened', async () => {
	await copy({ '/a': 2000 }, (_, send) => {
		send({ event: 'error', code: 'io', message: '' });
		return 4;
	});
	assert.equal(app.screen, 'recover');
	const said = await screen();
	assert.match(said, /Error de lectura o escritura/);
	assert.match(said, /mira si el archivo que copiabas ya está/);
	assert.match(said, /Reparar ahora/);
	// another drive, cut off some other day: that advice is not for it
	engine = (args, send) => (send({ event: 'warning', code: 'interrupted_run', message: '' }), check(args, send));
	await choose();
	assert.equal(app.screen, 'recover');
	assert.doesNotMatch(await screen(), /el archivo que copiabas/);
});

test('a drive that has had failures says so before anything is moved', async () => {
	engine = (args, send) => (send({ event: 'warning', code: 'media_failure', message: '' }), check(args, send));
	await choose();
	assert.match(await screen(), /La unidad ha tenido fallos/);
});

test('a plan without a single step says so, and does not offer to start', async () => {
	const plan = (failed: number): Run => (args, send) => {
		check(args, send);
		send({ event: 'plan', nothing_to_do: false, consolidate: true, defragment: failed, mark_contiguous: 0 });
		send({ event: 'result', steps: 0, marked_contiguous: 0, failed, defragmented: 0, packed: 0, bytes_copied: 0 });
		return 0;
	};
	app.consolidate = true;
	engine = plan(0);
	await app.makePlan();
	assert.match(await screen(), /No hay nada que hacer .*no se puede agrupar más/);
	engine = plan(2);
	await app.makePlan();
	assert.match(await screen(), /No se puede mover ningún archivo .*2 archivos no caben/);
	assert.doesNotMatch(await screen(), /Desfragmentar ahora/);
});

test('the progress is not kept: a day of maps would fill the memory', async () => {
	let kept: { events: unknown[] } | undefined;
	const collect = app.collect;
	app.collect = async (...a: unknown[]) => (kept = await collect.apply(app, a));
	engine = (_, send) => {
		send(progress(1, 1));
		send({ event: 'copy' });
		return 0;
	};
	await app.collect(['copy']);
	delete app.collect;
	assert.deepEqual(kept!.events.map((e) => (e as E).event), ['copy', 'done']);
});

/** Plans and defragments; `run` is the engine's part. */
async function defragment(run: Run) {
	engine = (args, send) => {
		check(args, send);
		send({ event: 'plan', nothing_to_do: false, consolidate: false, defragment: 1, mark_contiguous: 0 });
		send({ event: 'result', steps: 1, marked_contiguous: 3, failed: 0, defragmented: 1, packed: 0, bytes_copied: 1000 });
		return 0;
	};
	await app.makePlan();
	engine = run;
	await app.defragment();
}
const moved = { event: 'result', steps: 1, marked_contiguous: 0, failed: 0, defragmented: 1, packed: 0, bytes_copied: 1000, elapsed: 5 };

test('a job that fails half-way shows the drive as it is now, not as it was', async () => {
	let runs = 0;
	await defragment((args, send) => {
		if (args[0] === 'check') {
			runs++;
			check(args, (e) => send(e.event === 'map' ? { ...e, cells: '1100011100' } : e));
			return 0;
		}
		send(moved);
		send({ event: 'error', code: 'io', message: '' });
		return 1;
	});
	assert.equal(runs, 1);
	assert.equal(app.screen, 'analysis');
	assert.equal(app.analysis.map.cells, '1100011100');
	assert.match(await screen(), /Error de lectura o escritura/);
});

test('a drive unplugged as the job ends: that is said, and the old map is not shown as the new one', async () => {
	await defragment((args, send) => {
		send(args[0] === 'check' ? { event: 'error', code: 'io', message: '' } : moved);
		return args[0] === 'check' ? 1 : 0;
	});
	assert.equal(app.screen, 'result');
	const said = await screen();
	assert.match(said, /no se pudo volver a leer/);
	assert.match(said, /Analizar otra vez/);
	assert.doesNotMatch(said, /Copiar archivos/);
});

test('files left to mark are counted: with nothing to move it is the only thing that advances', async () => {
	let said = '';
	await defragment(async (args, send) => {
		if (args[0] === 'check') return check(args, send);
		app.planResult = { ...app.planResult, bytes_copied: 0 };
		send({ ...progress(0, 1), phase: 'mark_contiguous', item: 31, items: 60 });
		said = await screen();
		send(moved);
		return 0;
	});
	assert.match(said, /50\s?%/);
	assert.match(said, /Marcados 30 de 60/);
});

test('the time of a copy counts until the drive has it all, not until the last byte was sent', async () => {
	await copy({ '/a': 2000 }, async (_, send) => {
		send(progress(2000, 0.01));
		await new Promise((r) => setTimeout(r, 300));
		return 0;
	});
	assert.ok(app.work.elapsed > 0.25, String(app.work.elapsed));
});

test('a file that fails half-way does not take the progress back', async () => {
	const seen: number[] = [];
	let n = 0;
	await copy({ '/a': 1000, '/b': 1000, '/c': 1000 }, (_, send) => {
		send(progress(n === 1 ? 900 : 100, 1));
		seen.push(app.progress.bytes_copied / app.progress.bytes_total);
		if (n++ !== 1) return 0;
		send({ event: 'error', code: 'source_io', message: '' });
		return 1;
	});
	assert.deepEqual(seen, [...seen].sort());
	assert.equal(seen.length, 3);
});

test('the time left counts the small moves and the marks: they take longer than their bytes', async () => {
	let said = '';
	await defragment(async (args, send) => {
		if (args[0] === 'check') return check(args, send);
		// the plan: 1000 bytes in 1 step, and 3 files to mark
		const at = (e: object, elapsed: number) => send({ ...progress(1000, elapsed), bytes_verified: 1000, ...e });
		send({ ...progress(0, 0), phase: 'defragment', steps: 0 });
		at({ phase: 'defragment', steps: 1 }, 9.6);
		said = await screen();
		// every byte is written by now, and it is not over
		at({ phase: 'mark_contiguous', item: 3, items: 3, steps: 1 }, 28);
		said += await screen();
		at({ phase: 'done', item: 0, steps: 1 }, 40);
		said += await screen();
		send(moved);
		return 0;
	});
	assert.deepEqual(said.match(/Tiempo restante (–|\d+ \w+)/g), ['Tiempo restante 30 s', 'Tiempo restante 10 s', 'Tiempo restante –']);
});

test('the time left of a copy counts reading it back, and nobody knows it while stopping', async () => {
	let said = '';
	await copy({ '/a': 2e9 }, async (_, send) => {
		send(progress(0, 0));
		send(progress(2e9, 98)); // 49 s to read it back, at the guess
		said = await screen();
		send({ ...progress(2e9, 116), phase: 'verify', bytes_verified: 1e9 });
		said += await screen();
		app.stop();
		said += await screen();
		return 3;
	});
	assert.deepEqual(said.match(/Tiempo restante (–|\d+ \w+)/g), ['Tiempo restante 50 s', 'Tiempo restante 20 s', 'Tiempo restante –']);
});

test('a file left out half-way is not taken for speed', async () => {
	let left = 0;
	let n = 0;
	await copy({ '/a': 1e9, '/b': 0.9e9, '/c': 0.8e9 }, (_, send) => {
		if (n++ === 0) {
			// 1 MB a second, and 999 MB that are never copied
			send(progress(0, 0));
			send(progress(1e6, 1));
			send({ event: 'error', code: 'source_io', message: '' });
			return 1;
		}
		send(progress(0, 0));
		send(progress(10e6, 10));
		left ||= app.left;
		return 0;
	});
	// 1690 MB to write and 1700 MB to read back
	assert.ok(left > 1700, `${left} s`);
});

const { XFD_ENGINE, XFD_IMAGE } = process.env;
/** Runs `work` on a copy of the image with the real engine; `seen` gets the
 * map shown after each progress event. */
async function onRealDrive(work: (dir: string) => Promise<void>, seen: Set<string>) {
	const dir = mkdtempSync(join(tmpdir(), 'xfd-app-'));
	try {
		const image = join(dir, 'usb.img');
		copyFileSync(XFD_IMAGE!, image);
		engine = async (args, send) => {
			const p = spawn(XFD_ENGINE!, args, { env: { ...process.env, XFDEFRAG_STATE_DIR: dir, XFDEFRAG_ALL_PROGRESS: '1' }, stdio: ['pipe', 'pipe', 'inherit'] });
			const exit = new Promise<number>((r) => p.on('close', r));
			for await (const line of createInterface({ input: p.stdout })) {
				const e = JSON.parse(line);
				if (e.event === 'done') continue;
				send(e);
				if (e.event === 'progress') seen.add(app.cells);
			}
			return exit;
		};
		await openDrive(image);
		await work(dir);
		assert.equal(app.screen, 'result');
		assert.doesNotMatch(await screen(), /undefined|NaN|\{\w\}/);
	} finally {
		rmSync(dir, { recursive: true });
	}
}
const skip = !XFD_ENGINE || !XFD_IMAGE;

test('defragmenting with the real engine: the map moves, and it ends as the drive is', { skip }, async () => {
	const maps = new Set<string>();
	await onRealDrive(async () => {
		await app.makePlan();
		await app.defragment();
		assert.equal(app.cells, app.analysis.map.cells);
	}, maps);
	assert.ok(maps.size > 10, `${maps.size} maps`);
});

test('copying with the real engine: the map fills in where the file goes', { skip }, async () => {
	const maps = new Set<string>();
	await onRealDrive(async (dir) => {
		const file = join(dir, 'new.bin');
		sizes[file] = Math.max(...app.analysis.gaps.filter((_: number, i: number) => i % 2)) * app.analysis.info.cluster_size;
		writeFileSync(file, Buffer.alloc(sizes[file], 1));
		picked = [file];
		app.openCopy();
		await app.pickCopySources();
		const { start, len } = app.copyGap;
		const middle = Math.floor((start + len / 2 - 2) / app.analysis.map.per);
		assert.equal(app.analysis.map.cells[middle], '0');
		await app.copy();
		assert.ok(maps.size > 2, `${maps.size} maps`);
		// in use, or its last piece just read back
		assert.match(app.cells[middle], /[145]/);
		assert.equal(app.analysis.map.cells[middle], '1');
	}, maps);
});
