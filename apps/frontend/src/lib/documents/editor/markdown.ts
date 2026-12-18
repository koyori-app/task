/**
 * Markdown（ファイル本文）とエディタの文書（ProseMirror の JSON）の変換。
 *
 * 規則は docs/dev/features/drive/documents.md の「エディタ」。
 * - 保つのは「KFM で描画した HTML が、読んで書き戻す前後で同じ」こと。書き方は正規化される
 * - 変換の表に無いブロック、行中に表に無いノードを含むブロック、スキーマに合わないブロックは、
 *   元の Markdown の範囲をそのまま持つ `rawBlock` にし、書き戻すときはその文字列をそのまま出す
 */
import { type JSONContent, getSchema } from '@tiptap/core';
import type { Schema } from '@tiptap/pm/model';
import type {
  BlockContent,
  Blockquote,
  DefinitionContent,
  List,
  ListItem,
  Nodes,
  Paragraph,
  PhrasingContent,
  Root,
  RootContent,
  Table,
  TableCell,
} from 'mdast';
import remarkParse from 'remark-parse';
import remarkStringify, { type Options as StringifyOptions } from 'remark-stringify';
import { unified } from 'unified';

import { findMarkers } from '@/lib/comment-mention';
import { parseEmbed } from '@/lib/remark-kfm-embed/_parse';
import { remarkGfm } from '@/lib/remark-gfm';
import { MARKER_RE } from '@/lib/remark-koyori-alerts';
import { ALERT_KINDS, type AlertKind, documentExtensions } from './schema';

let cachedSchema: Schema | undefined;
export function documentSchema(): Schema {
  return (cachedSchema ??= getSchema(documentExtensions()));
}

/** 変換の表に無い mdast ノード。ブロック全体を rawBlock にする合図 */
class Unsupported extends Error {}

/** 情報文字列が `title="…"` だけのとき、そのファイル名 */
const CODE_TITLE_RE = /^\s*title="([^"\n]*)"\s*$/;

