import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  resolve: {
    dedupe: ['react', 'react-dom'],
  },
  server: {
    host: '127.0.0.1',
    port: 1461,
    strictPort: true,
    watch: { ignored: ['**/src-tauri/**', '**/*-private*', '**/.tools/**'] },
  },
  clearScreen: false,
  build: {
    target: 'chrome105',
    rolldownOptions: {
      output: {
        strictExecutionOrder: true,
        codeSplitting: {
          groups: [{ name: 'app', test: () => true, minSize: 100_000, maxSize: 900_000 }],
        },
      },
    },
  },
});
