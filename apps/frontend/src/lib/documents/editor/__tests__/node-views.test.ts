import { Editor } from '@tiptap/core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { docToMarkdown, markdownToDoc } from '../markdown';
import { createMentionSource } from '../mention';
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

  it('図を隠すボタンは見た目だけを切り替え、隠している間は描かず、出すと今のソースで描く', async () => {
    const editor = editorOf('```mermaid\ngraph TD; A-->B\n```\n');
    const diagram = editor.view.dom.querySelector<HTMLElement>('.doc-code-block__diagram')!;
    const hide = editor.view.dom.querySelector<HTMLButtonElement>('[aria-label="図を隠す"]')!;
    const first = diagram.querySelector('kfm-mermaid')!;

    hide.click();
    expect(diagram.hidden).toBe(true);
    expect(hide.getAttribute('aria-pressed')).toBe('true');
    expect(docToMarkdown(editor.getJSON())).toBe('```mermaid\ngraph TD; A-->B\n```\n');

    editor.commands.insertContentAt(editor.state.doc.content.size - 1, ';B-->C');
    await vi.advanceTimersByTimeAsync(RENDER_DELAY_MS);
    expect(diagram.querySelector('kfm-mermaid')).toBe(first);

    hide.click();
    expect(diagram.hidden).toBe(false);
    expect(diagram.querySelector('kfm-mermaid')?.textContent).toBe('graph TD; A-->B;B-->C');
  });

  it('mermaid でなければ図を隠すボタンは出さない', () => {
    const editor = editorOf('```js\nx\n```\n');
    expect(editor.view.dom.querySelector('[aria-label="図を隠す"]')).toBeNull();
  });

  it('他の言語には図を付けず、lowlight で着色する', () => {
    const editor = editorOf('```ts\nconst a = 1;\n```\n');
    expect(editor.view.dom.querySelector('kfm-mermaid')).toBeNull();
    expect(editor.view.dom.querySelector('code.language-ts .hljs-keyword')?.textContent).toBe(
      'const',
    );
  });
});

describe('コードブロックの帯', () => {
  const header = (editor: Editor) => ({
    select: editor.view.dom.querySelector<HTMLSelectElement>('.doc-code-block__language')!,
    title: editor.view.dom.querySelector<HTMLInputElement>('.doc-code-block__title')!,
  });

  it('言語を選び直すと言語が変わり、着色も変わる', () => {
    const editor = editorOf('```ts title="a.ts"\nconst a = 1;\n```\n');
    const { select, title } = header(editor);
    expect(select.value).toBe('ts');
    expect(title.value).toBe('a.ts');

    select.value = 'python';
    select.dispatchEvent(new Event('change'));
    expect(docToMarkdown(editor.getJSON())).toBe('```python title="a.ts"\nconst a = 1;\n```\n');
    expect(editor.view.dom.querySelector('code.language-python')).not.toBeNull();

    // 「text」は言語なし（ファイル名があるので書き出しは text）
    header(editor).select.value = '';
    header(editor).select.dispatchEvent(new Event('change'));
    expect(editor.state.doc.firstChild!.attrs.language).toBeNull();
  });

  it('ファイル名を打つと属性に入り、空にすると消える', () => {
    const editor = editorOf('```js\nx\n```\n');
    const { title } = header(editor);
    title.value = 'src/main.js';
    title.dispatchEvent(new Event('input'));
    expect(docToMarkdown(editor.getJSON())).toBe('```js title="src/main.js"\nx\n```\n');
    title.value = '  ';
    title.dispatchEvent(new Event('input'));
    expect(docToMarkdown(editor.getJSON())).toBe('```js\nx\n```\n');
  });

  it('他の人がファイル名を変えたら、帯の入力欄に映す', () => {
    const editor = editorOf('```js\nx\n```\n');
    editor.commands.command(({ tr }) => {
      tr.setNodeMarkup(0, undefined, { language: 'js', title: 'b.js' });
      return true;
    });
    expect(header(editor).title.value).toBe('b.js');
  });

  it('行番号を左の欄に出し、行を足すと増やす', () => {
    const editor = editorOf('```js\na\nb\n```\n');
    const gutter = () => editor.view.dom.querySelector('.doc-code-block__gutter')!;
    expect(gutter().textContent).toBe('1\n2');
    expect(gutter().getAttribute('aria-hidden')).toBe('true');
    editor.commands.insertContentAt(editor.state.doc.content.size - 1, '\nc');
    expect(gutter().textContent).toBe('1\n2\n3');
  });

  it('折り返しのボタンは見た目だけを切り替え、文書は変えない', () => {
    const editor = editorOf('```js\nx\n```\n');
    const block = editor.view.dom.querySelector('.doc-code-block')!;
    const wrap = editor.view.dom.querySelector<HTMLButtonElement>('[aria-label="折り返す"]')!;
    wrap.click();
    expect(block.classList.contains('is-wrapped')).toBe(true);
    expect(wrap.getAttribute('aria-pressed')).toBe('true');
    expect(docToMarkdown(editor.getJSON())).toBe('```js\nx\n```\n');
    wrap.click();
    expect(block.classList.contains('is-wrapped')).toBe(false);
  });

  it('コピーのボタンはコードの本文をクリップボードへ入れる', async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.defineProperty(navigator, 'clipboard', { value: { writeText }, configurable: true });
    const editor = editorOf('```js\nconst a = 1;\n```\n');
    editor.view.dom.querySelector<HTMLButtonElement>('[aria-label="コピー"]')!.click();
    expect(writeText).toHaveBeenCalledWith('const a = 1;');
  });

  it('カーソルがブロックにある間だけ is-active を付ける', () => {
    const editor = editorOf('前\n\n```js\nx\n```\n');
    const block = editor.view.dom.querySelector('.doc-code-block')!;
    editor.commands.setTextSelection(1);
    expect(block.classList.contains('is-active')).toBe(false);
    // 段落「前」（0〜3）の後のコードブロックの中
    editor.commands.setTextSelection(4);
    expect(block.classList.contains('is-active')).toBe(true);
  });

  it('編集できないときは帯を触れない', () => {
    const editor = new Editor({
      element: document.createElement('div'),
      extensions: editorExtensions({}),
      content: markdownToDoc('```js\nx\n```\n'),
      editable: false,
    });
    editors.push(editor);
    expect(header(editor).select.disabled).toBe(true);
    expect(header(editor).title.disabled).toBe(true);
  });
});

