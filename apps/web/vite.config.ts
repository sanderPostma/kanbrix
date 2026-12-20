import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import path from 'path';

// https://vitejs.dev/config/
export default defineConfig(({ mode }) => ({
  base: mode === 'pages' ? new URL(process.env.SITE_URL ?? '').pathname.replace(/\/?$/, '/') : '/',
  plugins: [
    react(),
    mode === 'pages' && {
      name: 'kanbrix-pages-entry',
      transformIndexHtml: {
        order: 'pre',
        handler: (html) => html.replace('/src/main.tsx', '/src/pages-main.tsx'),
      },
    },
  ],
  optimizeDeps: { include: ["codemirror", "@codemirror/lang-html", "@codemirror/theme-one-dark", "react-markdown", "remark-gfm"] },
  resolve: {
    alias: {
      '@': path.resolve(__dirname, './src'),
    },
  },
  build: {
    target: 'es2022',
    cssCodeSplit: true,
    chunkSizeWarningLimit: 1600,
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (!id.includes('node_modules')) return;
          if (id.includes('@tanstack/react-query')) return 'vendor-query';
          if (id.includes('@tiptap') || id.includes('prosemirror') || id.includes('lowlight')) return 'vendor-editor';
          if (id.includes('@codemirror') || id.includes('codemirror')) return 'vendor-codemirror';
          if (id.includes('katex')) return 'vendor-katex';
          if (id.includes('react-markdown') || id.includes('remark-') || id.includes('rehype-') || id.includes('micromark') || id.includes('mdast-') || id.includes('unified')) return 'vendor-markdown';
          if (id.includes('recharts') || id.includes('d3-')) return 'vendor-charts';
          if (id.includes('@dnd-kit')) return 'vendor-dnd';
        },
      },
    },
  },
  server: {
    port: 5173,
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8080',
        ws: true,
        changeOrigin: true,
      },
      '/git': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
      '/v2': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
      '/ap': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
      '/.well-known/webfinger': {
        target: 'http://127.0.0.1:8080',
        changeOrigin: true,
      },
    },
  },
  test: {
    globals: true,
    environment: 'jsdom',
    setupFiles: ['./src/setupTests.ts'],
    coverage: {
      provider: 'v8',
      reporter: ['text', 'json', 'html'],
      exclude: ['node_modules/', 'src/setupTests.ts'],
    },
  },
}));
