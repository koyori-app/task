import { Editor } from '@tiptap/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { docToMarkdown, markdownToDoc } from '../markdown';
import { editorExtensions, type EditorContext, RENDER_DELAY_MS } from '../node-views';

const FILE = '/v1/drive/files/0b6f3d4e-1c2a-4f5b-8d9e-0a1b2c3d4e5f/content';
const PERMALINK =
  'https://github.com/acme/backend/blob/a3f92c1e7b81d4000000000000000000000000aa/src/a.rs#L1-L3';

const editors: Editor[] = [];
beforeEach(() => vi.useFakeTimers());
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
  vi.useRealTimers();
});

function editorOf(markdown: string, context: EditorContext = {}) {
  const editor = new Editor({
    element: document.createElement('div'),
    extensions: editorExtensions(context),
    content: markdownToDoc(markdown),
  });
  editors.push(editor);
  // NodeView と装飾は見た目だけ。Markdown は変えない
  expect(docToMarkdown(editor.getJSON())).toBe(docToMarkdown(markdownToDoc(markdown)));
  return editor;
}

describe('MermaidCodeBlock', () => {
  it('mermaid のソースの下に図を置き、ソースを変えると 500 ms 後に作り直す', async () => {
    const editor = editorOf('```mermaid\ngraph TD; A-->B\n```\n');
    const first = editor.view.dom.querySelector('kfm-mermaid')!;
    expect(first.textContent).toBe('graph TD; A-->B');
    expect(first.closest('[contenteditable="false"]')).not.toBeNull();

    editor.commands.insertContentAt(editor.state.doc.content.size - 1, ';B-->C');
    await vi.advanceTimersByTimeAsync(RENDER_DELAY_MS - 1);
    expect(editor.view.dom.querySelector('kfm-mermaid')).toBe(first);
    await vi.advanceTimersByTimeAsync(1);
    const second = editor.view.dom.querySelector('kfm-mermaid')!;
    expect(second).not.toBe(first);
    expect(second.textContent).toBe('graph TD; A-->B;B-->C');
  });

  it('他の言語には図を付けず、lowlight で着色する', () => {
    const editor = editorOf('```ts\nconst a = 1;\n```\n');
    expect(editor.view.dom.querySelector('kfm-mermaid')).toBeNull();
    expect(editor.view.dom.querySelector('code.language-ts .hljs-keyword')?.textContent).toBe(
      'const',
    );
  });
});

describe('MediaImage', () => {
  it.each([
    ['clip.mp4', 'video'],
    ['voice.m4a', 'audio'],
    ['photo.png', 'image'],
  ])('Drive の URL（%s）は kfm-media の %s にする', (name, kind) => {
    const editor = editorOf(`![${name}](${FILE})\n`);
    const media = editor.view.dom.querySelector('kfm-media')!;
    expect(media.getAttribute('data-kind')).toBe(kind);
    const inner = media.querySelector(kind === 'image' ? 'img' : kind)!;
    expect(inner.getAttribute('src')).toBe(`/api${FILE}`);
    expect(media.querySelector('a[hidden]')?.getAttribute('href')).toBe(`/api${FILE}`);
  });

  it('他の URL は img のまま', () => {
    const editor = editorOf('![図](https://example.com/a.png)\n');
    expect(editor.view.dom.querySelector('kfm-media')).toBeNull();
    expect(editor.view.dom.querySelector('img[alt="図"]')?.getAttribute('src')).toBe(
      'https://example.com/a.png',
    );
  });
});

describe('PermalinkPreview', () => {
  it('パーマリンクだけの段落の後に kfm-permalink を置く', () => {
    const editor = editorOf(`${PERMALINK}\n`);
    const element = editor.view.dom.querySelector('kfm-permalink')!;
    expect(element.querySelector('a')?.getAttribute('href')).toBe(PERMALINK);
  });

  it('文中のリンクや文字の違うリンクには付けない', () => {
    expect(editorOf(`見て ${PERMALINK}\n`).view.dom.querySelector('kfm-permalink')).toBeNull();
    expect(editorOf(`[抜粋](${PERMALINK})\n`).view.dom.querySelector('kfm-permalink')).toBeNull();
    expect(editorOf('https://example.com/a\n').view.dom.querySelector('kfm-permalink')).toBeNull();
  });
});

describe('RawBlockView', () => {
  it('ソースの下に描画の HTML を入れ、ソースを変えると 500 ms 後に入れ直す', async () => {
    const renderMarkdown = vi.fn(
      async (markdown: string) => `<p data-src="${markdown.length}">描画</p>`,
    );
    const editor = editorOf('<details>\n<summary>要約</summary>\n</details>\n', { renderMarkdown });
    const view = editor.view.dom.querySelector('.doc-raw-block-view')!;
    expect(view.querySelector('.doc-raw-block-view__label')?.textContent).toBe('Markdown');
    await vi.advanceTimersByTimeAsync(0);
    expect(renderMarkdown).toHaveBeenCalledTimes(1);
    expect(view.querySelector('.doc-raw-block-view__preview p')?.textContent).toBe('描画');

    const end = editor.state.doc.content.size - 1;
    editor.commands.insertContentAt(end, '追記');
    await vi.advanceTimersByTimeAsync(RENDER_DELAY_MS);
    expect(renderMarkdown).toHaveBeenCalledTimes(2);
    expect(renderMarkdown.mock.calls[1]![0]).toContain('追記');
  });

  it('描画の関数が無ければ描画を出さない', () => {
    const editor = editorOf('<details>\n<summary>要約</summary>\n</details>\n');
    expect(editor.view.dom.querySelector('.doc-raw-block-view')).not.toBeNull();
    expect(editor.view.dom.querySelector('.doc-raw-block-view__preview')).toBeNull();
  });
});
