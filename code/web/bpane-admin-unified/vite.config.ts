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

export default defineConfig(({ mode }) => {
  const config = {
    plugins: [tailwindcss(), sveltekit({
      preprocess: vitePreprocess(),
      alias: { $lib: './src/lib' },
      csp: adminCsp as NonNullable<Config['csp']>,
      adapter: adapter({ fallback: 'index.html' }),
      paths: { base: adminBasePath as '' | `/${string}` },
    })],
    test: {
      environment: 'jsdom' as const,
      include: ['src/**/*.test.ts'],
      coverage: {
        provider: 'v8' as const,
        include: ['src/lib/**/*.{ts,svelte}'],
        reporter: ['text', 'json-summary'],
        reportsDirectory: 'coverage',
      },
    },
  };

  if (mode === 'test') {
    return {
      ...config,
      resolve: { conditions: ['browser'] },
    };
  }

  return config;
});
