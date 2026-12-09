import { test, expect } from './fixtures';

test.describe.serial('Admin - Preview settings', () => {
  test('shows that previews never sleep by default', async ({ adminPage: page }) => {
    await page.goto('/admin');

    await expect(page.getByTestId('preview-settings').getByText('Previews', { exact: true })).toBeVisible();
    await expect(page.getByTestId('preview-sleep-status')).toContainText(
      'Idle previews keep running until their PR closes.'
    );
    await expect(page.getByLabel('Sleep after (minutes without requests)')).toHaveValue('');
    await expect(page.getByTestId('preview-settings').getByRole('button', { name: 'Never sleep' })).not.toBeVisible();
  });

  test('saves an idle timeout', async ({ adminPage: page }) => {
    await page.goto('/admin');

    await page.getByLabel('Sleep after (minutes without requests)').fill('90');
    await page.getByTestId('preview-settings').getByRole('button', { name: 'Save' }).click();

    await expect(page.getByTestId('preview-sleep-status')).toContainText(
      'Previews sleep after 90 minutes without requests'
    );
    await expect(page.getByTestId('preview-sleep-status')).toContainText('Last changed by testadmin');

    await page.reload();
    await expect(page.getByLabel('Sleep after (minutes without requests)')).toHaveValue('90');
  });

  test('refuses a timeout under 5 minutes', async ({ adminPage: page }) => {
    await page.goto('/admin');

    await page.getByLabel('Sleep after (minutes without requests)').fill('2');
    await page.getByTestId('preview-settings').getByRole('button', { name: 'Save' }).click();

    await expect(page.getByText('Idle timeout must be between 5 and')).toBeVisible();
    await expect(page.getByTestId('preview-sleep-status')).toContainText('Previews sleep after 90 minutes');
  });

  test('turns idle sleep off', async ({ adminPage: page }) => {
    await page.goto('/admin');

    await page.getByTestId('preview-settings').getByRole('button', { name: 'Never sleep' }).click();

    await expect(page.getByTestId('preview-sleep-status')).toContainText(
      'Idle previews keep running until their PR closes.'
    );
    await expect(page.getByLabel('Sleep after (minutes without requests)')).toHaveValue('');
  });
});
