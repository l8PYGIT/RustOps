import fs from 'node:fs';
import { chromium, defineConfig } from '@playwright/test';

function resolveChromiumExecutable(): string | undefined {
  const fromEnv = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH;
  if (fromEnv && fs.existsSync(fromEnv)) {
    return fromEnv;
  }

  try {
    const managed = chromium.executablePath();
    if (managed && fs.existsSync(managed)) {
      return managed;
    }
  } catch {
    // Fallback below when Playwright managed browser is not installed.
  }

  if (fs.existsSync('/usr/bin/chromium')) {
    return '/usr/bin/chromium';
  }

  return undefined;
}

const executablePath = resolveChromiumExecutable();
const baseURL = process.env.RUSTOPS_BASE_URL || process.env.BASE_URL || 'http://127.0.0.1:8440';

export default defineConfig({
  testDir: './tests',
  timeout: 30_000,
  expect: {
    timeout: 10_000,
  },
  fullyParallel: false,
  retries: 0,
  reporter: [['list']],
  use: {
    baseURL,
    headless: true,
    launchOptions: {
      ...(executablePath ? { executablePath } : {}),
    },
  },
});
