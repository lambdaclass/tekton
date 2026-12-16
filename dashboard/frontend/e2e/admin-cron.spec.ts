import { APIRequestContext } from '@playwright/test';
import { test, expect, TEST_IDS } from './fixtures';

const { job, runningTask, heldTask, orphanedJob } = TEST_IDS.cron;

interface CronJobRow {
  id: number;
  name: string;
  next_run_at: string | null;
  active_task_id: string | null;
  shared_prs: boolean;
}

async function findJob(request: APIRequestContext, name: string): Promise<CronJobRow> {
  const resp = await request.get('/api/admin/cron/jobs');
  expect(resp.ok()).toBeTruthy();
  const jobs: CronJobRow[] = await resp.json();
  const found = jobs.find((j) => j.name === name);
  expect(found, `Cron job "${name}" not found`).toBeDefined();
  return found!;
}

async function setTaskStatus(request: APIRequestContext, taskId: string, status: string) {
  const resp = await request.patch(`/api/test/tasks/${taskId}/status`, { data: { status } });
  expect(resp.status()).toBe(204);
}

test.describe('Admin - Cron Jobs section', () => {
  // The tick test fires the scheduler, which must not find another test's job due
  test.describe.configure({ mode: 'serial' });

  test('a tick is skipped while the last run is still going', async ({ adminPage: page }) => {
    await setTaskStatus(page.request, runningTask, 'running_claude');
    const seeded = await findJob(page.request, job.name);
    expect(seeded.active_task_id).toBe(runningTask);

    const tick = await page.request.post(`/api/test/cron/jobs/${seeded.id}/tick`);
    expect(tick.status()).toBe(204);

    // The tick moved on to the next one, without starting a task
    const after = await findJob(page.request, job.name);
    expect(after.active_task_id).toBe(runningTask);
    expect(new Date(after.next_run_at!).getTime()).toBeGreaterThan(Date.now());
    const runs = await (await page.request.get(`/api/admin/cron/jobs/${seeded.id}/runs`)).json();
    expect(runs[0]).toMatchObject({ trigger: 'schedule', outcome: 'skipped', task_id: runningTask });
    expect(runs.some((r: { outcome: string }) => r.outcome === 'started')).toBe(false);

    await page.goto('/admin');
    const section = page.locator('[class*="card"]').filter({ hasText: 'Cron Jobs' });
    const row = section.locator('tr').filter({ hasText: job.name });
    await expect(row.getByText(job.schedule)).toBeVisible();
    await expect(row.getByRole('link', { name: runningTask.slice(0, 6) })).toHaveAttribute(
      'href',
      `/tasks/${runningTask}`,
    );

    // Run now is skipped the same way
    await row.getByTitle('Run now').click();
    await expect(row.getByText('Skipped: the previous run is still going.')).toBeVisible();

    await row.getByTitle('Run history').click();
    const dialog = page.getByRole('dialog');
    await expect(dialog.getByText('Run History')).toBeVisible();
    const historyRows = dialog.locator('tbody tr');
    await expect(historyRows).toHaveCount(2);
    await expect(historyRows.nth(0)).toContainText('Run now');
    await expect(historyRows.nth(0)).toContainText('skipped');
    await expect(historyRows.nth(1)).toContainText('Schedule');
    await expect(historyRows.nth(1)).toContainText('The previous run was still going');
  });

  test('a finished run frees the job', async ({ adminPage: page }) => {
    await setTaskStatus(page.request, runningTask, 'completed');
    try {
      const after = await findJob(page.request, job.name);
      expect(after.active_task_id).toBeNull();
      await page.goto('/admin');
      const section = page.locator('[class*="card"]').filter({ hasText: 'Cron Jobs' });
      await expect(section.locator('tr').filter({ hasText: job.name }).getByText('Idle')).toBeVisible();
    } finally {
      await setTaskStatus(page.request, runningTask, 'running_claude');
    }
  });

  test('a task is not reopened while a run works on its PR', async ({ adminPage: page }) => {
    await setTaskStatus(page.request, runningTask, 'running_claude');
    const reopen = () => page.request.post(`/api/tasks/${heldTask.id}/reopen`);

    const held = await reopen();
    expect(held.status()).toBe(400);
    expect((await held.json()).error).toContain(`pull request #${heldTask.pr} (task ${runningTask})`);

    // Once the run finishes, its hold no longer counts: the next check is what refuses it
    await setTaskStatus(page.request, runningTask, 'completed');
    try {
      const free = await reopen();
      expect((await free.json()).error).not.toContain('pull request');
    } finally {
      await setTaskStatus(page.request, runningTask, 'running_claude');
    }
  });

  test('a run fails when its run_as_user is gone', async ({ adminPage: page }) => {
    await page.goto('/admin');
    const section = page.locator('[class*="card"]').filter({ hasText: 'Cron Jobs' });
    const row = section.locator('tr').filter({ hasText: orphanedJob.name });

    await row.getByTitle('Run now').click();
    await expect(row.getByText(`run_as_user '${orphanedJob.runAs}' not found`)).toBeVisible();
    // No task was created for it
    expect((await findJob(page.request, orphanedJob.name)).active_task_id).toBeNull();

    await row.getByTitle('Run history').click();
    const run = page.getByRole('dialog').locator('tbody tr').first();
    await expect(run).toContainText('failed');
    await expect(run).toContainText(orphanedJob.runAs);
  });

  test('rejects an invalid base branch', async ({ adminPage: page }) => {
    const resp = await page.request.post('/api/admin/cron/jobs', {
      data: {
        name: 'Bad branch',
        schedule: '0 6 * * 1',
        prompt: 'Do something',
        target_repo: 'testorg/testrepo',
        target_base_branch: '--upload-pack=x',
        run_as_user: 'testadmin',
      },
    });
    expect(resp.status()).toBe(400);
    expect((await resp.json()).error).toBe("Invalid branch name '--upload-pack=x'");
  });

  test('rejects an invalid schedule', async ({ adminPage: page }) => {
    await page.goto('/admin');
    const section = page.locator('[class*="card"]').filter({ hasText: 'Cron Jobs' });
    const dialog = page.getByRole('dialog');

    await section.getByRole('button', { name: /Add Cron Job/ }).click();
    await expect(dialog.getByLabel('Run As User')).toHaveValue('testadmin');
    await dialog.getByLabel('Name').fill('Broken schedule');
    await dialog.getByLabel(/^Schedule/).fill('0 25 * * *');
    await dialog.getByLabel('Prompt').fill('Do something');
    await dialog.getByLabel('Target Repo').fill('testorg/testrepo');
    await dialog.getByRole('button', { name: 'Create Job' }).click();
    await expect(dialog.getByText("Invalid schedule '0 25 * * *': hour: 25 is outside 0-23")).toBeVisible();
    await dialog.getByRole('button', { name: 'Cancel' }).click();
  });

  test('create, disable, edit and delete a job', async ({ adminPage: page }) => {
    await page.goto('/admin');
    const section = page.locator('[class*="card"]').filter({ hasText: 'Cron Jobs' });
    const dialog = page.getByRole('dialog');
    const name = 'Weekly deps bump';

    await section.getByRole('button', { name: /Add Cron Job/ }).click();
    await dialog.getByLabel('Name').fill(name);
    await dialog.getByLabel(/^Schedule/).fill('0 6 * * 1');
    await dialog.getByLabel('Prompt').fill('Bump outdated dependencies and fix what breaks');
    await dialog.getByLabel('Target Repo').fill('testorg/frontend');
    await expect(dialog.getByLabel("Let runs update this job's open PRs")).not.toBeChecked();
    await dialog.getByRole('button', { name: 'Create Job' }).click();
    await expect(dialog).not.toBeVisible();

    const row = section.locator('tr').filter({ hasText: name });
    await expect(row.getByText('0 6 * * 1')).toBeVisible();
    await expect(row.getByText('Idle')).toBeVisible();
    const created = await findJob(page.request, name);
    expect(created.shared_prs).toBe(false);
    // Mondays at 06:00 UTC
    const next = new Date(created.next_run_at!);
    expect(next.getUTCDay()).toBe(1);
    expect(next.getUTCHours()).toBe(6);

    await row.getByText('On', { exact: true }).click();
    await expect(row.getByText('Off', { exact: true })).toBeVisible();
    expect((await findJob(page.request, name)).next_run_at).toBeNull();

    await row.getByTitle('Edit').click();
    await dialog.getByLabel(/^Schedule/).fill('30 7 * * 2');
    await dialog.getByLabel("Let runs update this job's open PRs").check();
    await dialog.getByRole('button', { name: 'Save Changes' }).click();
    await expect(dialog).not.toBeVisible();
    await expect(row.getByText('30 7 * * 2')).toBeVisible();
    await expect(row.getByText('Updates PRs')).toBeVisible();
    expect((await findJob(page.request, name)).shared_prs).toBe(true);
    // Still disabled, so still no next run
    expect((await findJob(page.request, name)).next_run_at).toBeNull();

    await row.getByTitle('Delete').click();
    await dialog.getByRole('button', { name: 'Delete' }).click();
    await expect(section.locator('tr').filter({ hasText: name })).toHaveCount(0);
  });
});
