import type { Editor } from '@tiptap/core';
import { TextSelection } from '@tiptap/pm/state';
import { flushPromises } from '@vue/test-utils';
import { describe, expect, it } from 'vitest';

import { IMAGE, inlines, pair, press } from './collab-harness';

const select = (editor: Editor, anchor: number, head: number) =>
  editor.view.dispatch(
    editor.state.tr.setSelection(TextSelection.create(editor.state.doc, anchor, head)),
  );

/** 上の人が from〜to を選んでいる間に下の人が at へ char を入れ、上の人が z で置き換える */
async function replaceAfterRemoteInsert(
  markdown: string,
  [from, to]: [number, number],
  at: number,
  char: string,
  reverse: boolean,
) {
  const p = await pair(`${markdown}\n`, 'none');
  select(p.upper(), reverse ? to : from, reverse ? from : to);
  p.lower().commands.insertContentAt(at, char);
  p.relay();
  await flushPromises();
  p.upper().commands.insertContent('z');
  p.relay();
  await flushPromises();
  return [inlines(p.upper())[0], inlines(p.lower())[0]];
}

describe('DocumentEditor: 範囲選択の端に他の人が入れた字', () => {
  describe.each([false, true])('選択の向きが逆 = %s', (reverse) => {
    it.each([
      ['あいう', [2, 3], 2, 'x', 'あxzう'],
      [`あい${IMAGE}う`, [4, 5], 4, 'x', 'あい画xz'],
      [`あい${IMAGE}${IMAGE}う`, [2, 4], 4, 'x', 'あzx画う'],
      [`あい${IMAGE}${IMAGE}う`, [4, 6], 4, 'う', 'あい画うz'],
    ] as const)(
      '%s の %j を選び、相手が %i へ %s を入れても消えない',
      async (markdown, range, at, char, want) => {
        const got = await replaceAfterRemoteInsert(markdown, [...range], at, char, reverse);
        expect(got).toEqual([want, want]);
      },
    );

    it.each([
      ['左端より左', 1, 'xあzえお'],
      ['右端より右', 5, 'あzえxお'],
      ['内側', 3, 'あzえお'],
    ] as const)('相手が選択の%sに入れた字は、今までどおりに扱う', async (_name, at, want) => {
      const got = await replaceAfterRemoteInsert('あいうえお', [2, 4], at, 'x', reverse);
      expect(got).toEqual([want, want]);
    });

    it('端が段落の先頭と末尾にある選択でも、端へ入った相手の字は残る', async () => {
      expect(await replaceAfterRemoteInsert('あいう', [1, 4], 1, 'x', reverse)).toEqual([
        'xz',
        'xz',
      ]);
      expect(await replaceAfterRemoteInsert('あいう', [1, 4], 4, 'x', reverse)).toEqual([
        'zx',
        'zx',
      ]);
    });

    it.each([
      ['前の段落の末尾', 3, [3, 6]],
      ['後ろの段落の先頭', 5, [3, 5]],
    ] as const)('隣の葉が無い端（%s）は、今までどおりに置き直す', async (_name, at, want) => {
      // 選択は前の段落の末尾から後ろの段落の先頭まで。左端に右隣の葉が無く、右端に左隣の葉が無い
      const p = await pair('あい\n\nうえ\n', 'none');
      select(p.upper(), reverse ? 5 : 3, reverse ? 3 : 5);
      p.lower().commands.insertContentAt(at, 'x');
      p.relay();
      await flushPromises();
      const { from, to } = p.upper().state.selection;
      expect([from, to]).toEqual(want);
    });

    it('選択している段落を相手が分けても、置き換えは選んでいた字だけを消す', async () => {
      const p = await pair('あいうえお\n', 'none');
      select(p.upper(), reverse ? 5 : 3, reverse ? 3 : 5);
      // 下の人が「い」の後ろで分ける。選んでいる「うえ」は新しい段落へ写される
      p.lower().commands.setTextSelection(3);
      press(p.lower(), 'Enter');
      p.relay();
      await flushPromises();
      expect(inlines(p.upper())).toEqual(['あい', 'うえお']);
      p.upper().commands.insertContent('z');
      p.relay();
      await flushPromises();
      expect(inlines(p.upper())).toEqual(['あい', 'zお']);
      expect(inlines(p.lower())).toEqual(['あい', 'zお']);
    });
  });

  it.each([
    ['字の後ろ', 'あいう', 3],
    ['段落の先頭', 'あいう', 1],
    ['画像の後ろ', `あ${IMAGE}う`, 3],
  ] as const)(
    'カーソルだけのとき、%sの同じ位置へ相手が入れた字の左に留まる',
    async (_name, markdown, at) => {
      const p = await pair(`${markdown}\n`, 'none');
      p.upper().commands.setTextSelection(at);
      p.lower().commands.insertContentAt(at, 'x');
      p.relay();
      await flushPromises();
      expect(p.upper().state.selection.empty).toBe(true);
      expect(p.upper().state.selection.from).toBe(at);
    },
  );
});
