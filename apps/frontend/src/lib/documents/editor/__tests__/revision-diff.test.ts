import { Editor } from '@tiptap/core';
import { afterEach, describe, expect, it } from 'vitest';

import { documentSchema, markdownToDoc } from '../markdown';
import { editorExtensions } from '../node-views';
import { diffDocs, RevisionDiff } from '../revision-diff';

const doc = (markdown: string) => documentSchema().nodeFromJSON(markdownToDoc(markdown));

/** 足した字と消した字を、文字として見やすい形にする */
function summary(prevMarkdown: string, nextMarkdown: string) {
  const prev = doc(prevMarkdown);
  const next = doc(nextMarkdown);
  const diff = diffDocs(prev, next);
  return {
    added: diff.added.map(({ from, to }) => next.textBetween(from, to, '|')),
    removed: diff.removed.map(({ slice }) => slice.content.textBetween(0, slice.content.size, '|')),
  };
}

const editors: Editor[] = [];
afterEach(() => {
  for (const editor of editors.splice(0)) editor.destroy();
});

describe('diffDocs', () => {
  it('同じ文書なら差分は無い', () => {
    expect(summary('# 題\n\n本文\n', '# 題\n\n本文\n')).toEqual({ added: [], removed: [] });
  });

  it('段落の中の字の単位で足した・消したを出す', () => {
    expect(summary('今日は晴れです\n', '今日は雨です\n')).toEqual({
      added: ['雨'],
      removed: ['晴れ'],
    });
    expect(summary('abc def\n', 'abc xyz def\n')).toEqual({ added: ['xyz '], removed: [] });
  });

  it('先頭・末尾・連続したブロックの追加と削除', () => {
    expect(summary('二\n\n三\n', '一\n\n二\n\n三\n').added.join('')).toContain('一');
    expect(summary('一\n\n二\n', '一\n\n二\n\n三\n').added.join('')).toContain('三');
    const removed = summary('一\n\n二\n\n三\n\n四\n', '一\n\n四\n').removed.join('');
    expect(removed).toContain('二');
    expect(removed).toContain('三');
  });

  it('全部入れ替えると、古い字は全部消え、新しい字は全部足される', () => {
    const { added, removed } = summary('あいう\n', 'かきく\n');
    expect(added.join('')).toBe('かきく');
    expect(removed.join('')).toBe('あいう');
  });
});

describe('RevisionDiff', () => {
  function view(prevMarkdown: string | null, nextMarkdown: string) {
    const editor = new Editor({
      element: document.createElement('div'),
      editable: false,
      extensions: [
        ...editorExtensions(),
        RevisionDiff.configure({ previous: prevMarkdown === null ? null : doc(prevMarkdown) }),
      ],
      content: markdownToDoc(nextMarkdown),
    });
    editors.push(editor);
    return editor.view.dom;
  }

  it('足した字に doc-diff-added、消した字に doc-diff-removed を付ける', () => {
    const dom = view('今日は晴れです\n\n消す段落\n', '今日は雨です\n');
    expect([...dom.querySelectorAll('.doc-diff-added')].map((e) => e.textContent).join('')).toBe(
      '雨',
    );
    const removed = [...dom.querySelectorAll('.doc-diff-removed')]
      .map((e) => e.textContent)
      .join('');
    expect(removed).toContain('晴れ');
    expect(removed).toContain('消す段落');
  });

  it('足した区切り線のように字の無いブロックにも付ける', () => {
    const dom = view('上\n', '上\n\n***\n');
    expect(dom.querySelector('hr.doc-diff-added, .doc-diff-added hr')).not.toBeNull();
  });

  it('前の版が無ければ何も付けない', () => {
    const dom = view(null, '本文\n');
    expect(dom.querySelector('.doc-diff-added, .doc-diff-removed')).toBeNull();
  });
});
