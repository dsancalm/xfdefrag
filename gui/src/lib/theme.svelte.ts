// Light or dark, as the system says (and when it changes).
export const theme = $state({ dark: false });

export function followSystem() {
	const mq = window.matchMedia('(prefers-color-scheme: dark)');
	const apply = () => {
		theme.dark = mq.matches;
		document.documentElement.classList.toggle('dark', mq.matches);
	};
	apply();
	mq.addEventListener('change', apply);
}