describe('メンションの札', () => {
  const ID = '01234567-89ab-cdef-0123-456789abcdef';

  it('名前の表が届いたら札を描き直し、文字としては `@名` で出す', () => {
    const mentions = createMentionSource();
    const editor = editorOf(`<@${ID}> さん\n`, { mentions });
    const chip = () => editor.view.dom.querySelector<HTMLElement>('[data-mention]')!;
    expect(chip().textContent).toBe('@（不明な利用者）');

    mentions.set({ [ID]: { status: 'member', name: 'yupix' } }, ID);
    expect(chip().textContent).toBe('@yupix');
    expect(chip().dataset.id).toBe(ID);
    expect(editor.getText()).toBe('@yupix さん');
    // 印は名前ではなく ID のまま残る
    expect(docToMarkdown(editor.getJSON())).toBe(`<@${ID}> さん\n`);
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

  it('文書の最後のソースのブロックの末尾で ↓ を押すと、後ろに段落を作って移る', () => {
    const editor = editorOf('<details>\n<summary>要約</summary>\n</details>\n');
    const press = () =>
      editor.view.dom.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'ArrowDown', bubbles: true, cancelable: true }),
      );
    // 末尾でなければ文書を変えない
    editor.commands.setTextSelection(2);
    press();
    expect(editor.state.doc.childCount).toBe(1);

    editor.commands.setTextSelection(editor.state.doc.content.size - 1);
    press();
    expect(editor.state.doc.childCount).toBe(2);
    expect(editor.state.doc.lastChild!.type.name).toBe('paragraph');
    expect(editor.state.selection.$from.parent.type.name).toBe('paragraph');
  });

  it('描画の関数が無ければ描画を出さない', () => {
    const editor = editorOf('<details>\n<summary>要約</summary>\n</details>\n');
    expect(editor.view.dom.querySelector('.doc-raw-block-view')).not.toBeNull();
    expect(editor.view.dom.querySelector('.doc-raw-block-view__preview')).toBeNull();
  });
});

describe('文書を変えない操作', () => {
  it('末尾が段落でない文書は、カーソルを置いても段落が増えない', () => {
    const editor = editorOf('# 題\n');
    editor.commands.setTextSelection(1);
    expect(editor.state.doc.childCount).toBe(1);
  });
});

describe('埋め込み', () => {
  function embedLink(url: string) {
    const editor = new Editor({
      element: document.createElement('div'),
      extensions: editorExtensions({}),
      content: { type: 'doc', content: [{ type: 'embed', attrs: { url } }] },
    });
    editors.push(editor);
    return editor.view.dom.querySelector<HTMLAnchorElement>('.doc-embed a')!;
  }

  it('埋め込める URL はリンクにする', () => {
    const url = 'https://www.youtube.com/watch?v=CAf2WEKzrfI';
    expect(embedLink(url).getAttribute('href')).toBe(url);
  });

  it('埋め込みとして通らない URL はリンクにせず文字で出す', () => {
    const link = embedLink('javascript:alert(1)');
    expect(link.hasAttribute('href')).toBe(false);
    expect(link.textContent).toBe('javascript:alert(1)');
  });
});
