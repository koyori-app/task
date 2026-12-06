import { describe, expect, it } from 'vitest';

import { KFM_MERMAID_STORY_INPUTS } from '@/lib/kfm-story-fixtures/inputs-mermaid';
import { KFM_STORY_INPUTS } from '@/lib/kfm-story-fixtures/inputs';
import { renderDescription } from '@/lib/markup-renderer';
import { docToMarkdown, documentSchema, markdownToDoc } from '../markdown';

const roundTrip = (markdown: string) => docToMarkdown(markdownToDoc(markdown));

/** タスクリストのチェックボックスの位置（原文の添字）は書き方で動くので比べない */
const html = async (markdown: string) =>
  (await renderDescription(markdown)).replace(/ data-kfm-task-offset="\d+"/g, '');

/** §2.2 の記法の表の各行 */
const SYNTAX: Record<string, string> = {
  paragraph: 'ただの段落\n続きの行\n',
  headings: '# 見出し1\n\n## 見出し2\n\n###### 見出し6\n',
  setextHeading: '見出し\n===\n\n下\n---\n',
  marks: '**太字** と __太字__ と *斜体* と _斜体_ と ~~取り消し~~ と `code` と ***両方***\n',
  nestedMarks: '**太字の中の *斜体* と `code`**\n',
  hardBreak: '一行目  \n二行目\\\n三行目\n',
  rule: '上\n\n***\n\n下\n',
  links: '[文字](https://example.com/a) と https://example.com/b と <https://example.com/c>\n',
  bulletTight: '* 一\n* 二\n  * 入れ子\n',
  bulletLoose: '- 一\n\n- 二\n',
  ordered: '3. 三\n4. 四\n',
  taskList: '- [ ] まだ\n- [x] 済み\n',
  quote: '> 引用\n> 続き\n\n> 別の引用\n',
  alerts:
    '> [!NOTE]\n> 注意\n\n> [!TIP]\n> 助言\n\n> [!IMPORTANT]\n> 重要\n\n> [!WARNING]\n> 警告\n\n> [!CAUTION]\n> 危険\n',
  alertWithList: '> [!NOTE]\n> - 項目\n',
  escapedAlert: '> \\[!NOTE]\n> 素の引用\n',
  code: '```ts\nconst a = 1;\n```\n\n```\nplain\n```\n',
  mermaid: '```mermaid\ngraph TD\n  A --> B\n```\n',
  table:
    '| 左 | 中 | 右 |\n|:--|:-:|--:|\n| a | b | c |\n| `x` | **y** | [z](https://z.example) |\n',
  image:
    '![図](/v1/drive/files/00000000-0000-4000-8000-000000000000/content) と ![外](https://example.com/a.png)\n',
  permalink:
    'https://github.com/koyori-app/task/blob/0123456789abcdef0123456789abcdef01234567/README.md#L1-L3\n',
  taskRef: 'TASK-58 を見る。snake_case も。\n',
  mention: '<@01234567-89ab-cdef-0123-456789abcdef> へ\n',
  inlineHtml: 'a<b>c</b> と Vec<String>\n',
  blockHtml: '<div>\n生の HTML\n</div>\n\n後ろ\n',
  footnote: '本文[^1]\n\n[^1]: 脚注\n',
  reference: '[参照][r]\n\n[r]: https://example.com\n',
  empty: '',
};