/** 属性のファイル名を Markdown に書ける形にする。`"` と改行は書けないので落とす */
export function codeTitle(value: unknown): string | null {
  if (typeof value !== 'string') return null;
  return value.replace(/["\r\n]/g, '').trim() || null;
}

type Mark = { type: string; attrs?: Record<string, unknown> };

// ---- Markdown → 文書 ----

function inline(nodes: PhrasingContent[], marks: Mark[]): JSONContent[] {
  const out: JSONContent[] = [];
  const pushPlain = (text: string, all: Mark[]) => {
    if (text === '') return;
    out.push(all.length ? { type: 'text', text, marks: all } : { type: 'text', text });
  };
  // メンションの印（`<@ID>`）はメンションのノードにする。コードの中は字のまま
  const pushText = (text: string, extra: Mark[] = []) => {
    const all = [...marks, ...extra];
    if (all.some((mark) => mark.type === 'code')) return pushPlain(text, all);
    let last = 0;
    for (const marker of findMarkers(text)) {
      pushPlain(text.slice(last, marker.from), all);
      const mention: JSONContent = { type: 'mention', attrs: { id: marker.id } };
      out.push(all.length ? { ...mention, marks: all } : mention);
      last = marker.to;
    }
    pushPlain(text.slice(last), all);
  };
  for (const node of nodes) {
    switch (node.type) {
      case 'text':
        pushText(node.value);
        break;
      // KFM は行中の生の HTML を字として出す（remark-kfm-raw-html）
      case 'html':
        pushText(node.value);
        break;
      case 'inlineCode':
        pushText(node.value, [{ type: 'code' }]);
        break;
      case 'strong':
        out.push(...inline(node.children, [...marks, { type: 'bold' }]));
        break;
      case 'emphasis':
        out.push(...inline(node.children, [...marks, { type: 'italic' }]));
        break;
      case 'delete':
        out.push(...inline(node.children, [...marks, { type: 'strike' }]));
        break;
      case 'link':
        if (node.title) throw new Unsupported('link title');
        out.push(...inline(node.children, [...marks, { type: 'link', attrs: { href: node.url } }]));
        break;
      case 'break':
        out.push({ type: 'hardBreak' });
        break;
      case 'image':
        if (marks.length) throw new Unsupported('image with marks');
        out.push({
          type: 'image',
          attrs: { src: node.url, alt: node.alt ?? null, title: node.title ?? null },
        });
        break;
      default:
        throw new Unsupported(node.type);
    }
  }
  return out;
}

/**
 * 埋め込める URL だけの段落（素の URL と `<URL>`）を埋め込みにする。`[URL](URL)` はリンクのまま。
 * 描画の remark-kfm-embed と同じ判定にする
 */
function embed(node: Paragraph, source: string): JSONContent | null {
  const [link] = node.children;
  if (node.children.length !== 1 || link?.type !== 'link' || link.title) return null;
  const [text] = link.children;
  if (link.children.length !== 1 || text?.type !== 'text' || text.value !== link.url) return null;
  const start = link.position?.start.offset;
  if (start !== undefined && source[start] === '[') return null;
  return parseEmbed(link.url) ? { type: 'embed', attrs: { url: link.url } } : null;
}

function paragraph(node: Paragraph): JSONContent {
  const content = inline(node.children, []);
  return content.length ? { type: 'paragraph', content } : { type: 'paragraph' };
}

function alertKind(node: Blockquote, source: string): AlertKind | undefined {
  const first = node.children[0];
  if (first?.type !== 'paragraph') return undefined;
  const lead = first.children[0];
  if (lead?.type !== 'text') return undefined;
  const newline = lead.value.indexOf('\n');
  const markerLine = newline === -1 ? lead.value : lead.value.slice(0, newline);
  const match = MARKER_RE.exec(markerLine);
  if (!match) return undefined;
  const second = first.children[1];
  if (newline === -1 && second !== undefined && second.type !== 'break') return undefined;
  // remark-koyori-alerts と同じく、原文のマーカー行で escape を見分ける
  const offset = lead.position?.start.offset;
  if (offset === undefined) return undefined;
  const lineEnd = source.indexOf('\n', offset);
  if (!MARKER_RE.test(source.slice(offset, lineEnd === -1 ? source.length : lineEnd))) {
    return undefined;
  }
  return match[1]!.toLowerCase() as AlertKind;
}

/** マーカーを除いた、アラートの本文のブロック */
function alertBody(node: Blockquote): (BlockContent | DefinitionContent)[] {
  const [first, ...rest] = node.children as [Paragraph, ...(BlockContent | DefinitionContent)[]];
  const lead = first.children[0] as { value: string };
  const newline = lead.value.indexOf('\n');
  let children: PhrasingContent[];
  if (newline === -1) {
    children = first.children.slice(1);
    if (children[0]?.type === 'break') children = children.slice(1);
  } else {
    children = [{ type: 'text', value: lead.value.slice(newline + 1) }, ...first.children.slice(1)];
  }
  return children.length ? [{ ...first, children }, ...rest] : rest;
}

function listItem(item: ListItem, source: string, task: boolean): JSONContent {
  // 項目の先頭の段落は埋め込みにしない（描画もリンクのまま。項目は段落で始まる）
  const content = item.children.map((child, index) =>
    index === 0 && child.type === 'paragraph' ? paragraph(child) : block(child, source),
  );
  if (content[0]?.type !== 'paragraph') content.unshift({ type: 'paragraph' });
  return task
    ? { type: 'taskItem', attrs: { checked: item.checked === true }, content }
    : { type: 'listItem', content };
}

function list(node: List, source: string): JSONContent {
  const tasks = node.children.filter((item) => typeof item.checked === 'boolean').length;
  // 一部だけタスクの項目は表せない
  if (tasks !== 0 && tasks !== node.children.length) throw new Unsupported('mixed task list');
  const task = tasks > 0;
  if (task && node.ordered) throw new Unsupported('ordered task list');
  const content = node.children.map((item) => listItem(item, source, task));
  const spread = node.spread === true || node.children.some((item) => item.spread === true);
  if (task) return { type: 'taskList', attrs: {}, content };
  return node.ordered
    ? { type: 'orderedList', attrs: { start: node.start ?? 1, spread }, content }
    : { type: 'bulletList', attrs: { spread }, content };
}

function table(node: Table): JSONContent {
  return {
    type: 'table',
    content: node.children.map((row, rowIndex) => ({
      type: 'tableRow',
      content: row.children.map((cell: TableCell, column) => {
        const content = inline(cell.children, []);
        return {
          type: rowIndex === 0 ? 'tableHeader' : 'tableCell',
          attrs: { align: node.align?.[column] ?? null },
          content: [content.length ? { type: 'paragraph', content } : { type: 'paragraph' }],
        };
      }),
    })),
  };
}

function block(node: RootContent, source: string): JSONContent {
  switch (node.type) {
    case 'paragraph':
      return embed(node, source) ?? paragraph(node);
    case 'heading':
      return {
        type: 'heading',
        attrs: { level: node.depth },
        content: inline(node.children, []),
      };
    case 'thematicBreak':
      return { type: 'horizontalRule' };
    case 'blockquote': {
      const kind = alertKind(node, source);
      if (kind) {
        const body = alertBody(node).map((child) => block(child, source));
        return {
          type: 'kfmAlert',
          attrs: { kind },
          content: body.length ? body : [{ type: 'paragraph' }],
        };
      }
      const content = node.children.map((child) => block(child, source));
      return { type: 'blockquote', content: content.length ? content : [{ type: 'paragraph' }] };
    }
    case 'list':
      return list(node, source);
    case 'code': {
      // 情報文字列は言語と `title="…"` だけを表せる。他の語があればソースのブロックにする
      const title = node.meta ? CODE_TITLE_RE.exec(node.meta)?.[1] : undefined;
      if (node.meta && title === undefined) throw new Unsupported('code meta');
      return {
        type: 'codeBlock',
        attrs: { language: node.lang ?? null, title: title || null },
        ...(node.value ? { content: [{ type: 'text', text: node.value }] } : {}),
      };
    }
    case 'table':
      return table(node);
    default:
      throw new Unsupported(node.type);
  }
}

function rawBlock(text: string): JSONContent {
  return text ? { type: 'rawBlock', content: [{ type: 'text', text }] } : { type: 'rawBlock' };
}

export function markdownToDoc(markdown: string): JSONContent {
  const source = markdown.replace(/\r\n?/g, '\n');
  const tree = unified().use(remarkParse).use(remarkGfm).parse(source) as Root;
  const schema = documentSchema();
  const content: JSONContent[] = [];
  for (const node of tree.children) {
    let json: JSONContent;
    try {
      json = block(node, source);
      schema.nodeFromJSON(json).check();
    } catch {
      const start = node.position?.start.offset ?? 0;
      const end = node.position?.end.offset ?? source.length;
      json = rawBlock(source.slice(start, end));
    }
    content.push(json);
  }
  return { type: 'doc', content: content.length ? content : [{ type: 'paragraph' }] };
}

// ---- 文書 → Markdown ----

/** 外側から順に包む。code は葉（inlineCode）にする */
const MARK_ORDER = ['link', 'bold', 'italic', 'strike'] as const;

/** `<@利用者ID>` は escape させない（KFM のメンションの印） */
const MENTION_RE = /<@[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}>/g;

function sameMark(a: Mark, b: Mark): boolean {
  return a.type === b.type && (a.attrs?.href ?? null) === (b.attrs?.href ?? null);
}

function textLeaves(text: string, inTable: boolean): PhrasingContent[] {
  const out: PhrasingContent[] = [];
  let last = 0;
  for (const match of text.matchAll(MENTION_RE)) {
    if (match.index > last) out.push({ type: 'text', value: text.slice(last, match.index) });
    out.push({ type: 'html', value: match[0] });
    last = match.index + match[0].length;
  }
  if (last < text.length) out.push({ type: 'text', value: text.slice(last) });
  return inTable
    ? out.map((node) =>
        node.type === 'text' ? { ...node, value: node.value.replace(/\n/g, ' ') } : node,
      )
    : out;
}

function leaf(node: JSONContent, inTable: boolean): PhrasingContent[] {
  switch (node.type) {
    case 'text':
      if (node.marks?.some((mark) => mark.type === 'code')) {
        return [{ type: 'inlineCode', value: node.text ?? '' }];
      }
      return textLeaves(node.text ?? '', inTable);
    case 'mention': {
      const id = String(node.attrs?.id ?? '');
      return findMarkers(`<@${id}>`).length === 1 ? [{ type: 'html', value: `<@${id}>` }] : [];
    }
    case 'hardBreak':
      // GFM の表のセルは 1 行
      return inTable ? [{ type: 'text', value: ' ' }] : [{ type: 'break' }];
    case 'image':
      return [
        {
          type: 'image',
          url: String(node.attrs?.src ?? ''),
          alt: (node.attrs?.alt as string | null) ?? null,
          title: (node.attrs?.title as string | null) ?? null,
        },
      ];
    default:
      return [];
  }
}

function phrasing(nodes: JSONContent[], inTable = false): PhrasingContent[] {
  const out: PhrasingContent[] = [];
  let i = 0;
  while (i < nodes.length) {
    const node = nodes[i]!;
    const marks = (node.marks ?? []) as Mark[];
    const outer = MARK_ORDER.map((type) => marks.find((mark) => mark.type === type)).find(
      (mark): mark is Mark => mark !== undefined,
    );
    if (!outer) {
      out.push(...leaf(node, inTable));
      i += 1;
      continue;
    }
    let j = i;
    while (j < nodes.length && (nodes[j]!.marks ?? []).some((mark) => sameMark(mark, outer))) {
      j += 1;
    }
    const inner = nodes.slice(i, j).map((child) => ({
      ...child,
      marks: (child.marks ?? []).filter((mark) => !sameMark(mark, outer)),
    }));
    const children = phrasing(inner, inTable);
    switch (outer.type) {
      case 'link':
        out.push({ type: 'link', url: (outer.attrs?.href as string | undefined) ?? '', children });
        break;
      case 'bold':
        out.push({ type: 'strong', children });
        break;
      case 'italic':
        out.push({ type: 'emphasis', children });
        break;
      default:
        out.push({ type: 'delete', children });
    }
    i = j;
  }
  return out;
}

function textOf(node: JSONContent): string {
  return (node.content ?? []).map((child) => child.text ?? '').join('');
}

/**
 * 埋め込める URL だけのリンクの段落は `[URL](URL)` で書く。`<URL>` で書くと埋め込みに読まれる
 */
function keepEmbeddableLink(children: PhrasingContent[]): PhrasingContent[] {
  const [link] = children;
  if (children.length !== 1 || link?.type !== 'link' || !parseEmbed(link.url)) return children;
  const [text] = link.children;
  if (link.children.length !== 1 || text?.type !== 'text' || text.value !== link.url)
    return children;
  return [{ ...link, type: 'resourceLink' } as unknown as PhrasingContent];
}

function toBlocks(nodes: JSONContent[] | undefined): RootContent[] {
  return (nodes ?? []).flatMap((node) => toBlock(node));
}

function toListItems(node: JSONContent, spread: boolean): ListItem[] {
  return (node.content ?? []).map((item) => ({
    type: 'listItem',
    spread,
    checked: item.type === 'taskItem' ? item.attrs?.checked === true : null,
    children: toBlocks(item.content) as ListItem['children'],
  }));
}

/** 末尾の改行は落とす。CommonMark では段落の最後の `\` が字になり、書き戻すたびに残る */
function withoutTrailingBreaks(nodes: JSONContent[] = []): JSONContent[] {
  let end = nodes.length;
  while (end > 0 && nodes[end - 1]!.type === 'hardBreak') end -= 1;
  return nodes.slice(0, end);
}

function toBlock(node: JSONContent): RootContent[] {
  switch (node.type) {
    case 'paragraph': {
      const children = phrasing(withoutTrailingBreaks(node.content));
      // 空の段落は落とす
      if (!children.length) return [];
      return [{ type: 'paragraph', children: keepEmbeddableLink(children) }];
    }
    case 'embed': {
      const url = String(node.attrs?.url ?? '');
      if (!url) return [];
      return [
        {
          type: 'paragraph',
          children: [{ type: 'link', url, children: [{ type: 'text', value: url }] }],
        },
      ];
    }
    case 'heading':
      return [
        {
          type: 'heading',
          depth: Number(node.attrs?.level ?? 1) as 1 | 2 | 3 | 4 | 5 | 6,
          children: phrasing(withoutTrailingBreaks(node.content)),
        },
      ];
    case 'horizontalRule':
      return [{ type: 'thematicBreak' }];
    case 'blockquote':
      return [{ type: 'blockquote', children: toBlocks(node.content) as Blockquote['children'] }];
    case 'kfmAlert': {
      const kind = (ALERT_KINDS as readonly string[]).includes(String(node.attrs?.kind))
        ? String(node.attrs?.kind)
        : 'note';
      // 印は生のまま出す（text にすると `\[!NOTE]` に escape される）
      const marker: Paragraph = {
        type: 'paragraph',
        children: [{ type: 'html', value: `[!${kind.toUpperCase()}]` }],
      };
      return [
        { type: 'blockquote', children: [marker, ...(toBlocks(node.content) as BlockContent[])] },
      ];
    }
    case 'bulletList':
    case 'orderedList':
    case 'taskList': {
      const spread = node.attrs?.spread === true;
      const ordered = node.type === 'orderedList';
      return [
        {
          type: 'list',
          ordered,
          start: ordered ? Number(node.attrs?.start ?? 1) : null,
          spread,
          children: toListItems(node, spread),
        },
      ];
    }
    case 'codeBlock': {
      const title = codeTitle(node.attrs?.title);
      // 言語が無いと `title="…"` が言語に読まれるので、ファイル名があれば text にする
      const lang = (node.attrs?.language as string | null) || (title ? 'text' : null);
      return [{ type: 'code', lang, meta: title ? `title="${title}"` : null, value: textOf(node) }];
    }
    case 'table': {
      const rows = node.content ?? [];
      const align = (rows[0]?.content ?? []).map(
        (cell) => (cell.attrs?.align as 'left' | 'center' | 'right' | null) ?? null,
      );
      return [
        {
          type: 'table',
          align,
          children: rows.map((row) => ({
            type: 'tableRow',
            children: (row.content ?? []).map((cell) => ({
              type: 'tableCell',
              children: phrasing(
                (cell.content ?? []).flatMap((p) => p.content ?? []),
                true,
              ),
            })),
          })),
        },
      ];
    }
    case 'rawBlock':
      return [{ type: 'html', value: textOf(node) }];
    default:
      return [];
  }
}

type Handlers = NonNullable<StringifyOptions['handlers']>;
type LinkHandle = NonNullable<Handlers['link']>;

/** keepEmbeddableLink の印。この link だけ autolink にせず `[URL](URL)` で書く */
const resourceLink: LinkHandle = (node, parent, state, info) => {
  const previous = state.options.resourceLink;
  state.options.resourceLink = true;
  try {
    return state.handle({ ...node, type: 'link' }, parent, state, info);
  } finally {
    state.options.resourceLink = previous;
  }
};

export function docToMarkdown(doc: JSONContent): string {
  const root: Root = { type: 'root', children: toBlocks(doc.content) };
  const out = unified()
    .use(remarkGfm)
    .use(remarkStringify, {
      bullet: '-',
      emphasis: '*',
      strong: '*',
      rule: '-',
      fences: true,
      handlers: {
        ...({ resourceLink } as Handlers),
        // 語の中の `_` は強調にならないので escape しない（`snake_case` をそのまま出す）
        text: (node, _parent, state, info) =>
          state.safe(node.value, info).replace(INTRAWORD_ESCAPED_UNDERSCORE, '_'),
      },
    } satisfies StringifyOptions)
    .stringify(root as Nodes as Root);
  return out;
}

const INTRAWORD_ESCAPED_UNDERSCORE = /(?<=[\p{L}\p{N}])\\_(?=[\p{L}\p{N}])/gu;
