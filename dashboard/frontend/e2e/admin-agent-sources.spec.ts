import { test, expect } from './fixtures';

// Agent sources: an admin defines one, an intake source runs its tasks with it, and a member
// can pick it in Create Task.
test.describe('Admin - Agent Sources', () => {
  test('create, use from an intake source and the task form, then delete', async ({ adminPage: page }) => {
    const name = `Qwen maki ${Date.now()}`;
    // An intake source of its own: editing a seeded one would reorder the seeded rows that
    // admin-intake.spec.ts reads
    const intakeName = `Agent source intake ${Date.now()}`;
    const created = await page.request.post('/api/admin/intake/sources', {
      data: { name: intakeName, provider: 'github', target_repo: 'e2eorg/agentsrc', run_as_user: 'testadmin' },
    });
    expect(created.ok()).toBeTruthy();
    const intakeId = (await created.json()).id;
    await page.goto('/admin');

    const section = page.getByTestId('agent-sources');
    await expect(section.getByText('Agent Sources', { exact: true })).toBeVisible();
    await section.getByRole('button', { name: /Add Agent Source/ }).click();

    let dialog = page.getByRole('dialog');
    await dialog.getByLabel('Name').fill(name);
    await dialog.getByLabel('Harness').selectOption('maki');
    await expect(dialog.getByLabel('Provider')).toHaveValue('openai-compatible');
    await dialog.getByLabel('Base URL').fill('https://llm.example.com/v1/');
    await dialog.getByLabel('Model').fill('qwen4-35b-a3b');
    await dialog.getByLabel('Context window').fill('98304');

    // The key is required to create
    await dialog.getByRole('button', { name: 'Save' }).click();
    await expect(dialog.getByText('An API key is required')).toBeVisible();

    await dialog.getByLabel(/API key/).fill('sk-test-not-a-real-key');
    await dialog.getByRole('button', { name: 'Save' }).click();
    await expect(dialog).toBeHidden();

    const row = section.locator('tr').filter({ hasText: name });
    await expect(row.getByText('maki', { exact: true })).toBeVisible();
    // The trailing slash is dropped
    await expect(row.getByText('at https://llm.example.com/v1', { exact: false })).toBeVisible();
    await expect(section.getByText('sk-test-not-a-real-key')).toHaveCount(0);

    // An intake source picks it
    const intakeRow = page.locator('tr').filter({ hasText: intakeName });
    await intakeRow.getByTitle('Edit').click();
    dialog = page.getByRole('dialog');
    await dialog.getByLabel('Agent source').selectOption({ label: name });
    await dialog.getByRole('button', { name: /Save|Update/ }).click();
    await expect(dialog).toBeHidden();
    await expect(intakeRow.getByTitle('Tasks run with this agent source').filter({ hasText: name })).toBeVisible();

    // Create Task offers it
    await page.goto('/tasks');
    await page.getByRole('button', { name: /New Task|Create Task|Cancel/ }).first().click();
    await expect(page.getByLabel('Agent').locator('option', { hasText: name })).toHaveCount(1);

    // Deleting it sends the intake source back to the default
    await page.goto('/admin');
    await section.locator('tr').filter({ hasText: name }).getByRole('button', { name: `Delete ${name}` }).click();
    await page.getByRole('dialog').getByRole('button', { name: 'Delete' }).click();
    await expect(section.getByText(name)).toHaveCount(0);
    await expect(intakeRow).toBeVisible();
    await expect(intakeRow.getByTitle('Tasks run with this agent source')).toHaveCount(0);

    const removed = await page.request.delete(`/api/admin/intake/sources/${intakeId}`);
    expect(removed.ok()).toBeTruthy();
  });

  test('a harness that cannot use the provider is refused', async ({ adminPage: page }) => {
    const res = await page.request.post('/api/admin/agent-sources', {
      data: {
        name: `Bad ${Date.now()}`,
        harness: 'claude',
        provider: 'openai-compatible',
        base_url: 'https://llm.example.com/v1',
        model: 'qwen4-35b-a3b',
        api_key: 'k',
      },
    });
    expect(res.status()).toBe(400);
  });
});
