import { defineConfig, mergeConfig } from 'vitest/config';
import viteConfig from './vite.config';

const resolvedViteConfig =
  typeof viteConfig === 'function'
    ? viteConfig({ mode: 'test', command: 'serve' })
    : viteConfig;

export default mergeConfig(
  resolvedViteConfig,
  defineConfig({
    cacheDir: 'node_modules/.vite-vitest',
    test: {
      globals: true,
      environment: 'jsdom',
      setupFiles: ['./src/setupTests.ts'],
      exclude: ['node_modules', 'dist', 'e2e'],
      pool: 'threads',
      fileParallelism: false,
      coverage: {
        provider: 'v8',
        reporter: ['text', 'json', 'html'],
        exclude: ['node_modules/', 'src/setupTests.ts', 'src/**/*.d.ts'],
      },
    },
  }),
);