describe('markdownToDoc / docToMarkdown', () => {
  const inputs = { ...KFM_STORY_INPUTS, ...KFM_MERMAID_STORY_INPUTS, ...SYNTAX };

  it.each(Object.entries(inputs))('%s: 往復しても描画が同じ', async (_name, markdown) => {
    expect(await html(roundTrip(markdown))).toBe(await html(markdown));
  });

  it.each(Object.entries(inputs))('%s: 2 回目以降は同じ出力になる', (_name, markdown) => {
    const once = roundTrip(markdown);
    expect(roundTrip(once)).toBe(once);
  });

  it.each(Object.entries(inputs))('%s: スキーマの検査を通る', (_name, markdown) => {
    expect(() => documentSchema().nodeFromJSON(markdownToDoc(markdown)).check()).not.toThrow();
  });

  it('書き方を正規化する', () => {
    expect(roundTrip('* a\n* b\n')).toBe('- a\n- b\n');
    expect(roundTrip('__太字__\n')).toBe('**太字**\n');
    expect(roundTrip('見出し\n===\n')).toBe('# 見出し\n');
    expect(roundTrip('https://example.com\n')).toBe('<https://example.com>\n');
    expect(roundTrip('a  \nb\n')).toBe('a\\\nb\n');
    expect(roundTrip('a <b> c\n')).toBe('a \\<b> c\n');
    expect(roundTrip('| a | b |\n|---|---|\n| long cell | c |\n')).toBe(
      '| a         | b |\n| --------- | - |\n| long cell | c |\n',
    );
  });

  it('アラートの印・snake_case・メンション・タスクの参照はそのまま出る', () => {
    expect(roundTrip('> [!NOTE]\n> 注意\n')).toBe('> [!NOTE]\n>\n> 注意\n');
    const text = 'snake_case と <@01234567-89ab-cdef-0123-456789abcdef> と TASK-58\n';
    expect(roundTrip(text)).toBe(text);
  });

  it('メンションの印はメンションのノードになり、コードの中は字のまま', () => {
    const id = '01234567-89ab-cdef-0123-456789abcdef';
    const doc = markdownToDoc(`**<@${id.toUpperCase()}>** さん \`<@${id}>\`\n`);
    const [mention, , code] = doc.content![0]!.content!;
    expect(mention).toEqual({ type: 'mention', attrs: { id }, marks: [{ type: 'bold' }] });
    expect(code).toMatchObject({ type: 'text', marks: [{ type: 'code' }] });
    expect(docToMarkdown(doc)).toBe(`**<@${id}>** さん \`<@${id}>\`\n`);
    // 形の崩れた ID のノードは書き出さない
    expect(
      docToMarkdown({
        type: 'doc',
        content: [{ type: 'paragraph', content: [{ type: 'mention', attrs: { id: 'x>' } }] }],
      }),
    ).toBe('');
  });

  it('空の段落は落ちる', () => {
    const doc = {
      type: 'doc',
      content: [
        { type: 'paragraph' },
        { type: 'paragraph', content: [{ type: 'text', text: 'a' }] },
        { type: 'paragraph' },
      ],
    };
    expect(docToMarkdown(doc)).toBe('a\n');
  });

  it('段落と見出しの末尾の改行は落ちる（`\\` の字にならない）', () => {
    const doc = {
      type: 'doc',
      content: [
        {
          type: 'heading',
          attrs: { level: 2 },
          content: [{ type: 'text', text: 'h' }, { type: 'hardBreak' }],
        },
        {
          type: 'paragraph',
          content: [
            { type: 'text', text: 'foo' },
            { type: 'hardBreak' },
            { type: 'text', text: 'bar', marks: [{ type: 'bold' }] },
            { type: 'hardBreak', marks: [{ type: 'bold' }] },
          ],
        },
        { type: 'paragraph', content: [{ type: 'text', text: 'next' }] },
      ],
    };
    const markdown = docToMarkdown(doc);
    expect(markdown).toBe('## h\n\nfoo\\\n**bar**\n\nnext\n');
    expect(docToMarkdown(markdownToDoc(markdown))).toBe(markdown);
  });

  it('表のセルの中の改行は空白になる', () => {
    const doc = markdownToDoc('| a |\n|---|\n| b |\n');
    const cell = doc.content![0]!.content![1]!.content![0]!.content![0]!;
    cell.content = [
      { type: 'text', text: 'x' },
      { type: 'hardBreak' },
      { type: 'text', text: 'y' },
    ];
    expect(docToMarkdown(doc)).toBe('| a   |\n| --- |\n| x y |\n');
  });

  it.each([
    ['脚注', '本文\n\n[^1]: 脚注の定義\n', '[^1]: 脚注の定義'],
    [
      'ブロックの HTML',
      '<details>\n<summary>s</summary>\n</details>\n',
      '<details>\n<summary>s</summary>\n</details>',
    ],
    ['参照形式のリンク', '[文字][ref]\n\n[ref]: https://example.com\n', '[文字][ref]'],
    ['code の meta', '```ts title=a.ts\nx\n```\n', '```ts title=a.ts\nx\n```'],
    [
      'title の他に語がある code の meta',
      '```ts title="a.ts" {1}\nx\n```\n',
      '```ts title="a.ts" {1}\nx\n```',
    ],
    ['一部だけタスクのリスト', '- [ ] a\n- b\n', '- [ ] a\n- b'],
  ])('%s は rawBlock になり、元の文字列のまま出る', (_name, markdown, raw) => {
    const doc = markdownToDoc(markdown);
    const blocks = doc.content!.filter((node) => node.type === 'rawBlock');
    expect(blocks.map((node) => node.content?.[0]?.text)).toContain(raw);
    expect(roundTrip(markdown)).toContain(raw);
  });

  it('コードブロックのファイル名（title="…"）を属性で持ち、同じ形で書き戻す', () => {
    const markdown = '```ts title="src/a.ts"\nconst a = 1;\n```\n';
    const doc = markdownToDoc(markdown);
    expect(doc.content![0]).toMatchObject({
      type: 'codeBlock',
      attrs: { language: 'ts', title: 'src/a.ts' },
    });
    expect(roundTrip(markdown)).toBe(markdown);
  });

  it('言語の無いファイル名つきコードブロックは text にし、書けない文字は落とす', () => {
    const doc = markdownToDoc('```\nx\n```\n');
    doc.content![0]!.attrs = { language: null, title: ' a"b\n.txt ' };
    const markdown = docToMarkdown(doc);
    expect(markdown).toBe('```text title="ab.txt"\nx\n```\n');
    expect(markdownToDoc(markdown).content![0]!.attrs).toMatchObject({
      language: 'text',
      title: 'ab.txt',
    });
  });

  describe('埋め込み', () => {
    const URL = 'https://youtu.be/dQw4w9WgXcQ';

    it.each([URL, `<${URL}>`])(
      '埋め込める URL だけの段落（%s）は embed にし、<URL> で書く',
      (md) => {
        const doc = markdownToDoc(`${md}\n`);
        expect(doc.content).toEqual([{ type: 'embed', attrs: { url: URL } }]);
        expect(docToMarkdown(doc)).toBe(`<${URL}>\n`);
      },
    );

    it('[URL](URL) はリンクのまま、書き戻しても [URL](URL) のまま（<URL> にすると埋め込みになる）', () => {
      const markdown = `[${URL}](${URL})\n`;
      expect(markdownToDoc(markdown).content![0]!.type).toBe('paragraph');
      expect(roundTrip(markdown)).toBe(markdown);
      // エディタでリンクにした段落も同じ形で書く
      const doc = {
        type: 'doc',
        content: [
          {
            type: 'paragraph',
            content: [{ type: 'text', text: URL, marks: [{ type: 'link', attrs: { href: URL } }] }],
          },
        ],
      };
      expect(docToMarkdown(doc)).toBe(markdown);
    });

    it('埋め込めない URL・文中の URL・リストの項目の先頭は今までどおり', () => {
      expect(roundTrip('<https://example.com>\n')).toBe('<https://example.com>\n');
      expect(markdownToDoc(`見て ${URL}\n`).content![0]!.type).toBe('paragraph');
      const list = markdownToDoc(`- ${URL}\n`);
      expect(list.content![0]!.content![0]!.content![0]!.type).toBe('paragraph');
    });

    it('描画と同じ判定にする', async () => {
      for (const md of [URL, `<${URL}>`, `[${URL}](${URL})`, `- ${URL}`, `> ${URL}`]) {
        const embedded = (await html(`${md}\n`)).includes('<kfm-embed>');
        expect(JSON.stringify(markdownToDoc(`${md}\n`)).includes('"embed"'), md).toBe(embedded);
      }
    });
  });

  it('空の本文は空の段落 1 つ', () => {
    expect(markdownToDoc('')).toEqual({ type: 'doc', content: [{ type: 'paragraph' }] });
    expect(docToMarkdown(markdownToDoc(''))).toBe('');
  });
});
