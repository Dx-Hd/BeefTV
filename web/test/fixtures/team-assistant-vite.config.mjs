import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

const root = fileURLToPath(new URL('../..', import.meta.url));
const target = new URL(process.env.TEAM_ASSISTANT_TEST_BACKEND || '');
if (target.protocol !== 'http:' || target.hostname !== '127.0.0.1' || target.username || target.password || target.pathname !== '/') {
  throw new Error('synthetic team backend must be loopback');
}

export default defineConfig({
  root,
  envFile: false,
  cacheDir: process.env.TEAM_ASSISTANT_TEST_CACHE,
  plugins: [react()],
  resolve: { alias: { '@': resolve(root, 'src') } },
  define: { __APP_VERSION__: '"test"', __BEEFTV_HEAVY_MEDIA_ENABLED__: 'false' },
  server: { host: '127.0.0.1', port: 0, strictPort: true, proxy: { '/api': target.origin, '/__fixture__': target.origin } },
});
