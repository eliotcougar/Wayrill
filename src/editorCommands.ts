import type { Menu, MenuItem } from './components/MenuBar';

// A command can have several entry points. Visibility gates execution too,
// including shortcuts that have no menu in an embedded editor.
export function commandScope(visible: boolean, busy = false) {
  return (
    label: string,
    run: () => void,
    { shortcut, disabled }: { shortcut?: string; disabled?: boolean } = {},
  ) => {
    const enabled = visible && !busy && !disabled;
    return {
      label,
      visible,
      shortcut,
      disabled: !enabled,
      action: () => {
        if (enabled) run();
      },
    };
  };
}

export function commandMenu(
  label: string,
  ...sections: (MenuItem & { visible: boolean })[][]
): Menu {
  const items: MenuItem[] = [];
  for (const section of sections) {
    const shown = section.filter((item) => item.visible);
    if (!shown.length) continue;
    if (items.length) items.push({ label: '', separator: true });
    items.push(...shown);
  }
  return { label, items };
}

export function editorShortcut(event: KeyboardEvent) {
  const target = event.target;
  if (!(target instanceof Element) || event.isComposing || event.altKey) return;
  const control = event.ctrlKey || event.metaKey;
  const key = event.key.toLowerCase();
  if (control && key === 's') return 'save';
  if (control && key === 'o') return 'open';
  if (target.closest('input,textarea,select,[contenteditable="true"]')) return;
  if (control) {
    switch (key) {
      case 'z':
        return event.shiftKey ? 'redo' : 'undo';
      case 'y':
        return 'redo';
      case 'd':
        return 'duplicate';
      case 'a':
        return 'selectAll';
    }
  } else {
    switch (key) {
      case 'f':
        return 'fit';
      case 'n':
        return 'addNode';
      case 'v':
        return 'select';
      case 'h':
        return 'pan';
      case '?':
        return 'help';
      case ' ':
        if (target.tagName !== 'BUTTON') return 'holdPan';
        break;
    }
  }
  if (key === 'delete' || key === 'backspace') return 'remove';
  return undefined;
}
