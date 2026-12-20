import { expect, type Locator } from '@playwright/test';

// Exercise a confirmation where compositionend arrives before Enter and
// KeyboardEvent no longer reports composition. Key release ends the gesture.
export async function confirmCandidate(input: Locator, ctrlKey = false) {
  const cancelled = await input.evaluate((field, ctrlKey) => {
    const options = { bubbles: true, cancelable: true, key: 'Enter', ctrlKey };
    field.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
    field.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true, data: '确认' }));
    const cancelled = !field.dispatchEvent(new KeyboardEvent('keydown', options));
    field.dispatchEvent(new KeyboardEvent('keyup', options));
    return cancelled;
  }, ctrlKey);
  expect(cancelled).toBe(true);
}
