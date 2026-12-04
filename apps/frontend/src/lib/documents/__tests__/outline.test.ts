import { describe, expect, it } from 'vitest';

import { documentSchema, markdownToDoc } from '../editor/markdown';
import { outlineFromDoc, outlineFromElement } from '../outline';

const doc = (markdown: string) => documentSchema().nodeFromJSON(markdownToDoc(markdown));

describe('outlineFromDoc', () => {
  it('見出しの階層と文字を順に返す（引用の中の見出しも拾う）', () => {
    const items = outlineFromDoc(
      doc('# 概要\n\n本文\n\n## 詳細 **太字**\n\n> ### 引用の見出し\n\n###### 6\n'),
    );
    expect(items.map(({ level, text }) => ({ level, text }))).toEqual([
      { level: 1, text: '概要' },
      { level: 2, text: '詳細 太字' },
      { level: 3, text: '引用の見出し' },
      { level: 6, text: '6' },
    ]);
    const node = doc('# 概要\n\n本文\n\n## 詳細\n');
    const [first, second] = outlineFromDoc(node);
    expect(node.nodeAt(first!.pos)?.textContent).toBe('概要');
    expect(node.nodeAt(second!.pos)?.textContent).toBe('詳細');
  });

  it('見出しが無ければ空', () => {
    expect(outlineFromDoc(doc('本文だけ\n\n- 箇条\n'))).toEqual([]);
  });
});

describe('outlineFromElement', () => {
  it('描画した h1〜h6 から作り、空の見出しは飛ばす', () => {
    const root = document.createElement('div');
    root.innerHTML = '<h1>題</h1><p>本文</p><h3> 小見出し </h3><h2></h2><h6>末</h6>';
    expect(outlineFromElement(root)).toEqual([
      { level: 1, text: '題', pos: 0 },
      { level: 3, text: '小見出し', pos: 1 },
      { level: 6, text: '末', pos: 3 },
    ]);
  });

  it('見出しが無ければ空', () => {
    const root = document.createElement('div');
    root.innerHTML = '<p>本文</p>';
    expect(outlineFromElement(root)).toEqual([]);
  });
});
