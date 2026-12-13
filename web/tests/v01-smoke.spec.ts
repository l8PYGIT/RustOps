import { expect, test } from '@playwright/test';

const ADMIN_USER = process.env.RUSTOPS_ADMIN_USER || 'admin';
const ADMIN_PASS =
  process.env.RUSTOPS_ADMIN_PASS ||
  process.env.RUSTOPS_ADMIN_PASSWORD ||
  'RustOpsTestPass123!';

test('v0.1 foundation UI smoke: auth gate, overview metrics, live SSE job, audit log', async ({
  page,
}) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const unexpectedNetworkErrors: string[] = [];
  let allowInitialAuthMe401 = true;

  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      const text = msg.text();
      // Ignore the expected browser log for the initial unauthenticated /api/v1/auth/me 401 probe.
      if (allowInitialAuthMe401 && text.includes('401')) {
        return;
      }
      consoleErrors.push(text);
    }
  });

  page.on('pageerror', (err) => {
    pageErrors.push(err.message);
  });

  page.on('requestfailed', (req) => {
    const failure = req.failure();
    // EventSource connections closed on view unmount/navigation can report net::ERR_ABORTED.
    if (req.url().includes('/api/v1/events') && failure?.errorText === 'net::ERR_ABORTED') {
      return;
    }
    unexpectedNetworkErrors.push(`${req.method()} ${req.url()} -> ${failure?.errorText || 'failed'}`);
  });

  page.on('response', (res) => {
    const status = res.status();
    const url = res.url();
    if (status >= 400) {
      if (allowInitialAuthMe401 && url.endsWith('/api/v1/auth/me') && status === 401) {
        return;
      }
      unexpectedNetworkErrors.push(`${res.request().method()} ${url} -> HTTP ${status}`);
    }
  });

  // 1. Unauthenticated user hits Login gate (no sidebar nav).
  await page.goto('/');
  await expect(page.getByRole('heading', { name: 'RustOps' })).toBeVisible();
  await expect(page.getByLabel('Username')).toBeVisible();
  await expect(page.getByLabel('Password')).toBeVisible();
  await expect(page.locator('nav[aria-label="Primary"]')).toHaveCount(0);

  // 2. Sign in with valid admin credentials.
  await page.getByLabel('Username').fill(ADMIN_USER);
  await page.getByLabel('Password').fill(ADMIN_PASS);
  await page.getByRole('button', { name: 'Sign in' }).click();

  await expect(page.getByRole('heading', { name: 'System Overview' })).toBeVisible();
  allowInitialAuthMe401 = false;

  // 3. Verify phase-gated v0.1 sidebar exposes strictly Overview, Jobs, Audit Log.
  const navLinks = page.locator('nav[aria-label="Primary"] a');
  await expect(navLinks).toHaveCount(3);
  await expect(navLinks).toHaveText(['Overview', 'Jobs', 'Audit Log']);

  // 4. Verify Overview host metrics, Agent Online badge, and Policy badge.
  await expect(page.getByText('Agent Online')).toBeVisible();
  await expect(page.getByText(/Strict Deny|Policy-Bounded/)).toBeVisible();
  await expect(page.getByText('Host CPU')).toBeVisible();
  await expect(page.getByText('Memory (RAM)')).toBeVisible();
  await expect(page.getByText('Swap')).toBeVisible();
  await expect(page.getByText('Root Disk (/)')).toBeVisible();

  // 5. Trigger "Run System Check" -> navigate to Jobs -> verify live SSE update to succeeded.
  await page.getByRole('button', { name: 'Run System Check' }).click();
  await expect(page.getByText(/System check queued/)).toBeVisible();
  await page.getByRole('button', { name: 'View Jobs →' }).click();

  await expect(page.getByRole('heading', { name: 'Jobs' })).toBeVisible();
  await expect(page.getByTestId('sse-status')).toHaveText('Connected');

  const firstRow = page.locator('tbody tr').first();
  await expect(firstRow).toContainText('system.check');
  await expect(firstRow).toContainText('succeeded', { timeout: 15_000 });

  // 6. Navigate to Audit Log -> verify login & system.check entries are recorded.
  await page.getByRole('link', { name: 'Audit Log' }).click();
  await expect(page.getByRole('heading', { name: 'Audit Log' })).toBeVisible();
  const auditTable = page.locator('tbody');
  await expect(auditTable).toContainText('auth.login');
  await expect(auditTable).toContainText(/system\.check/);

  // 7. Reload verifies session persistence, then Sign out returns to Login gate.
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Audit Log' })).toBeVisible();
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page.getByLabel('Username')).toBeVisible();

  expect(consoleErrors).toEqual([]);
  expect(pageErrors).toEqual([]);
  expect(unexpectedNetworkErrors).toEqual([]);
});
