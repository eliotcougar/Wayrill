import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

const { version } = JSON.parse(readFileSync(new URL('./package.json', import.meta.url), 'utf-8'));

export default defineConfig({
  plugins: [react()],
  define: { __APP_VERSION__: JSON.stringify(version) },
  clearScreen: false,
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: true,
    // Native builds must not reload the frontend or watch the toolchain tree.
    watch: { ignored: ['**/.tools/**', '**/service/**', '**/src-tauri/**'] },
  },
  build: {
    target: 'chrome105',
    rolldownOptions: {
      input: {
        main: fileURLToPath(new URL('./index.html', import.meta.url)),
        pool: fileURLToPath(new URL('./pool.html', import.meta.url)),
        poolPreview: fileURLToPath(new URL('./pool-preview.html', import.meta.url)),
      },
      output: {
        strictExecutionOrder: true,
        codeSplitting: {
          groups: [{ name: 'app', test: () => true, minSize: 100_000, maxSize: 900_000 }],
        },
      },
    },
  },
});
