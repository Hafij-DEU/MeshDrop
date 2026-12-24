import { t } from './i18n.ts';

export async function notifyWirelessDebugging(id: string, name: string): Promise<void> {
  const answer = await window.meshdrop.appSend(id, { kind: 'desk-debugging-request', reason: 'feature' });
  if (answer.status === 200) return;
  const error = answer.body && typeof answer.body === 'object' ? (answer.body as { error?: string }).error : undefined;
  if (error === 'notifications-disabled') {
    throw new Error(t('Allow Reefora Drop notifications on {name} to receive the prompt.', { name }));
  }
  throw new Error(t('Could not send the Wireless debugging prompt to {name}.', { name }));
}
