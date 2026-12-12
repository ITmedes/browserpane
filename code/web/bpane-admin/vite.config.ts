import adapter from '@sveltejs/adapter-static';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';
import { adminCsp } from '@browserpane/admin-auth/svelte-csp-config';
import type { Config } from '@sveltejs/kit/vite';
import tailwindcss from '@tailwindcss/vite';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vitest/config';

const adminBasePath = process.env.BPANE_ADMIN_BASE_PATH ?? '';
if (adminBasePath !== '' && !adminBasePath.startsWith('/')) {
  throw new Error('BPANE_ADMIN_BASE_PATH must be empty or start with /');
}

export default defineConfig({
  resolve: process.env.VITEST ? { conditions: ['browser'] } : {},
  plugins: [tailwindcss(), sveltekit({
      preprocess: vitePreprocess(),
      alias: { $lib: './src/lib' },
      csp: adminCsp as NonNullable<Config['csp']>,
      adapter: adapter({ fallback: 'index.html' }),
      paths: { base: adminBasePath as '' | `/${string}` },
    })],
  test: {
    environment: 'jsdom',
    include: ['src/**/*.test.ts'],
  },
});
