import { Editor } from '@tiptap/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { openLink } from '@/composables/useExternalLinkGuard';
import { TaskRefDecorations } from '@/lib/documents/task-ref-chip';
import { LinkOpen } from '../link-open';
import { markdownToDoc } from '../markdown';
import { documentExtensions } from '../schema';

vi.mock('@/composables/useExternalLinkGuard', () => ({ openLink: vi.fn(() => true) }));

let editor: Editor;
beforeEach(() => {
  vi.mocked(openLink).mockClear();
  editor = new Editor({
    element: document.createElement('div'),
    extensions: [
      ...documentExtensions(),
      TaskRefDecorations.configure({ tenant: 'acme', tasks: () => [] }),
      LinkOpen,
    ],
    content: markdownToDoc('[外](https://example.com/x) と TASK-1\n'),
  });
});
afterEach(() => editor.destroy());

function click(selector: string, init: MouseEventInit = {}) {
  const event = new MouseEvent('click', { bubbles: true, button: 0, ...init });
  editor.view.dom.querySelector(selector)!.dispatchEvent(event);
  return editor.view.someProp('handleClick', (f) => f(editor.view, 2, event)) ?? false;
}

describe('LinkOpen', () => {
  it('Ctrl+クリックと ⌘+クリックでリンクを開く', () => {
    expect(click('a[href^="https"]', { ctrlKey: true })).toBe(true);
    expect(click('a[href^="https"]', { metaKey: true })).toBe(true);
    expect(openLink).toHaveBeenCalledTimes(2);
    expect(openLink).toHaveBeenCalledWith('https://example.com/x');
  });

  it('修飾キーのないクリックはカーソルを置くだけで開かない', () => {
    expect(click('a[href^="https"]')).toBe(false);
    expect(click('a[href^="https"]', { shiftKey: true })).toBe(false);
    expect(openLink).not.toHaveBeenCalled();
  });

  it('編集できないときと、タスク参照は扱わない', () => {
    editor.setEditable(false);
    expect(click('a[href^="https"]', { ctrlKey: true })).toBe(false);
    editor.setEditable(true);
    // タスク参照は TaskRefDecorations が開く（openLink は呼ばない）
    vi.spyOn(window, 'open').mockReturnValue(null);
    click('a.doc-task-ref', { ctrlKey: true });
    expect(openLink).not.toHaveBeenCalled();
    vi.restoreAllMocks();
  });

  it('中クリック（auxclick の button 1）で開き、既定の動作を止める', () => {
    const a = editor.view.dom.querySelector('a[href^="https"]')!;
    const event = new MouseEvent('auxclick', { bubbles: true, cancelable: true, button: 1 });
    a.dispatchEvent(event);
    expect(openLink).toHaveBeenCalledWith('https://example.com/x');
    expect(event.defaultPrevented).toBe(true);
  });
});
