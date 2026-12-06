/**
 * `/` の挿入メニューの項目。`run` は入力した `/…` の範囲を消してからブロックを入れる。
 */
import type { Editor, Range } from '@tiptap/core';
import {
  CircleAlert,
  Heading1,
  Heading2,
  Heading3,
  Info,
  Lightbulb,
  List,
  ListTodo,
  ListOrdered,
  Megaphone,
  Minus,
  Paperclip,
  SquareCode,
  Table,
  TextQuote,
  TriangleAlert,
  Workflow,
  type LucideIcon,
} from '@lucide/vue';
import { ALERT_KINDS, type AlertKind } from './schema';

type SlashContext = {
  /** ファイルを選ぶダイアログを開く（選んだ後のアップロードはエディタが行う） */
  attachFile: () => void;
};

export type SlashItem = {
  id: string;
  label: string;
  icon: LucideIcon;
  /** 絞り込みに使う語（小文字） */
  keywords: readonly string[];
  run: (editor: Editor, range: Range, context: SlashContext) => void;
};

const ALERT_LABELS: Record<AlertKind, { label: string; icon: LucideIcon }> = {
  note: { label: 'メモ', icon: Info },
  tip: { label: 'ヒント', icon: Lightbulb },
  important: { label: '重要', icon: Megaphone },
  warning: { label: '警告', icon: TriangleAlert },
  caution: { label: '注意', icon: CircleAlert },
};
const HEADING_ICONS = { 1: Heading1, 2: Heading2, 3: Heading3 } as const;

const chainAt = (editor: Editor, range: Range) => editor.chain().focus().deleteRange(range);

export function slashItems(): SlashItem[] {
  return [
    ...([1, 2, 3] as const).map((level) => ({
      id: `heading${level}`,
      label: `見出し ${level}`,
      icon: HEADING_ICONS[level],
      keywords: [`h${level}`, 'heading', 'midashi'],
      run: (editor: Editor, range: Range) =>
        chainAt(editor, range).setNode('heading', { level }).run(),
    })),
    {
      id: 'bulletList',
      label: '箇条書き',
      icon: List,
      keywords: ['bullet', 'list', 'ul'],
      run: (editor, range) => chainAt(editor, range).toggleBulletList().run(),
    },
    {
      id: 'orderedList',
      label: '番号つきリスト',
      icon: ListOrdered,
      keywords: ['ordered', 'number', 'list', 'ol'],
      run: (editor, range) => chainAt(editor, range).toggleOrderedList().run(),
    },
    {
      id: 'taskList',
      label: 'タスクリスト',
      icon: ListTodo,
      keywords: ['task', 'todo', 'check'],
      run: (editor, range) => chainAt(editor, range).toggleTaskList().run(),
    },
    {
      id: 'blockquote',
      label: '引用',
      icon: TextQuote,
      keywords: ['quote', 'blockquote', 'inyou'],
      run: (editor, range) => chainAt(editor, range).toggleBlockquote().run(),
    },
    {
      id: 'codeBlock',
      label: 'コードブロック',
      icon: SquareCode,
      keywords: ['code', 'pre'],
      run: (editor, range) => chainAt(editor, range).setCodeBlock().run(),
    },
    {
      id: 'mermaid',
      label: '図（mermaid）',
      icon: Workflow,
      keywords: ['mermaid', 'diagram', 'zu'],
      run: (editor, range) => chainAt(editor, range).setCodeBlock({ language: 'mermaid' }).run(),
    },
    {
      id: 'table',
      label: '表',
      icon: Table,
      keywords: ['table', 'hyou'],
      run: (editor, range) =>
        chainAt(editor, range).insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run(),
    },
    ...ALERT_KINDS.map((kind) => ({
      id: `alert-${kind}`,
      label: `アラート: ${ALERT_LABELS[kind].label}`,
      icon: ALERT_LABELS[kind].icon,
      keywords: ['alert', 'callout', kind],
      run: (editor: Editor, range: Range) =>
        chainAt(editor, range).wrapIn('kfmAlert', { kind }).run(),
    })),
    {
      id: 'horizontalRule',
      label: '区切り線',
      icon: Minus,
      keywords: ['hr', 'rule', 'divider'],
      run: (editor, range) => chainAt(editor, range).setHorizontalRule().run(),
    },
    {
      id: 'attachFile',
      label: 'ファイルを添付',
      icon: Paperclip,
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
