import { expect, test } from '@playwright/test';

const ADMIN_USER = process.env.RUSTOPS_ADMIN_USER || 'admin';
const ADMIN_PASS =
  process.env.RUSTOPS_ADMIN_PASS ||
  process.env.RUSTOPS_ADMIN_PASSWORD ||
  'RustOpsTestPass123!';

test('v1.2 end-to-end UI smoke: auth gate, all 10 views, reusable GitHub credential, real Git deploy, env secrets, webhook, backup restore drill', async ({
  page,
}) => {
  const SAMPLE_GIT_REPO = process.env.RUSTOPS_SAMPLE_GIT_REPO || '';
  const consoleErrors: string[] = [];
  const pageErrors: string[] = [];
  const unexpectedNetworkErrors: string[] = [];
  let allowInitialAuthMe401 = true;

  page.on('console', (msg) => {
    if (msg.type() === 'error') {
      const text = msg.text();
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
  await expect(page.locator('nav[aria-label="Primary"]')).toHaveCount(0);

  // 2. Sign in with valid admin credentials.
  await page.getByLabel('Username').fill(ADMIN_USER);
  await page.getByLabel('Password').fill(ADMIN_PASS);
  await page.getByRole('button', { name: 'Sign in' }).click();

  await expect(page.getByRole('heading', { name: 'System Overview' })).toBeVisible();
  allowInitialAuthMe401 = false;

  // 3. Verify all 11 sidebar views exist with zero dead routes.
  const navLinks = page.locator('nav[aria-label="Primary"] a');
  await expect(navLinks).toHaveCount(11);
  await expect(navLinks).toHaveText([
    /Overview/,
    /Projects/,
    /Deployments/,
    /Domains/,
    /Credentials/,
    /Services/,
    /Supervisor/,
    /Discovery/,
    /Backups/,
    /Jobs/,
    /Audit Log/,
  ]);

  // 3a. Reusable Credentials journey: save GitHub credential once, never expose token.
  await page.getByRole('link', { name: 'Credentials' }).click();
  await expect(page.getByRole('heading', { name: 'Credentials', exact: true })).toBeVisible();
  await page.getByRole('button', { name: '+ Add Credential' }).first().click();
  await page.getByLabel('Label / Account Name').fill('My GitHub');
  await page.getByLabel('Provider').selectOption('github');
  await page.getByLabel('Personal Access Token').fill('ghp_e2e_reusable_secret_42');
  await page.getByRole('button', { name: 'Save Credential' }).click();
  await expect(page.getByText('My GitHub', { exact: true })).toBeVisible();
  await expect(page.locator('body')).not.toContainText('ghp_e2e_reusable_secret_42');

  // 3b. Real Git-to-Deploy PaaS user journey inside Projects UI:
  // Select saved GitHub credential -> auto-load repos -> 1-click Import -> deploy with rustops.toml!
  await page.getByRole('link', { name: 'Projects' }).click();
  await expect(page.getByRole('heading', { name: 'Projects', exact: true })).toBeVisible();
  if (SAMPLE_GIT_REPO) {
    await page.getByRole('button', { name: '+ New Project' }).first().click();
    await page.getByLabel(/Saved Git Credential/).selectOption({ label: 'My GitHub (github)' });
    await expect(page.getByText('l8PYGIT/demo-web-app')).toBeVisible({ timeout: 10_000 });
    await page.getByRole('button', { name: 'Import', exact: true }).click();
    await expect(page.getByLabel('Project Name')).toHaveValue('Demo Web App');
    await expect(page.getByLabel('GitHub / Git Repository URL')).toHaveValue(SAMPLE_GIT_REPO);
    await page.getByLabel(/Loopback Port/).fill('8091');
    await page.getByRole('button', { name: 'Create Project' }).click();

    await expect(page.getByRole('heading', { name: 'Demo Web App' })).toBeVisible();
    await expect(page.getByText('Credential: My GitHub')).toBeVisible();
    await page.getByRole('button', { name: 'Deploy Now' }).first().click();
    await expect(page.getByText('succeeded')).toBeVisible({ timeout: 15_000 });
    await page.getByRole('button', { name: 'Build Logs' }).click();
    await expect(page.locator('pre')).toContainText('[git] cloned');
    await expect(page.locator('pre')).toContainText('[manifest] loaded rustops.toml');

    // Bulk .env import -> Load Current .env -> edit & replace_all -> Single Variable encrypted secret
    await page.getByRole('tab', { name: /Environment/ }).click();
    await page.getByLabel(/Paste or edit \.env content/).fill('# Bulk test\nDATABASE_URL=postgres://u:p@db/app\nBOT_TOKEN="tok_secret_777"');
    await page.getByRole('button', { name: /Save \.env \(2\)/ }).click();
    await expect(page.getByRole('cell', { name: 'DATABASE_URL' })).toBeVisible();
    await expect(page.getByRole('cell', { name: 'BOT_TOKEN' })).toBeVisible();
    await expect(page.locator('body')).not.toContainText('tok_secret_777');

    // Load existing .env into editor, modify & delete BOT_TOKEN via replace_all
    await page.getByRole('button', { name: 'Load Current .env' }).click();
    await expect(page.getByLabel(/Paste or edit \.env content/)).toHaveValue(/DATABASE_URL=postgres:\/\/u:p@db\/app/);
    await page.getByLabel(/Paste or edit \.env content/).fill('DATABASE_URL=postgres://u:p@db/app_v2\n');
    await page.getByRole('button', { name: /Save \.env \(1\)/ }).click();
    await expect(page.getByRole('cell', { name: 'DATABASE_URL' })).toBeVisible();
    await expect(page.getByRole('cell', { name: 'BOT_TOKEN' })).toHaveCount(0);

    await page.getByRole('button', { name: 'Single Variable' }).click();
    await page.getByLabel(/Key/).fill('APP_API_KEY');
    await page.getByLabel(/Secret Value/).fill('super-secret-value-999');
    await page.getByRole('button', { name: 'Add / Update Secret' }).click();
    await expect(page.getByRole('cell', { name: 'APP_API_KEY' })).toBeVisible();
    await expect(page.locator('body')).not.toContainText('super-secret-value-999');

    // Git & Webhook secret generation
    await page.getByRole('tab', { name: 'Git & Webhook' }).click();
    await page.getByRole('button', { name: 'Generate Secret' }).click();
    await expect(page.getByText(/New HMAC-SHA256 webhook secret generated/)).toBeVisible();

    // Domains tab pre-fills project loopback upstream
    await page.getByRole('tab', { name: /Domains/ }).click();
    await expect(page.getByLabel('Loopback Upstream')).toHaveValue('http://127.0.0.1:8091');
  }
  await page.getByRole('link', { name: 'Overview' }).click();
  await expect(page.getByRole('heading', { name: 'System Overview' })).toBeVisible();

  // 4. Overview host metrics + Panel Updates checker + System Check -> Jobs live SSE completion.
  await expect(page.getByText('Agent Online')).toBeVisible();
  await expect(page.getByRole('heading', { name: 'System Optimizer (RAM, Swap & Journal)' })).toBeVisible();
  await expect(page.getByRole('button', { name: 'Optimize RAM & Swap' })).toBeVisible();
  await expect(page.getByRole('heading', { name: 'Panel Updates' })).toBeVisible();
  if (process.env.RUSTOPS_EXPECT_UPDATE_TAG) {
    const tag = process.env.RUSTOPS_EXPECT_UPDATE_TAG;
    await page.getByRole('button', { name: 'Check for Updates' }).click();
    await expect(page.getByText(`Update available: ${tag}`)).toBeVisible();
    await expect(page.getByRole('button', { name: `Update to ${tag}` })).toBeVisible();
  }
  await page.getByRole('button', { name: 'Run System Check' }).click();
  await expect(page.getByText(/System check queued/)).toBeVisible();
  await page.getByRole('button', { name: 'View Jobs →' }).click();

  await expect(page.getByRole('heading', { name: 'Jobs' })).toBeVisible();
  await expect(page.getByTestId('sse-status')).toHaveText('Connected');
  await expect(page.locator('tbody tr').first()).toContainText('succeeded', { timeout: 15_000 });

  // 5. Walk Discovery, Services, Deployments, Domains views.
  await page.getByRole('link', { name: 'Discovery' }).click();
  await expect(page.getByRole('heading', { name: 'Discovery' })).toBeVisible();

  await page.getByRole('link', { name: 'Services' }).click();
  await expect(page.getByRole('heading', { name: 'Services', exact: true })).toBeVisible();

  await page.getByRole('link', { name: 'Supervisor' }).click();
  await expect(page.getByRole('heading', { name: 'Supervisor', exact: true })).toBeVisible();

  await page.getByRole('link', { name: 'Deployments' }).click();
  await expect(page.getByRole('heading', { name: 'Deployments', exact: true })).toBeVisible();

  await page.getByRole('link', { name: 'Domains' }).click();
  await expect(page.getByRole('heading', { name: 'Nginx Manager & Domains' })).toBeVisible();

  // Save Auto-Subdomain Defaults (wildcard TLS) and verify persistence
  await page.getByRole('tab', { name: 'Auto-Subdomain Defaults' }).click();
  await page.getByLabel('Automatically assign a subdomain on every project deployment').check();
  await page.getByLabel('Base Domain').fill('l8py.com');
  await page.getByLabel('Default SSL Mode').selectOption('custom');
  await page.getByLabel('Wildcard / Custom Certificate Path').fill('/etc/ssl/certs/l8py.crt');
  await page.getByLabel('Wildcard / Custom Private Key Path').fill('/etc/ssl/private/l8py.key');
  await page.getByRole('button', { name: 'Save Auto-Subdomain Settings' }).click();
  await expect(page.getByText(/Auto-subdomain enabled for \*\.l8py\.com/)).toBeVisible();

  // Open Migrate Legacy Nginx tab and verify scanner UI
  await page.getByRole('tab', { name: /Migrate Legacy Nginx/ }).click();
  await expect(page.getByRole('heading', { name: 'Legacy Nginx Config Migration' })).toBeVisible();
  if (process.env.RUSTOPS_EXPECT_LEGACY_SITE) {
    await expect(page.getByText(process.env.RUSTOPS_EXPECT_LEGACY_SITE)).toBeVisible();
  }

  // 6. Backups: create WAL-safe online backup and pass isolated restore drill live!
  await page.getByRole('link', { name: 'Backups' }).click();
  await expect(page.getByRole('heading', { name: 'Backups & Cleanup' })).toBeVisible();
  await page.getByRole('button', { name: 'Create Online Backup' }).click();
  await expect(page.getByText(/Online backup created/)).toBeVisible();
  await page.getByRole('button', { name: 'Verify Restore' }).first().click();
  await expect(page.getByText(/PRAGMA integrity_check=ok/)).toBeVisible();
  await expect(page.locator('tbody tr').first()).toContainText('Verified');

  // 7. Audit Log records login, system.check, backup.create, backup.verify_restore.
  await page.getByRole('link', { name: 'Audit Log' }).click();
  const auditTable = page.locator('tbody');
  await expect(auditTable).toContainText('auth.login');
  await expect(auditTable).toContainText('backup.verify_restore');

  // 8. Verify mobile responsive drawer (390x844) opens, navigates, closes, with zero horizontal overflow.
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(page.getByRole('button', { name: 'Open navigation menu' })).toBeVisible();
  await page.getByRole('button', { name: 'Open navigation menu' }).click();
  await page.getByRole('link', { name: 'Domains' }).click();
  await expect(page.getByRole('heading', { name: 'Nginx Manager & Domains' })).toBeVisible();
  const hasHorizontalOverflow = await page.evaluate(
    () => document.documentElement.scrollWidth > document.documentElement.clientWidth + 2,
  );
  expect(hasHorizontalOverflow).toBe(false);
  await page.setViewportSize({ width: 1280, height: 720 });

  // 9. Reload preserves session; Sign out returns to Login gate.
  await page.reload();
  await expect(page.getByRole('heading', { name: 'Nginx Manager & Domains' })).toBeVisible();
  await page.getByRole('button', { name: 'Sign out' }).click();
  await expect(page.getByLabel('Username')).toBeVisible();

  expect(consoleErrors).toEqual([]);
  expect(pageErrors).toEqual([]);
  expect(unexpectedNetworkErrors).toEqual([]);
});
