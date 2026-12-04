/**
 * `/` の挿入メニューの項目。`run` は入力した `/…` の範囲を消してからブロックを入れる。
 */
import type { Editor, Range } from '@tiptap/core';
import { ALERT_KINDS, type AlertKind } from './schema';

export type SlashContext = {
  /** ファイルを選ぶダイアログを開く（選んだ後のアップロードはエディタが行う） */
  attachFile: () => void;
};

export type SlashItem = {
  id: string;
  label: string;
  /** 絞り込みに使う語（小文字） */
  keywords: readonly string[];
  run: (editor: Editor, range: Range, context: SlashContext) => void;
};

const ALERT_LABELS: Record<AlertKind, string> = {
  note: 'メモ',
  tip: 'ヒント',
  important: '重要',
  warning: '警告',
  caution: '注意',
};

const chainAt = (editor: Editor, range: Range) => editor.chain().focus().deleteRange(range);

export function slashItems(): SlashItem[] {
  return [
    ...([1, 2, 3] as const).map((level) => ({
      id: `heading${level}`,
      label: `見出し ${level}`,
      keywords: [`h${level}`, 'heading', 'midashi'],
      run: (editor: Editor, range: Range) =>
        chainAt(editor, range).setNode('heading', { level }).run(),
    })),
    {
      id: 'bulletList',
      label: '箇条書き',
      keywords: ['bullet', 'list', 'ul'],
      run: (editor, range) => chainAt(editor, range).toggleBulletList().run(),
    },
    {
      id: 'orderedList',
      label: '番号つきリスト',
      keywords: ['ordered', 'number', 'list', 'ol'],
      run: (editor, range) => chainAt(editor, range).toggleOrderedList().run(),
    },
    {
      id: 'taskList',
      label: 'タスクリスト',
      keywords: ['task', 'todo', 'check'],
      run: (editor, range) => chainAt(editor, range).toggleTaskList().run(),
    },
    {
      id: 'blockquote',
      label: '引用',
      keywords: ['quote', 'blockquote', 'inyou'],
      run: (editor, range) => chainAt(editor, range).toggleBlockquote().run(),
    },
    {
      id: 'codeBlock',
      label: 'コードブロック',
      keywords: ['code', 'pre'],
      run: (editor, range) => chainAt(editor, range).setCodeBlock().run(),
    },
    {
      id: 'mermaid',
      label: '図（mermaid）',
      keywords: ['mermaid', 'diagram', 'zu'],
      run: (editor, range) => chainAt(editor, range).setCodeBlock({ language: 'mermaid' }).run(),
    },
    {
      id: 'table',
      label: '表',
      keywords: ['table', 'hyou'],
      run: (editor, range) =>
        chainAt(editor, range).insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run(),
    },
    ...ALERT_KINDS.map((kind) => ({
      id: `alert-${kind}`,
      label: `アラート: ${ALERT_LABELS[kind]}`,
      keywords: ['alert', 'callout', kind],
      run: (editor: Editor, range: Range) =>
        chainAt(editor, range).wrapIn('kfmAlert', { kind }).run(),
    })),
    {
      id: 'horizontalRule',
      label: '区切り線',
      keywords: ['hr', 'rule', 'divider'],
      run: (editor, range) => chainAt(editor, range).setHorizontalRule().run(),
    },
    {
      id: 'attachFile',
      label: 'ファイルを添付',
      keywords: ['file', 'image', 'upload', 'attach'],
      run: (editor, range, context) => {
        chainAt(editor, range).run();
        context.attachFile();
      },
    },
  ];
}

/** 名前か語に `query` を含む項目（大文字小文字を区別しない） */
export function filterSlashItems(items: readonly SlashItem[], query: string): SlashItem[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [...items];
  return items.filter(
    (item) =>
      item.label.toLowerCase().includes(needle) ||
      item.keywords.some((keyword) => keyword.includes(needle)),
  );
}
