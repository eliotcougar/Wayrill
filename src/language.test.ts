// @vitest-environment jsdom
import { afterEach, expect, it, vi } from 'vitest';
import {
  languages,
  translate,
  readLanguage,
  isLanguage,
  languageKey,
  setLanguage,
} from './language';
import zhCN from './locales/zh-CN.json';

afterEach(() => {
  vi.restoreAllMocks();
  setLanguage('en');
  localStorage.removeItem(languageKey);
});

it('provides the same interface keys in every bundled language and falls back to English', () => {
  const files = import.meta.glob('./locales/*.json', { eager: true, import: 'default' });
  for (const [code, name] of Object.entries(languages)) {
    if (!isLanguage(code)) throw new Error(name);
    expect(translate(code, 'An unmapped label')).toBe('An unmapped label');
    if (code === 'en') continue;
    const catalog = files['./locales/' + code + '.json'] as Record<string, string>;
    expect(Object.keys(catalog).sort()).toEqual(Object.keys(zhCN).sort());
    expect(Object.values(catalog).every((value) => value.trim().length > 0)).toBe(true);
    expect(translate(code, 'Language')).toBe(catalog.Language);
    expect(translate(code, 'constructor')).toBe('constructor');
  }
});

it('uses only known stored preferences and keeps the session usable when storage is denied', () => {
  localStorage.setItem(languageKey, 'constructor');
  expect(readLanguage()).toBe('en');
  setLanguage('zh-TW');
  expect(readLanguage()).toBe('zh-TW');
  vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
    throw new Error('blocked');
  });
  setLanguage('ja');
  expect(document.documentElement.lang).toBe('ja');
  expect(readLanguage()).toBe('zh-TW');
  vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
    throw new Error('blocked');
  });
  expect(readLanguage()).toBe('en');
});
