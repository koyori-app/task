/**
 * ドキュメントのエディタのノード定義（スキーマだけ）。
 *
 * 変換（markdown.ts）・エディタ・履歴の表示・試験が同じものを使う。NodeView と装飾は
 * node-views.ts が `editorExtensions()` で差し替える（スキーマは変えない）。
 *
 * ノードを足す・属性を変えるときは `SCHEMA_VERSION` を上げる。y-tiptap は知らないノードを
 * Y の文書から消すので、サーバーは版の低いクライアントの更新を 409 で断る。
 */
import { type AnyExtension, type Extensions, Extension, Node, mergeAttributes } from '@tiptap/core';
import { Image } from '@tiptap/extension-image';
import {
  BulletList,
  ListItem,
  ListKeymap,
  OrderedList,
  TaskItem,
  TaskList,
} from '@tiptap/extension-list';
import { TableCell, TableHeader, TableKit } from '@tiptap/extension-table';
import { StarterKit } from '@tiptap/starter-kit';

export const SCHEMA_VERSION = 4;

export const ALERT_KINDS = ['note', 'tip', 'important', 'warning', 'caution'] as const;
export type AlertKind = (typeof ALERT_KINDS)[number];

const ALERT_TITLES: Record<AlertKind, string> = {
  note: 'Note',
  tip: 'Tip',
  important: 'Important',
  warning: 'Warning',
  caution: 'Caution',
};

/** 描画にだけ使う属性（DOM には出さない） */
const spreadAttribute = {
  spread: { default: false, rendered: false },
};

/** コードブロックのファイル名（```ts title="src/a.ts"）。帯に出すだけで DOM の属性には出さない */
const CodeBlockTitle = Extension.create({
  name: 'codeBlockTitle',
  addGlobalAttributes: () => [
    { types: ['codeBlock'], attributes: { title: { default: null, rendered: false } } },
  ],
});

/**
 * 埋め込み（YouTube・X など。URL だけの段落）。Markdown では `<URL>` だけの段落になる。
 * 中身は URL だけで、iframe は描画（kfm-embed）が組む
 */
export const Embed = Node.create({
  name: 'embed',
  group: 'block',
  atom: true,
  draggable: true,
  selectable: true,

  addAttributes() {
    return {
      url: {
        default: '',
        parseHTML: (element) => element.getAttribute('data-url') ?? '',
        renderHTML: (attributes) => ({ 'data-url': attributes.url }),
      },
    };
  },

  parseHTML() {
    return [{ tag: 'div[data-embed]' }];
  },

  renderHTML({ HTMLAttributes, node }) {
    return ['div', mergeAttributes(HTMLAttributes, { 'data-embed': '' }), String(node.attrs.url)];
  },
});

/**
 * メンション（`<@利用者ID>`）。属性は利用者 ID だけで、名前は持たない（表示は node-views.ts が
 * その時点の名前で出す）。Markdown では KFM と同じ `<@ID>` の印になる
 */
export const Mention = Node.create({
  name: 'mention',
  group: 'inline',
  inline: true,
  atom: true,
  selectable: true,

  addAttributes() {
    return {
      id: {
        default: '',
        parseHTML: (element) => element.getAttribute('data-id') ?? '',
        renderHTML: (attributes) => ({ 'data-id': attributes.id }),
      },
    };
  },

  parseHTML() {
    return [{ tag: 'span[data-mention]' }];
  },

  renderHTML({ HTMLAttributes, node }) {
    return [
      'span',
      mergeAttributes(HTMLAttributes, { 'data-mention': '' }),
      `<@${String(node.attrs.id)}>`,
    ];
  },
});

