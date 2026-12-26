import { defineConfig } from 'oxlint';

// Native checks shared by both frontends. Aquifer keeps its ESLint rules for
// production TypeScript and React, with the project's own TypeScript version.
export default defineConfig({
  plugins: ['typescript', 'oxc', 'unicorn', 'promise', 'jsx-a11y', 'vitest'],
  categories: { correctness: 'off' },
  options: { typeAware: true, maxWarnings: 0, reportUnusedDisableDirectives: 'warn' },
  rules: {
    'eslint/array-callback-return': 'error',
    'eslint/no-unsafe-negation': 'error',
    'eslint/no-self-compare': 'error',
    'eslint/no-template-curly-in-string': 'error',
    'eslint/no-eval': 'error',
    'eslint/no-new-func': 'error',
    'oxc/bad-comparison-sequence': 'error',
    'oxc/bad-min-max-func': 'error',
    'oxc/bad-object-literal-comparison': 'error',
    'oxc/bad-replace-all-arg': 'error',
    'oxc/uninvoked-array-callback': 'error',
    'oxc/missing-throw': 'error',
    'oxc/misrefactored-assign-op': 'error',
    'oxc/no-accumulating-spread': 'error',
    'unicorn/no-array-fill-with-reference-type': 'error',
    'unicorn/no-await-in-promise-methods': 'error',
    'unicorn/no-invalid-fetch-options': 'error',
    'unicorn/no-invalid-remove-event-listener': 'error',
    'promise/no-multiple-resolved': 'error',
    'promise/no-return-in-finally': 'error',
    'typescript/no-unnecessary-condition': ['error', { checkTypePredicates: true }],
    'eslint/no-unreachable': 'error',
    'eslint/no-unreachable-loop': 'error',
  },
  overrides: [
    {
      files: ['**/*.{ts,tsx}'],
      excludeFiles: ['**/main.tsx', '**/simulationMain.tsx'],
      rules: {
        'eslint/no-restricted-imports': [
          'error',
          {
            patterns: [
              { group: ['**/*.css'], message: 'Load CSS from the stylesheet entry point.' },
            ],
          },
        ],
      },
    },
    {
      files: ['**/*.{ts,tsx}', 'extensions/companion/*.js'],
      excludeFiles: ['**/*.test.{ts,tsx,js}'],
      rules: { 'typescript/no-unsafe-type-assertion': 'error' },
    },
    {
      files: ['**/*.tsx'],
      rules: {
        'jsx-a11y/aria-props': 'error',
        'jsx-a11y/aria-proptypes': 'error',
        'jsx-a11y/aria-role': 'error',
        'jsx-a11y/role-has-required-aria-props': 'error',
        'jsx-a11y/role-supports-aria-props': 'error',
        'jsx-a11y/no-aria-hidden-on-focusable': 'error',
        'jsx-a11y/tabindex-no-positive': 'error',
      },
    },
    {
      files: ['**/*.test.{ts,tsx}'],
      rules: {
        'typescript/no-floating-promises': 'error',
        'vitest/no-focused-tests': 'error',
        'vitest/no-disabled-tests': 'error',
        'vitest/no-identical-title': 'error',
        'vitest/valid-expect-in-promise': 'error',
        'vitest/require-awaited-expect-poll': 'error',
      },
    },
  ],
});
