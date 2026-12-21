// SPDX-License-Identifier: MIT
// The third-party notices shown in the app (Licenses.svelte): the licence
// texts of every package that ends up inside it. The Rust crates come from
// `cargo metadata` (normal dependencies of src-tauri, for the targets of the
// OS being built), the JavaScript packages from the modules of the client
// bundle, plus what neither lists: the CSS that Tailwind writes, the fonts
// and the GitHub mark. Computed in `vite build` (beforeBuildCommand of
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
}

function licenseFiles(dir: string): string[] {
	return readdirSync(dir, { withFileTypes: true })
		.filter((e) => e.isFile() && LICENSE_FILE.test(e.name))
		.map((e) => join(dir, e.name))
		.sort();
}

function rustCrates(root: string): Pkg[] {
	const triples = TRIPLES[process.platform];
	if (!triples) throw new Error(`third-party: no targets for ${process.platform}`);
	const args = ['metadata', '--locked', '--format-version', '1', '--manifest-path', join(root, 'src-tauri/Cargo.toml')];
	for (const t of triples) args.push('--filter-platform', t);
	const meta = JSON.parse(execFileSync('cargo', args, { encoding: 'utf8', maxBuffer: 1 << 28 }));
	const packages = new Map<string, any>(meta.packages.map((p: any) => [p.id, p]));
	const nodes = new Map<string, any>(meta.resolve.nodes.map((n: any) => [n.id, n]));
	// what the app links: normal dependencies only (no build or dev ones)
	const seen = new Set<string>();
	const stack = [meta.resolve.root as string];
	while (stack.length) {
		const id = stack.pop()!;
		if (seen.has(id)) continue;
		seen.add(id);
		for (const d of nodes.get(id).deps) if (d.dep_kinds.some((k: any) => k.kind === null)) stack.push(d.pkg);
	}
	const crates: Pkg[] = [];
	for (const id of seen) {
		const p = packages.get(id);
		if (!p.source) continue; // our own crates (src-tauri, rust/engine)
		crates.push({
			name: `${p.name} ${p.version}`,
			license: p.license ?? '?',
			url: p.repository ?? `https://crates.io/crates/${p.name}`,
			files: licenseFiles(dirname(p.manifest_path))
		});
	}
	return crates;
}

function npmPackage(dir: string): Pkg {
	const p = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
	const repo = typeof p.repository === 'string' ? p.repository : p.repository?.url;
	return {
		name: `${p.name} ${p.version}`,
		license: p.license ?? '?',
		url: repo ?? `https://www.npmjs.com/package/${p.name}`,
		files: licenseFiles(dir)
	};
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
		{ name: 'Atkinson Hyperlegible Next', license: 'OFL-1.1', url: '', files: [join(root, 'static/fonts/OFL-atkinson-next.txt')] },
		{ name: 'Atkinson Hyperlegible Mono', license: 'OFL-1.1', url: '', files: [join(root, 'static/fonts/OFL-atkinson-mono.txt')] },
		{ name: 'Octicons (mark-github)', license: 'MIT', url: '', files: [join(root, 'src/lib/components/LICENSE-octicons.txt')] }
	);

	// one entry per distinct text, with every package that ships it
	const byText = new Map<string, Group>();
	const bare: string[] = [];
	for (const p of pkgs) {
		if (!p.files.length) {
			bare.push(`${p.name} (${p.license}) ${p.url}`);
			continue;
		}
		for (const f of p.files) {
			const text = readFileSync(f, 'utf8').replace(/\r\n?/g, '\n').trim();
			const key = text.replace(/\s+/g, ' ');
			const g = byText.get(key) ?? { names: [], text };
			if (!g.names.includes(p.name)) g.names.push(p.name);
			byText.set(key, g);
		}
	}
	const order = (a: string, b: string) => a.localeCompare(b, 'en', { sensitivity: 'base' });
	const groups = [...byText.values()];
	for (const g of groups) g.names.sort(order);
	groups.sort((a, b) => order(a.names[0], b.names[0]));
	return { groups, bare: bare.sort(order) };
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
			const empty: ThirdParty = { groups: [], bare: [] };
			return `export default ${JSON.stringify(dev ? JSON.stringify(empty) : TOKEN)};`;
		},
		generateBundle(_, bundle) {
			if (this.environment.name !== 'client') return;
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
