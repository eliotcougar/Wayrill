import { boundedText } from '@wayrill/core/text';
export * from '@wayrill/core/text';

export function suffixedName(name: string, suffix: string, limit = 128) {
  return boundedText(name, limit - suffix.length) + suffix;
}
