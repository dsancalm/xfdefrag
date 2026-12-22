// Two dictionaries of our own, no library. The language comes from
// Rust (system locale): Spanish for any es-*, English otherwise.
import { es } from './es';
import { en } from './en';

export type Key = keyof typeof es;
type Lang = 'es' | 'en';

let lang = $state<Lang>('es');

export function setLang(l: string) {
	lang = l === 'es' ? 'es' : 'en';
	document.documentElement.lang = lang;
}

/** t('facts.files', { n: 3 }); numbers in `vars` are formatted for the language. */
export function t(key: Key, vars: Record<string, string | number> = {}): string {
	const s: string = (lang === 'es' ? es : en)[key] ?? key;
	return s.replace(/\{(\w+)\}/g, (_, k) => {
		const v = vars[k];
		return typeof v === 'number' ? num(v) : (v ?? '');
	});
}

/** Singular/plural pick: tn(n, 'facts.files1', 'facts.files'). */
export function tn(n: number, one: Key, many: Key, vars: Record<string, string | number> = {}) {
	return t(n === 1 ? one : many, { n, ...vars });
}

export function num(n: number, digits = 0): string {
	return new Intl.NumberFormat(lang, {
		minimumFractionDigits: digits,
		maximumFractionDigits: digits
	}).format(n);
}

const UNITS = ['B', 'KB', 'MB', 'GB', 'TB'];

/** Sizes in decimal units (1 GB = 1000³ bytes): 64,0 GB · 820 MB. */
export function bytes(b: number): string {
	let u = 0;
	let v = b;
	while (v >= 999.95 && u < UNITS.length - 1) {
		v /= 1000;
		u++;
	}
	if (u === 0) return `${num(v)} B`;
	return `${num(v, v < 99.95 ? 1 : 0)} ${UNITS[u]}`;
}

/** Cluster and cell sizes are powers of two: shown as people know them
 * from formatting a drive (4 KB, 128 KB, 32 MB), in binary units. */
export function blockSize(b: number): string {
	let u = 0;
	let v = b;
	while (v >= 1024 && u < UNITS.length - 1) {
		v /= 1024;
		u++;
	}
	return `${num(v, Number.isInteger(v) ? 0 : 1)} ${UNITS[u]}`;
}

/** Elapsed time: 3:08, or 1:02:03 past an hour. */
export function duration(sec: number): string {
	const s = Math.max(0, Math.floor(sec));
	const h = Math.floor(s / 3600);
	const m = Math.floor((s % 3600) / 60);
	const ss = String(s % 60).padStart(2, '0');
	return h ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

/** A time that is only an estimate: 35 s, 12 min or 1 h 20 min. */
export function roughly(sec: number): string {
	const s = Math.max(1, Math.ceil(sec / 5)) * 5;
	if (s < 60) return `${s} s`;
	let min = Math.round(sec / 60);
	if (min >= 60) min = Math.round(sec / 300) * 5;
	const h = Math.floor(min / 60);
	return [h && `${num(h)} h`, min % 60 && `${min % 60} min`].filter(Boolean).join(' ');
}

export function percent(p: number): string {
	return new Intl.NumberFormat(lang, { style: 'percent', maximumFractionDigits: 1 }).format(p);
}
