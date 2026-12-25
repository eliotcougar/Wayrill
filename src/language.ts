import { useSyncExternalStore } from 'react';
import de from './locales/de.json';
import es from './locales/es.json';
import fr from './locales/fr.json';
import it from './locales/it.json';
import ja from './locales/ja.json';
import ko from './locales/ko.json';
import ptBR from './locales/pt-BR.json';
import ru from './locales/ru.json';
import zhCN from './locales/zh-CN.json';
import zhTW from './locales/zh-TW.json';

export const languages = {
  en: 'English',
  'zh-CN': '简体中文',
  'zh-TW': '繁體中文',
  ja: '日本語',
  ko: '한국어',
  de: 'Deutsch',
  es: 'Español',
  fr: 'Français',
  it: 'Italiano',
  'pt-BR': 'Português (Brasil)',
  ru: 'Русский',
};
export type Language = keyof typeof languages;
const translations: Record<Exclude<Language, 'en'>, typeof zhCN> = {
  de,
  es,
  fr,
  it,
  ja,
  ko,
  'pt-BR': ptBR,
  ru,
  'zh-CN': zhCN,
  'zh-TW': zhTW,
};
export const languageKey = 'wayrill.appearance.language';
export const isLanguage = (s: string | null): s is Language =>
  s !== null && Object.hasOwn(languages, s);
export function readLanguage(): Language {
  try {
    const stored = window.localStorage.getItem(languageKey);
    if (isLanguage(stored)) return stored;
  } catch {
    // The editor is usable even if the WebView denies access to storage.
  }
  return 'en';
}

// Only pass interface copy here. Graph labels, tags and server data belong to the user.
export function translate(language: Language, message: string): string {
  if (language === 'en') return message;
  const catalog: Record<string, string> = translations[language];
  return Object.hasOwn(catalog, message) ? catalog[message] : message;
}
function stateFor(language: Language, temporary = false) {
  return { language, temporary, t: (message: string) => translate(language, message) };
}
let state = stateFor(readLanguage());
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
export function setLanguage(language: Language) {
  let temporary = false;
  try {
    window.localStorage.setItem(languageKey, language);
  } catch {
    temporary = true;
  }
  state = stateFor(language, temporary);
  document.documentElement.lang = language;
  listeners.forEach((notify) => notify());
}
export function useLanguage() {
  return useSyncExternalStore(subscribe, () => state);
}
