import { Editor } from '@tiptap/core';
import { navigate } from 'vike/client/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { renderDescription } from '@/lib/markup-renderer';
import { docToMarkdown, markdownToDoc } from '../editor/markdown';
import { documentExtensions } from '../editor/schema';
import {
  type DriveFileTaskLink,
  decorateTaskRefs,
  refreshTaskRefs,
  TaskRefDecorations,
  taskChipElement,
} from '../task-ref-chip';
import { TASK_REF_CARD_SELECTOR } from '@/lib/task-ref-card';

vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));

const task = (seqKey: string, title: string, color = '#22c55e'): DriveFileTaskLink =>
  ({
    task_id: crypto.randomUUID(),
    seq_key: seqKey,
    title,
    source: 'body',
    project: { id: crypto.randomUUID(), key: seqKey.split('-')[0]!, name: 'P' },
    status: { id: crypto.randomUUID(), name: '進行中', color, category: 'in_progress' },
  }) as unknown as DriveFileTaskLink;

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

function editorOf(markdown: string, tasks: DriveFileTaskLink[] = []) {
  const list = { tasks };
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: [
      ...documentExtensions(),
      TaskRefDecorations.configure({ tenant: 'acme', tasks: () => list.tasks }),
    ],
    content: markdownToDoc(markdown),
  });
  editors.push(editor);
  return { editor, list };
}

const refsIn = (root: Element, selector = 'a.kfm-task-ref') =>
  [...root.querySelectorAll(selector)].map((a) => [a.textContent, a.getAttribute('href')]);

describe('taskChipElement', () => {
  it('題を文字として入れ、要素にしない', () => {
    const chip = taskChipElement(task('TASK-1', '<img src=x onerror="alert(1)">'));
    expect(chip.querySelector('img')).toBeNull();
    expect(chip.textContent).toBe('<img src=x onerror="alert(1)">');
    expect(chip.querySelector<HTMLElement>('.doc-task-chip__dot')!.style.backgroundColor).not.toBe(
      '',
    );
  });
});

describe('decorateTaskRefs', () => {
  it('関連タスクに一致する参照だけに札を付け、呼び直しても二重に付かない', async () => {
    const root = document.createElement('div');
    root.innerHTML = await renderDescription('TASK-1 と TASK-2', { taskRef: { tenant: 'acme' } });
    const tasks = [task('TASK-1', '一つ目')];

    decorateTaskRefs(root, tasks);
    decorateTaskRefs(root, tasks);

    const chips = root.querySelectorAll('.doc-task-chip');
    expect(chips).toHaveLength(1);
    expect(chips[0]!.previousElementSibling?.textContent).toBe('TASK-1');
    expect(chips[0]!.textContent).toBe('一つ目');

    decorateTaskRefs(root, []);
    expect(root.querySelectorAll('.doc-task-chip')).toHaveLength(0);
  });
});

