// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import { validatePreferences, writePreferences } from './preferences';
import { THEME_STORAGE_KEY } from '../theme';
import { testSettingsKey, defaultTestSettings } from '../outboundTestSettings';

afterEach(() => {
  localStorage.clear();
  vi.restoreAllMocks();
});
it('rolls back earlier preferences when storage rejects a later write', () => {
  localStorage.setItem(THEME_STORAGE_KEY, 'light');
  const put = Storage.prototype.setItem;
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(function (this: Storage, key, value) {
    if (key === testSettingsKey) throw new DOMException('Full', 'QuotaExceededError');
    put.call(this, key, value);
  });
  expect(() =>
    writePreferences({
      [THEME_STORAGE_KEY]: 'dark',
      [testSettingsKey]: JSON.stringify(defaultTestSettings),
    }),
  ).toThrow('preferences');
  expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe('light');
  expect(localStorage.getItem(testSettingsKey)).toBeNull();
  expect(() =>
    validatePreferences({
      [testSettingsKey]: JSON.stringify({ ...defaultTestSettings, testUrl: 'file:///private' }),
    }),
  ).toThrow();
});
