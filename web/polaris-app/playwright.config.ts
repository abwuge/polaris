import { defineConfig } from '@playwright/test';

const origin = 'http://127.0.0.1:4173';

export default defineConfig({
  testDir: './tests',
  use: { browserName: 'chromium', baseURL: origin },
  webServer: {
    command: 'npm run dev -- --port 4173 --strictPort',
    url: origin,
  },
});
