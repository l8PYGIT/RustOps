import { expect, test } from '@playwright/test';

const ADMIN_USER = process.env.RUSTOPS_ADMIN_USER || 'admin';
const ADMIN_PASS = process.env.RUSTOPS_ADMIN_PASS || 'RustOpsAuditPass123!';

test('Database Ops Suite & Built-in Cron Jobs live E2E audit', async ({ page }) => {
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const unexpectedNetworkErrors: string[] = [];
  let allowInitialAuthMe401 = true;

  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      const text = msg.text();
      if (allowInitialAuthMe401 && text.includes('401')) return;
      if (text.includes('502 (Bad Gateway)')) return;
      consoleErrors.push(text);
    }
  });

  page.on('pageerror', (err) => {
    pageErrors.push(err.message);
  });

  page.on('response', (res) => {
    const status = res.status();
    const url = res.url();
    if (status >= 400) {
      if (allowInitialAuthMe401 && url.endsWith('/api/v1/auth/me') && status === 401) return;
      if (url.endsWith('/api/v1/system/update/check') && status === 502) return;
      unexpectedNetworkErrors.push(`${res.request().method()} ${url} -> HTTP ${status}`);
    }
  });

  // 1. Sign in
  await page.goto('/');
  await page.getByLabel('Username').fill(ADMIN_USER);
  await page.getByLabel('Password').fill(ADMIN_PASS);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page.locator('nav[aria-label="Primary"]')).toBeVisible();
  allowInitialAuthMe401 = false;

  // 2. Create project via API (using authenticated page context + CSRF cookie) and inspect DB Ops UI
  await page.evaluate(async () => {
    const csrf = document.cookie
      .split(';')
      .map((s) => s.trim())
      .find((s) => s.startsWith('rustops_csrf='))
      ?.split('=')[1];
    const resp = await fetch('/api/v1/projects', {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        ...(csrf ? { 'X-RustOps-CSRF': decodeURIComponent(csrf) } : {}),
      },
      body: JSON.stringify({
        slug: 'demo-app',
        name: 'Demo App',
        working_dir: '/tmp/demo-app',
        runtime: 'docker',
      }),
    });
    if (!resp.ok && resp.status !== 409) {
      throw new Error(`failed creating demo-app: ${resp.status}`);
    }
  });

  await page.locator('nav[aria-label="Primary"]').getByRole('link', { name: 'Projects' }).click();
  await expect(page.getByText('Demo App').first()).toBeVisible();
  await page.getByRole('button', { name: 'Manage' }).first().click();

  // Switch to Database & Services tab
  await page.getByRole('tab', { name: /Database & Services/i }).click();
  await expect(page.getByRole('heading', { name: /Database, Shared Network & Migrations/i })).toBeVisible();

  // Reveal Cross-Project Connection String
  await page.getByRole('button', { name: 'Connection String' }).click();
  await expect(page.getByText('Cross-Project Connection Details')).toBeVisible();
  await expect(page.getByText('${{demo-app.DATABASE_URL}}')).toBeVisible();

  // Open Upload SQLite / PG Backup panel & switch between SQLite and Postgres tabs
  await page.getByRole('button', { name: 'Upload SQLite / PG Backup' }).click();
  await expect(page.getByText('Upload & Set Database File')).toBeVisible();
  await page.getByRole('button', { name: 'SQLite (.db)' }).click();
  await expect(page.getByText('Container SQLite Path')).toBeVisible();
  await page.getByRole('button', { name: 'PostgreSQL (.dump / .sql)' }).click();
  await expect(page.getByText('Target PostgreSQL Server')).toBeVisible();

  // 3. Databases page renders Postgres & SQLite Volumes/Backups sections
  await page.locator('nav[aria-label="Primary"]').getByRole('link', { name: 'Databases' }).click();
  await expect(page.getByRole('heading', { name: /Databases & Shared Network/i })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'PostgreSQL Databases' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'PostgreSQL Backups & Restore' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'SQLite Persistent Volumes & Backups' })).toBeVisible();

  // 4. Cron Jobs page end-to-end CRUD + live preview + pause + history + delete
  await page.locator('nav[aria-label="Primary"]').getByRole('link', { name: 'Cron Jobs' }).click();
  await expect(page.getByRole('heading', { name: 'Cron Jobs' })).toBeVisible();

  await page.getByRole('button', { name: 'New Cron Job' }).click();
  await expect(page.getByRole('heading', { name: 'New Cron Job' })).toBeVisible();
  await expect(page.getByText('Next 5 UTC runs:')).toBeVisible();

  // Test preset chip live preview
  await page.getByRole('button', { name: /Every 5m/i }).click();
  await expect(page.getByText('Next 5 UTC runs:')).toBeVisible();

  await page.getByLabel('Name').fill('Nightly Backup');
  await page.getByRole('button', { name: 'Create Cron Job' }).click();

  // Appears in table
  await expect(page.getByText('Nightly Backup', { exact: true })).toBeVisible();

  // Pause -> paused badge
  await page.getByRole('button', { name: 'Pause' }).click();
  await expect(page.getByText('paused', { exact: true })).toBeVisible();

  // History modal
  await page.getByRole('button', { name: 'History' }).click();
  await expect(page.getByRole('heading', { name: /Run History — Nightly Backup/i })).toBeVisible();
  await page.getByRole('button', { name: 'Close' }).click();

  // Delete
  await page.getByRole('button', { name: 'Delete' }).click();
  await expect(page.getByText('Nightly Backup', { exact: true })).toHaveCount(0);

  expect(unexpectedNetworkErrors, 'unexpected 4xx/5xx responses').toEqual([]);
  expect(pageErrors, 'page errors').toEqual([]);
  expect(consoleErrors, 'console errors').toEqual([]);
});
