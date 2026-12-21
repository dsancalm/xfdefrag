import { sveltekit } from '@sveltejs/kit/vite';
import tailwindcss from '@tailwindcss/vite';
import { defineConfig } from 'vite';
import { thirdParty } from './third-party.ts';

export default defineConfig({
	plugins: [tailwindcss(), sveltekit(), thirdParty()],
	clearScreen: false,
	server: { port: 1420, strictPort: true }
});