/** GitHub のアラート（`> [!NOTE]`）。見た目は KFM と同じ class */
const KfmAlert = Node.create({
  name: 'kfmAlert',
  group: 'block',
  content: 'block+',
  defining: true,

  addAttributes() {
    return {
      kind: {
        default: 'note',
        parseHTML: (element) => element.getAttribute('data-kind') ?? 'note',
        renderHTML: (attributes) => ({ 'data-kind': attributes.kind }),
      },
    };
  },

  parseHTML() {
    return [{ tag: 'div[data-kfm-alert]', contentElement: 'div.kfm-alert__body' }];
  },

  renderHTML({ node, HTMLAttributes }) {
    const kind = (ALERT_KINDS as readonly string[]).includes(node.attrs.kind)
      ? (node.attrs.kind as AlertKind)
      : 'note';
    return [
      'div',
      mergeAttributes(HTMLAttributes, {
        'data-kfm-alert': '',
        class: `kfm-alert kfm-alert--${kind}`,
      }),
      ['p', { class: 'kfm-alert__title', contenteditable: 'false' }, ALERT_TITLES[kind]],
      ['div', { class: 'kfm-alert__body' }, 0],
    ];
  },
});

/** 変換できない Markdown を元の文字列のまま持つブロック（ソースのブロック） */
export const RawBlock = Node.create({
  name: 'rawBlock',
  group: 'block',
  content: 'text*',
  marks: '',
  code: true,
  defining: true,

  addKeyboardShortcuts() {
    return {
      // 中が文字なので gap cursor を置けない。コードブロックの exitOnArrowDown と同じく、
      // 最後のブロックの末尾の ↓ で後ろに段落を作る（trailingNode を切っているため）
      ArrowDown: ({ editor }) => {
        const { $from, empty } = editor.state.selection;
        if (!empty || $from.parent.type !== this.type) return false;
        if ($from.parentOffset !== $from.parent.content.size) return false;
        if (editor.state.doc.nodeAt($from.after())) return false;
        return editor.commands.exitCode();
      },
    };
  },

  parseHTML() {
    return [{ tag: 'pre[data-raw-block]', preserveWhitespace: 'full' }];
  },

  renderHTML({ HTMLAttributes }) {
    return [
      'pre',
      mergeAttributes(HTMLAttributes, { 'data-raw-block': '', class: 'doc-raw-block' }),
      ['code', 0],
    ];
  },
});

/** エディタが NodeView つきのものに差し替えるノード（名前と属性は同じにする） */
export type NodeOverrides = Partial<
  Record<'codeBlock' | 'image' | 'rawBlock' | 'embed' | 'mention', AnyExtension>
>;

export function documentExtensions(overrides: NodeOverrides = {}): Extensions {
  return [
    StarterKit.configure({
      ...(overrides.codeBlock ? { codeBlock: false } : {}),
      undoRedo: false,
      underline: false,
      bulletList: false,
      orderedList: false,
      listItem: false,
      listKeymap: false,
      // 末尾に空の段落を足すと、開いてクリックしただけで Y の更新と flush が走る
      trailingNode: false,
      link: { openOnClick: false, autolink: true },
    }),
    BulletList.extend({
      addAttributes() {
        return { ...this.parent?.(), ...spreadAttribute };
      },
    }),
    OrderedList.extend({
      addAttributes() {
        return { ...this.parent?.(), ...spreadAttribute };
      },
    }),
    ListItem,
    ListKeymap,
    TaskList,
    TaskItem.configure({ nested: true }),
    // GFM の表のセルは 1 行（段落 1 つ）
    TableKit.configure({
      table: { resizable: false },
      tableCell: false,
      tableHeader: false,
    }),
    TableCell.extend({ content: 'paragraph' }),
    TableHeader.extend({ content: 'paragraph' }),
    overrides.image ?? Image.configure({ inline: true }),
    KfmAlert,
    overrides.rawBlock ?? RawBlock,
    overrides.embed ?? Embed,
    overrides.mention ?? Mention,
    ...(overrides.codeBlock ? [overrides.codeBlock] : []),
    CodeBlockTitle,
  ];
}