describe('TaskRefDecorations', () => {
  // kfm-task-ref.test.ts と同じ入力で、描画と同じ参照をリンクにする
  const CASES = [
    '関連は TASK-58 です',
    'TASK-1',
    '（TASK-58）と、AB2-3。',
    '**TASK-9**',
    'task-58 Task-58 T-58 ABCDEFGHIJK-1 TASK-58-foo TASK-58_x TASK-58a foo/TASK-58 xTASK-58 _TASK-58 ABC-TASK-58',
    '`TASK-58`',
    '```\nTASK-58\n```',
    'https://example.com/TASK-58',
    '[TASK-58](https://example.com)',
    '> [!NOTE]\n> TASK-58 を参照',
  ];

  it.each(CASES)('描画と同じ判定: %s', async (markdown) => {
    const rendered = document.createElement('div');
    rendered.innerHTML = await renderDescription(markdown, { taskRef: { tenant: 'acme' } });
    const { editor } = editorOf(markdown);
    expect(refsIn(editor.view.dom, 'a.doc-task-ref')).toEqual(refsIn(rendered));
  });

  it('関連タスクに札を付け、文書の文字は変えない', () => {
    const markdown = 'TASK-1 と TASK-2\n';
    const { editor, list } = editorOf(markdown, [task('TASK-1', '一つ目')]);
    expect(
      [...editor.view.dom.querySelectorAll('.doc-task-chip')].map((c) => c.textContent),
    ).toEqual(['一つ目']);
    expect(docToMarkdown(editor.getJSON())).toBe(markdown);
    expect(editor.state.doc.textContent).toBe('TASK-1 と TASK-2');

    list.tasks = [task('TASK-1', '一つ目'), task('TASK-2', '二つ目')];
    refreshTaskRefs(editor.view);
    expect(editor.view.dom.querySelectorAll('.doc-task-chip')).toHaveLength(2);
    expect(docToMarkdown(editor.getJSON())).toBe(markdown);
  });

  it('参照に乗ると、本文の外の代わりのリンクへ pointerover / pointerout を送る', async () => {
    const { editor } = editorOf('前 TASK-1 後\n');
    const host = editor.view.dom.parentElement!;
    // ホバーカードの引き金（a.kfm-task-ref）は本文の中に無い。本文を書き換えると描き直されるため
    expect(editor.view.dom.querySelector(TASK_REF_CARD_SELECTOR)).toBeNull();
    const proxy = host.querySelector<HTMLAnchorElement>(TASK_REF_CARD_SELECTOR)!;
    expect(editor.view.dom.contains(proxy)).toBe(false);
    const seen: string[] = [];
    host.addEventListener('pointerover', (e) => e.target === proxy && seen.push('over'));
    host.addEventListener('pointerout', (e) => e.target === proxy && seen.push('out'));

    const link = editor.view.dom.querySelector('a.doc-task-ref')!;
    link.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
    expect(proxy.getAttribute('href')).toBe('/acme/projects/TASK/tasks/TASK-1');
    // 同じリンクの中を動いても送り直さない
    link.dispatchEvent(new PointerEvent('pointerover', { bubbles: true, pointerType: 'mouse' }));
    link.dispatchEvent(
      new PointerEvent('pointerout', {
        bubbles: true,
        pointerType: 'mouse',
        relatedTarget: editor.view.dom,
      }),
    );
    expect(seen).toEqual(['over', 'out']);

    // 代わりのリンクを書き換えても本文の参照は残る
    proxy.setAttribute('aria-details', 'card');
    await Promise.resolve();
    expect(editor.view.dom.contains(link)).toBe(true);
    editor.destroy();
    expect(host.querySelector(TASK_REF_CARD_SELECTOR)).toBeNull();
  });

  it('参照のクリックでタスクを開き、修飾キーつきは新しいタブで開く', () => {
    const { editor } = editorOf('前 TASK-1 後\n');
    const link = editor.view.dom.querySelector('a.doc-task-ref')!;
    const click = (init: MouseEventInit) => {
      const event = new MouseEvent('click', { bubbles: true, button: 0, ...init });
      link.dispatchEvent(event);
      return editor.view.someProp('handleClick', (f) => f(editor.view, 3, event));
    };
    const open = vi.spyOn(window, 'open').mockReturnValue(null);

    expect(click({})).toBe(true);
    expect(navigate).toHaveBeenCalledWith('/acme/projects/TASK/tasks/TASK-1');
    expect(click({ metaKey: true })).toBe(true);
    expect(open).toHaveBeenCalledWith('/acme/projects/TASK/tasks/TASK-1', '_blank', 'noopener');

    // 参照の外のクリックは横取りしない
    const outside = new MouseEvent('click', { bubbles: true, button: 0 });
    editor.view.dom.querySelector('p')!.dispatchEvent(outside);
    expect(editor.view.someProp('handleClick', (f) => f(editor.view, 1, outside))).toBeFalsy();
    open.mockRestore();
  });
});
