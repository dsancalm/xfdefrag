// SPDX-License-Identifier: MIT
// The third-party notices shown in the app (Licenses.svelte): the licence
// texts of every package that ends up inside it. The Rust crates come from
// `cargo tree` (normal dependencies of src-tauri, for the targets of the OS
// being built), the JavaScript packages from the modules of the client
// bundle, plus what neither lists: the CSS that Tailwind writes, the fonts,
// the GitHub mark, the shadcn-svelte components copied into
// src/lib/components/ui and Rust's standard library. A package that ships no licence file takes the one
// in licenses/<owner>-<repo>.txt (its repository's), and the build fails if
// there is none. Computed in `vite build` (beforeBuildCommand of
// `tauri build`); in `vite dev` the list is empty.
import { execFileSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import type { Plugin } from 'vite';
import type { Group, ThirdParty } from 'virtual:third-party';

const ID = 'virtual:third-party';
const TOKEN = '__XFDEFRAG_THIRD_PARTY__';
const LICENSE_FILE = /^(licen[cs]e|copying|notice|unlicense|copyright)/i;
const TRIPLES: Record<string, string[]> = {
	linux: ['x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu'],
	darwin: ['x86_64-apple-darwin', 'aarch64-apple-darwin']
};

interface Pkg {
	name: string;
	license: string;
	url: string;
	files: string[];
	/** instead of files */
	texts?: string[];
}

function licenseFiles(dir: string): string[] {
	return readdirSync(dir, { withFileTypes: true })
		.filter((e) => e.isFile() && LICENSE_FILE.test(e.name))
		.map((e) => join(dir, e.name))
		.sort();
}

function cargo(root: string, args: string[]): string {
	// no colours even with CARGO_TERM_COLOR=always (CI): the output is parsed
	const manifest = ['--locked', '--color', 'never', '--manifest-path', join(root, 'src-tauri/Cargo.toml')];
	return execFileSync('cargo', [...args, ...manifest], { encoding: 'utf8', maxBuffer: 1 << 28 });
}

function rustCrates(root: string): Pkg[] {
	const triples = TRIPLES[process.platform];
	if (!triples) throw new Error(`third-party: no targets for ${process.platform}`);
	// what the app links: normal dependencies only (no build or dev ones),
	// as cargo builds them (cargo metadata's resolve also lists optional
	// dependencies that no enabled feature turns on)
	const tree = cargo(root, ['tree', '-e', 'normal', '--prefix', 'none', '-f', '{p}', ...triples.flatMap((t) => ['--target', t])]);
	const meta = JSON.parse(cargo(root, ['metadata', '--format-version', '1']));
	const packages = new Map<string, any>(meta.packages.filter((p: any) => p.source).map((p: any) => [`${p.name} ${p.version}`, p]));
	const names = new Set<string>();
	for (const line of tree.split('\n')) {
		if (!line) continue;
		const m = line.replace(/ \(\*\)$/, '').match(/^(\S+) v(\S+)(?: \(proc-macro\))?(?: \((.+)\))?$/);
		if (!m) throw new Error(`third-party: cargo tree line not understood: ${line}`);
		if (m[3]?.startsWith('/')) continue; // our own crates (src-tauri, rust/engine)
		if (m[3]) throw new Error(`third-party: crate from an unexpected source: ${line}`);
		names.add(`${m[1]} ${m[2]}`);
	}
	return [...names].map((name) => {
		const p = packages.get(name);
		if (!p) throw new Error(`third-party: ${name} is not in cargo metadata`);
		return { name, license: p.license ?? '?', url: p.repository ?? '', files: licenseFiles(dirname(p.manifest_path)) };
	});
}

/** The notices of Rust's standard library, which every Rust program carries:
 * the page its toolchain ships (who wrote what), the licence files of each
 * crate in it, and the licences it names without the text. */
function rustStd(root: string): Pkg[] {
	const rustc = (...args: string[]) => execFileSync('rustc', args, { encoding: 'utf8', cwd: join(root, 'src-tauri') }).trim();
	const doc = join(rustc('--print', 'sysroot'), 'share/doc/rust');
	const read = (f: string) => {
		if (!existsSync(join(doc, f))) throw new Error(`third-party: ${join(doc, f)} not found: build with a Rust toolchain from rustup`);
		return readFileSync(join(doc, f), 'utf8');
	};
	const page = read('COPYRIGHT-library.html');
	const std = (name: string, texts: string[]): Pkg => ({ name, license: '', url: '', files: [], texts });
	const licenses = ['MIT', 'Apache-2.0', 'BSD-2-Clause', 'Unicode-3.0'].map((l) => read(`licenses/${l}.txt`));
	const pkgs = [std(`Rust standard library ${rustc('--version').split(' ')[1]}`, [htmlText(page.replace(/<details>.*?<\/details>/gs, '')), ...licenses])];
	let taken = 0;
	for (const section of page.split('<h3>').slice(1)) {
		const name = htmlText(section.split('</h3>')[0]).replace(/^\W+/, '');
		const texts = [...section.matchAll(/<pre>(.*?)<\/pre>/gs)].map((m) => htmlText(m[1]));
		taken += texts.length;
		if (texts.length) pkgs.push(std(`${name} (Rust standard library)`, texts));
	}
	if (!taken || taken !== page.split('<details>').length - 1) throw new Error('third-party: COPYRIGHT-library.html has another format');
	return pkgs;
}

/** The text of a page of plain markup (COPYRIGHT-library.html). */
function htmlText(html: string): string {
	const entities: Record<string, string> = { lt: '<', gt: '>', quot: '"', amp: '&' };
	return html
		.replace(/<head>.*?<\/head>/s, '')
		.replace(/<[^>]+>/g, '')
		.replace(/&(?:#(\d+)|(\w+));/g, (all, n, name) => (n ? String.fromCodePoint(+n) : (entities[name] ?? all)))
		.replace(/[ \t]+$/gm, '')
		.replace(/\n{3,}/g, '\n\n');
}

function npmPackage(dir: string): Pkg {
	const p = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
	const repo = typeof p.repository === 'string' ? p.repository : p.repository?.url;
	return { name: `${p.name} ${p.version}`, license: p.license ?? '?', url: repo ?? '', files: licenseFiles(dir) };
}

/** The package a bundled module belongs to: the nearest package.json with a
 * name (dist/package.json files often hold only "type"). */
function packageDir(file: string): string | null {
	for (let dir = dirname(file); dir.includes('/node_modules/'); dir = dirname(dir)) {
		const pj = join(dir, 'package.json');
		if (existsSync(pj) && JSON.parse(readFileSync(pj, 'utf8')).name) return dir;
	}
	return null;
}

/** licenses/<owner>-<repo>.txt for a package that ships no licence file. */
function vendored(root: string, p: Pkg): string[] {
	const m = p.url.match(/github\.com\/([^/]+)\/([^/.#?]+)/);
	const file = m && join(root, 'licenses', `${m[1]}-${m[2]}.txt`);
	if (!file || !existsSync(file))
		throw new Error(`third-party: ${p.name} (${p.license}, ${p.url || 'no repository'}) ships no licence file: add its text to gui/licenses/`);
	return [file];
}

function notices(root: string, moduleIds: string[]): ThirdParty {
	const pkgs = rustCrates(root);
	const dirs = new Set<string>();
	for (const id of moduleIds) {
		const file = id.replace(/^\0/, '').split('?')[0];
		if (!file.includes('/node_modules/')) continue;
		const dir = packageDir(file);
		if (dir) dirs.add(dir);
	}
	// compiled into app.css by @tailwindcss/vite, not bundled as modules
	for (const name of ['tailwindcss', 'tw-animate-css']) dirs.add(join(root, 'node_modules', name));
	for (const dir of dirs) pkgs.push(npmPackage(dir));
	pkgs.push(
		...rustStd(root),
		{ name: 'Atkinson Hyperlegible Next', license: 'OFL-1.1', url: '', files: [join(root, 'static/fonts/OFL-atkinson-next.txt')] },
		{ name: 'Atkinson Hyperlegible Mono', license: 'OFL-1.1', url: '', files: [join(root, 'static/fonts/OFL-atkinson-mono.txt')] },
		{ name: 'Octicons (mark-github)', license: 'MIT', url: '', files: [join(root, 'src/lib/components/LICENSE-octicons.txt')] },
		{ name: 'shadcn-svelte (src/lib/components/ui)', license: 'MIT', url: '', files: [join(root, 'licenses/shadcn-svelte.txt')] }
	);

	// one entry per distinct text, with every package that ships it
	const byText = new Map<string, Group>();
	for (const p of pkgs) {
		// MPL-2.0 asks to say where the source code is
		const name = /MPL/.test(p.license) && p.url ? `${p.name} (${p.url})` : p.name;
		const texts = p.texts ?? (p.files.length ? p.files : vendored(root, p)).map((f) => readFileSync(f, 'utf8'));
		for (const raw of texts) {
			const text = raw.replace(/\r\n?/g, '\n').trim();
			const key = text.replace(/\s+/g, ' ');
			const g = byText.get(key) ?? { names: [], text };
			if (!g.names.includes(name)) g.names.push(name);
			byText.set(key, g);
		}
	}
	const order = (a: string, b: string) => a.localeCompare(b, 'en', { sensitivity: 'base' });
	const groups = [...byText.values()];
	for (const g of groups) g.names.sort(order);
	groups.sort((a, b) => order(a.names[0], b.names[0]));
	return { groups };
}

export function thirdParty(): Plugin {
	let dev = false;
	return {
		name: 'xfdefrag-third-party',
		configResolved: (c) => void (dev = c.command === 'serve'),
		resolveId: (id) => (id === ID ? '\0' + ID : null),
		// a placeholder: the modules of the bundle are only known at its end
		load(id) {
			if (id !== '\0' + ID) return null;
			const empty: ThirdParty = { groups: [] };
			return `export default ${JSON.stringify(dev ? JSON.stringify(empty) : TOKEN)};`;
		},
		generateBundle(_, bundle) {
			if (this.environment.config.consumer !== 'client') return;
			const ids = Object.values(bundle).flatMap((c) => (c.type === 'chunk' ? c.moduleIds : []));
			const json = JSON.stringify(notices(this.environment.config.root, ids));
			const token = new RegExp(`(["'\`])${TOKEN}\\1`);
			let done = 0;
			for (const c of Object.values(bundle)) {
				if (c.type !== 'chunk' || !token.test(c.code)) continue;
				c.code = c.code.replace(token, () => JSON.stringify(json));
				done++;
			}
			if (done !== 1) throw new Error(`third-party: placeholder found in ${done} chunks, not 1`);
		}
	};
}
