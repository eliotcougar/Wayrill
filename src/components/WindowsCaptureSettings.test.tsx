// @vitest-environment jsdom
import { act } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import WindowsCaptureSettings from './WindowsCaptureSettings';
import { serviceCall } from '../serviceClient';
vi.mock('../serviceClient', () => ({
  desktopServiceAvailable: () => true,
  errorText: String,
  serviceCall: vi.fn(),
}));
let root: Root, host: HTMLDivElement;
const snapshot = {
  version: 'first',
  unmatched: ['preserved-sid'],
  packages: [
    { family: 'one', name: 'One app', publisher: 'QA', enabled: false },
    { family: 'two', name: 'Two app', publisher: 'QA', enabled: true },
  ],
};
beforeEach(() => {
  (globalThis as unknown as { IS_REACT_ACT_ENVIRONMENT: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  vi.mocked(serviceCall).mockResolvedValue(structuredClone(snapshot));
  host = document.createElement('div');
  document.body.appendChild(host);
  root = createRoot(host);
});
afterEach(async () => {
  await act(async () => root.unmount());
  host.remove();
  vi.clearAllMocks();
});
const button = (text: string) =>
  [...host.querySelectorAll('button')].find((b) => b.textContent === text)!;
it('applies only changed visible permissions with the complete-list version', async () => {
  await act(async () => root.render(<WindowsCaptureSettings />));
  const search = host.querySelector<HTMLInputElement>(
    'input[aria-label="Search loopback packages"]',
  )!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(search, 'One');
    search.dispatchEvent(new Event('input', { bubbles: true }));
  });
  await act(async () => button('Enable visible').click());
  await act(async () => button('Apply permissions (1)').click());
  expect(serviceCall).toHaveBeenCalledWith('windows.loopback.set', {
    expectedVersion: 'first',
    changes: [{ family: 'one', enabled: true }],
  });
  expect(host.textContent).toContain('1 unmatched exemptions');
});
