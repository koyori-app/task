/**
 * 編集中の描画（NodeView と装飾）。スキーマは schema.ts と同じで、見た目だけを足す。
 * Vue を使わず DOM で組む。カスタム要素は `_client-registry.ts` が登録したものを使う。
 */
import { mentionClassNames } from '@koyori-app/ui-vue';
import { type Extensions, Extension } from '@tiptap/core';
import { CodeBlockLowlight } from '@tiptap/extension-code-block-lowlight';
import { Image } from '@tiptap/extension-image';
import type { Node as PMNode } from '@tiptap/pm/model';
import { Plugin, PluginKey } from '@tiptap/pm/state';
import { Decoration, DecorationSet, type NodeView, type ViewMutationRecord } from '@tiptap/pm/view';
import { common, createLowlight } from 'lowlight';
import { mentionChip, mentionLabel } from '@/lib/comment-mention';
import { driveContentProxyPath, driveMediaKind } from '@/lib/rehype-kfm-drive-url';
import { KFM_MEDIA_TAG } from '@/lib/rehype-kfm-drive-url/_tag';
import { KFM_EMBED_TAG } from '@/lib/remark-kfm-embed/_tag';
import { parseEmbed } from '@/lib/remark-kfm-embed/_parse';
import { KFM_MERMAID_TAG } from '@/lib/remark-kfm-mermaid/_tag';
import { parsePermalink } from '@/lib/remark-kfm-permalink/_parse';
import { KFM_PERMALINK_TAG } from '@/lib/remark-kfm-permalink/_tag';
import { MarkdownClipboard, TableSelectAll } from './clipboard';
import { deleteIndent, indent, newlineAndIndent, outdent } from './code-indent';
import { codeTitle } from './markdown';
import type { MentionSource } from './mention';
import { Embed, Mention, RawBlock, documentExtensions } from './schema';

export const RENDER_DELAY_MS = 500;

export type EditorContext = {
  /** Markdown を閲覧と同じ KFM の HTML（サニタイズ済み）にする。無ければソースのブロックは描かない */
  renderMarkdown?: (markdown: string) => Promise<string | null>;
  /** メンションの名前の引き表。無ければ札は「不明な利用者」になる */
  mentions?: MentionSource;
};

/** 描画の部分だけを持つ要素。中の変化を ProseMirror に読ませない */
function preview(className: string): HTMLElement {
  const element = document.createElement('div');
  element.className = className;
  element.contentEditable = 'false';
  return element;
}

const insidePreview = (preview: HTMLElement | null, mutation: ViewMutationRecord) =>
  !!preview && mutation.target instanceof Node && preview.contains(mutation.target);

const lowlight = createLowlight(common);
/** 言語の選択肢。lowlight で着色できるものと、図にする mermaid */
const LANGUAGES = [...new Set([...lowlight.listLanguages(), 'mermaid'])].sort();

/** 選択肢に出す言語の名前。無いものは ID のまま出す */
const LANGUAGE_LABELS: Record<string, string> = {
  '': 'Plain text',
  bash: 'Bash',
  c: 'C',
  cpp: 'C++',
  csharp: 'C#',
  css: 'CSS',
  diff: 'Diff',
  go: 'Go',
  graphql: 'GraphQL',
  ini: 'INI',
  java: 'Java',
  javascript: 'JavaScript',
  json: 'JSON',
  kotlin: 'Kotlin',
  less: 'Less',
  lua: 'Lua',
  makefile: 'Makefile',
  markdown: 'Markdown',
  mermaid: 'Mermaid',
  objectivec: 'Objective-C',
  perl: 'Perl',
  php: 'PHP',
  plaintext: 'Plain text',
  python: 'Python',
  r: 'R',
  ruby: 'Ruby',
  rust: 'Rust',
  scss: 'SCSS',
  shell: 'Shell',
  sql: 'SQL',
  swift: 'Swift',
  typescript: 'TypeScript',
  vbnet: 'VB.NET',
  wasm: 'WebAssembly',
  xml: 'HTML / XML',
  yaml: 'YAML',
};

/** lucide の線のアイコン（Vue を使わない DOM なので SVG を直に組む） */
function icon(paths: string): string {
  return `<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">${paths}</svg>`;
}
const COPY_ICON = icon(
  '<rect width="14" height="14" x="8" y="8" rx="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>',
);
const CHECK_ICON = icon('<path d="M20 6 9 17l-5-5"/>');
const HIDE_DIAGRAM_ICON = icon(
  '<path d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49"/><path d="M14.084 14.158a3 3 0 0 1-4.242-4.242"/><path d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143"/><path d="m2 2 20 20"/>',
);
const WRAP_ICON = icon(
  '<path d="m16 16-3 3 3 3"/><path d="M3 12h14.5a1 1 0 0 1 0 7H13"/><path d="M3 19h6"/><path d="M3 5h18"/>',
);

function toolButton(label: string, svg: string): HTMLButtonElement {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'doc-code-block__tool';
  button.title = label;
  button.setAttribute('aria-label', label);
  button.innerHTML = svg;
  return button;
}

/**
 * コードブロックの上の帯。左にファイル名、右にコピー・折り返し・言語の操作をまとめる。
 * 文書の変更は `change` に任せる。折り返しは見た目だけで、文書には残さない
 */
function codeBlockHeader(
  node: PMNode,
  editable: boolean,
  change: (attrs: { language?: string | null; title?: string | null }) => void,
  focusCode: () => void,
  copy: () => Promise<void>,
  setWrap: (wrap: boolean) => void,
  /** mermaid のときだけ渡す。図を隠すボタンを出す */
  setDiagramHidden?: (hidden: boolean) => void,
) {
  const element = preview('doc-code-block__header');

  const title = document.createElement('input');
  title.className = 'doc-code-block__title';
  title.type = 'text';
  title.placeholder = 'ファイル名';
  title.setAttribute('aria-label', 'ファイル名');
  title.spellcheck = false;
  title.value = (node.attrs.title as string | null) ?? '';
  title.addEventListener('input', () => change({ title: codeTitle(title.value) }));
  // Enter でコードへ戻る
  title.addEventListener('keydown', (event) => {
    if (event.key !== 'Enter' || event.isComposing) return;
    event.preventDefault();
    focusCode();
  });

  const tools = document.createElement('div');
  tools.className = 'doc-code-block__tools';

  const copyButton = toolButton('コピー', COPY_ICON);
  let copied: ReturnType<typeof setTimeout> | undefined;
  copyButton.addEventListener('click', () => {
    void copy().then(() => {
      copyButton.innerHTML = CHECK_ICON;
      clearTimeout(copied);
      copied = setTimeout(() => (copyButton.innerHTML = COPY_ICON), 1500);
    });
  });

  const wrapButton = toolButton('折り返す', WRAP_ICON);
  wrapButton.setAttribute('aria-pressed', 'false');
  wrapButton.addEventListener('click', () => {
    const wrap = wrapButton.getAttribute('aria-pressed') !== 'true';
    wrapButton.setAttribute('aria-pressed', String(wrap));
    setWrap(wrap);
  });

  const select = document.createElement('select');
  select.className = 'doc-code-block__language';
  select.setAttribute('aria-label', 'コードの言語');
  const language = (node.attrs.language as string | null) || '';
  const options = ['', ...LANGUAGES];
  if (language && !options.includes(language)) options.push(language);
  for (const value of options) {
    const option = document.createElement('option');
    option.value = value;
    option.textContent = LANGUAGE_LABELS[value] ?? value;
    select.append(option);
  }
  select.value = language;
  select.addEventListener('change', () => change({ language: select.value || null }));

  select.disabled = title.disabled = !editable;
  tools.append(copyButton, wrapButton);
  if (setDiagramHidden) {
    const hideButton = toolButton('図を隠す', HIDE_DIAGRAM_ICON);
    hideButton.setAttribute('aria-pressed', 'false');
    hideButton.addEventListener('click', () => {
      const hidden = hideButton.getAttribute('aria-pressed') !== 'true';
      hideButton.setAttribute('aria-pressed', String(hidden));
      setDiagramHidden(hidden);
    });
    tools.append(hideButton);
  }
  tools.append(select);
  element.append(title, tools);
  return {
    element,
    update(next: PMNode) {
      const value = (next.attrs.title as string | null) ?? '';
      // 入力中は打った文字（`"` を含み得る）を残し、他の人の変更だけを映す
      if (document.activeElement !== title && title.value !== value) title.value = value;
    },
    destroy: () => clearTimeout(copied),
  };
}

const lineNumbers = (text: string) =>
  Array.from({ length: text.split('\n').length }, (_, i) => i + 1).join('\n');

/** 言語が mermaid なら、ソースの下に図を出すコードブロック。着色は lowlight */
const MermaidCodeBlock = CodeBlockLowlight.extend({
  addKeyboardShortcuts() {
    const parent = this.parent?.() ?? {};
    return {
      ...parent,
      Tab: () => indent(this.editor, this.name),
      'Shift-Tab': () => outdent(this.editor, this.name),
      // 3 回目の Enter で抜ける既定の動きを先に試す
      Enter: (props) => parent.Enter?.(props) || newlineAndIndent(this.editor, this.name),
      Backspace: (props) => parent.Backspace?.(props) || deleteIndent(this.editor, this.name),
    };
  },
  addNodeView() {
    return ({ node, editor, getPos }): NodeView => {
      let current = node;
      const language = node.attrs.language as string | null;
      const dom = document.createElement('div');
      dom.className = 'doc-code-block';
      const isMermaid = language?.toLowerCase() === 'mermaid';
      const diagram = isMermaid ? preview('doc-code-block__diagram') : null;
      let source = node.textContent;
      let drawn: string | null = null;
      let timer: ReturnType<typeof setTimeout> | undefined;
      // 要素は接続時に 1 度だけ描くので、ソースが変わったら作り直す。隠している間は描かない
      const draw = () => {
        if (!diagram || diagram.hidden || drawn === source) return;
        drawn = source;
        const element = document.createElement(KFM_MERMAID_TAG);
        element.textContent = source;
        diagram.replaceChildren(element);
      };
      const header = codeBlockHeader(
        node,
        editor.isEditable,
        (attrs) => {
          const pos = getPos();
          if (pos === undefined || !editor.isEditable) return;
          editor.view.dispatch(
            editor.state.tr.setNodeMarkup(pos, undefined, { ...current.attrs, ...attrs }),
          );
        },
        () => {
          const pos = getPos();
          if (pos !== undefined) editor.commands.focus(pos + 1);
        },
        () => navigator.clipboard.writeText(current.textContent),
        (wrap) => dom.classList.toggle('is-wrapped', wrap),
        // 見た目だけで、文書には残さない（折り返しと同じ）
        diagram
          ? (hidden) => {
              diagram.hidden = hidden;
              clearTimeout(timer);
              draw();
            }
          : undefined,
      );
      // 行番号は左の欄に並べる。折り返している間は行とずれるので CSS で隠す
      // shortcut: 折り返した行には番号を合わせない。要るなら行ごとの装飾で番号を付ける
      const gutter = preview('doc-code-block__gutter');
      gutter.setAttribute('aria-hidden', 'true');
      gutter.textContent = lineNumbers(node.textContent);
      const pre = document.createElement('pre');
      const code = document.createElement('code');
      if (language) code.className = `language-${language}`;
      pre.append(code);
      const body = document.createElement('div');
      body.className = 'doc-code-block__body';
      body.append(gutter, pre);
      dom.append(header.element, body);
      // カーソルがこのブロックにある間は帯を出す
      const markActive = () => {
        const pos = getPos();
        const { from, to } = editor.state.selection;
        dom.classList.toggle(
          'is-active',
          pos !== undefined && from > pos && to < pos + current.nodeSize,
        );
      };
      editor.on('selectionUpdate', markActive);
      if (diagram) {
        draw();
        dom.append(diagram);
      }
      return {
        dom,
        contentDOM: code,
        update: (next) => {
          if (next.type !== node.type || next.attrs.language !== language) return false;
          current = next;
          header.update(next);
          const numbers = lineNumbers(next.textContent);
          if (gutter.textContent !== numbers) gutter.textContent = numbers;
          if (diagram && next.textContent !== source) {
            source = next.textContent;
            clearTimeout(timer);
            if (!diagram.hidden) timer = setTimeout(draw, RENDER_DELAY_MS);
          }
          return true;
        },
        ignoreMutation: (mutation) =>
          insidePreview(diagram, mutation) ||
          insidePreview(header.element, mutation) ||
          insidePreview(gutter, mutation) ||
          (mutation.type === 'attributes' && mutation.target === dom),
        // 帯の入力欄のキー操作・クリックはエディタに渡さない
        stopEvent: (event) => event.target instanceof Node && header.element.contains(event.target),
        destroy: () => {
          clearTimeout(timer);
          header.destroy();
          editor.off('selectionUpdate', markActive);
        },
      };
    };
  },
}).configure({ lowlight });

/** Drive のファイルは閲覧と同じ `kfm-media`（動画・音声・画像）、他は `img` で出す */
const MediaImage = Image.extend({
  addNodeView() {
    return ({ node }): NodeView => {
      const src = String(node.attrs.src ?? '');
      const alt = String(node.attrs.alt ?? '');
      const proxied = driveContentProxyPath(src);
      if (proxied === undefined) {
        const img = document.createElement('img');
        img.src = src;
        img.alt = alt;
        if (node.attrs.title) img.title = String(node.attrs.title);
        return { dom: img };
      }
      const kind = driveMediaKind(alt) ?? 'image';
      const media = document.createElement(KFM_MEDIA_TAG);
      media.dataset.kind = kind;
      media.contentEditable = 'false';
      if (kind === 'image') {
        const img = document.createElement('img');
        img.src = proxied;
        img.alt = alt;
        media.append(img);
      } else {
        const element = document.createElement(kind);
        Object.assign(element, { src: proxied, controls: true, preload: 'metadata', title: alt });
        if (element instanceof HTMLVideoElement) element.playsInline = true;
        media.append(element);
      }
      const download = document.createElement('a');
      download.hidden = true;
      download.href = proxied;
      download.download = '';
      download.textContent = alt || 'ダウンロード';
      media.append(download);
      return { dom: media, ignoreMutation: () => true };
    };
  },
}).configure({ inline: true });

const permalinkKey = new PluginKey<DecorationSet>('permalinkPreview');

/** 段落がリンク 1 つだけ（文字が URL そのもの）で GitHub・Forgejo・GitLab のパーマリンクなら、その URL */
function permalinkOf(paragraph: PMNode): string | null {
  if (paragraph.childCount !== 1) return null;
  const text = paragraph.firstChild!;
  const link = text.marks.find((mark) => mark.type.name === 'link');
  if (!text.isText || !link || link.attrs.href !== text.text) return null;
  return parsePermalink(text.text!) ? text.text! : null;
}

function permalinkDecorations(doc: PMNode): DecorationSet {
  const decorations: Decoration[] = [];
  doc.descendants((node, pos, parent, index) => {
    if (node.type.name !== 'paragraph') return !node.isTextblock;
    // タスクリストの項目の先頭の段落は閲覧でも抜粋にしない（remark-kfm-permalink と同じ）
    if (parent?.type.name === 'taskItem' && index === 0) return false;
    const href = permalinkOf(node);
    if (href) {
      decorations.push(
        Decoration.widget(
          pos + node.nodeSize,
          () => {
            const wrapper = preview('doc-permalink-preview');
            const element = document.createElement(KFM_PERMALINK_TAG);
            const link = document.createElement('a');
            link.href = href;
            link.textContent = href;
            element.append(link);
            wrapper.append(element);
            return wrapper;
          },
          { key: `permalink:${href}`, side: 1, ignoreSelection: true },
        ),
      );
    }
    return false;
  });
  return DecorationSet.create(doc, decorations);
}

/** GitHub のパーマリンクだけの段落の後に、閲覧と同じ抜粋を出す */
const PermalinkPreview = Extension.create({
  name: 'permalinkPreview',
  addProseMirrorPlugins: () => [
    new Plugin<DecorationSet>({
      key: permalinkKey,
      state: {
        init: (_, state) => permalinkDecorations(state.doc),
        apply: (tr, set) => (tr.docChanged ? permalinkDecorations(tr.doc) : set),
      },
      props: { decorations: (state) => permalinkKey.getState(state) },
    }),
  ],
});

/** ソースのブロック: 「Markdown」の札と等幅のソース、その下に閲覧と同じ描画 */
function rawBlockView(context: EditorContext) {
  return RawBlock.extend({
    addNodeView() {
      return ({ node }): NodeView => {
        const dom = document.createElement('div');
        dom.className = 'doc-raw-block-view';
        const label = document.createElement('span');
        label.className = 'doc-raw-block-view__label';
        label.contentEditable = 'false';
        label.textContent = 'Markdown';
        const pre = document.createElement('pre');
        pre.className = 'doc-raw-block';
        const code = document.createElement('code');
        pre.append(code);
        const rendered = context.renderMarkdown ? preview('doc-raw-block-view__preview') : null;
        dom.append(label, pre, ...(rendered ? [rendered] : []));
        let source = node.textContent;
        let timer: ReturnType<typeof setTimeout> | undefined;
        let sequence = 0;
        const draw = async () => {
          const current = ++sequence;
          const html = await context.renderMarkdown!(source).catch(() => null);
          // 遅れて届いた古い結果で上書きしない。HTML はサーバーでサニタイズ済み（閲覧の v-html と同じ）
          if (current === sequence && rendered) rendered.innerHTML = html ?? '';
        };
        if (rendered) void draw();
        return {
          dom,
          contentDOM: code,
          update: (next) => {
            if (next.type !== node.type) return false;
            if (rendered && next.textContent !== source) {
              source = next.textContent;
              clearTimeout(timer);
              timer = setTimeout(() => void draw(), RENDER_DELAY_MS);
            }
            return true;
          },
          ignoreMutation: (mutation) =>
            insidePreview(rendered, mutation) || insidePreview(label, mutation),
          destroy: () => {
            clearTimeout(timer);
            sequence += 1;
          },
        };
      };
    },
  });
}

/** 埋め込みは閲覧と同じ `kfm-embed`（中のリンクから iframe を組む）で出す */
const EmbedView = Embed.extend({
  addNodeView() {
    return ({ node }): NodeView => {
      const dom = document.createElement('div');
      dom.className = 'doc-embed';
      dom.contentEditable = 'false';
      const element = document.createElement(KFM_EMBED_TAG);
      const link = document.createElement('a');
      const url = String(node.attrs.url);
      link.textContent = url;
      // Y の更新はサーバーが中身を見ないので、埋め込みとして通らない URL（javascript: など）はリンクにしない
      if (parseEmbed(url)) {
        link.href = url;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
      }
      element.append(link);
      dom.append(element);
      return {
        dom,
        // URL が変わったら作り直す（iframe は最初の接続で組むため）
        update: (next) => next.type === node.type && next.attrs.url === node.attrs.url,
        ignoreMutation: () => true,
      };
    };
  },
});

/**
 * メンションの札。閲覧の remark-kfm-mention と同じ class と字（`@今の名`）で出す。
 * 名前の表が替わったら（候補の取得が後から終わったときなど）描き直す
 */
function mentionView(source: MentionSource | undefined) {
  return Mention.extend({
    // 文字としてのコピー・タスクの題への流用では `@名` にする（ID を出さない）
    renderText: ({ node }) => mentionLabel(source?.lookup(String(node.attrs.id))),
    addNodeView() {
      return ({ node }): NodeView => {
        const id = String(node.attrs.id);
        const dom = document.createElement('span');
        dom.dataset.mention = '';
        dom.dataset.id = id;
        const label = document.createElement('span');
        label.className = 'koyori-mention-label';
        dom.append(label);
        const draw = () => {
          const chip = mentionChip(source?.lookup(id), id, source?.currentUserId());
          dom.className = ['doc-mention', ...mentionClassNames(chip.state, chip.self)].join(' ');
          label.textContent = chip.label;
        };
        draw();
        const unsubscribe = source?.subscribe(draw);
        return {
          dom,
          update: (next) => next.type === node.type && next.attrs.id === id,
          ignoreMutation: () => true,
          destroy: () => unsubscribe?.(),
        };
      };
    },
  });
}

/** エディタと履歴の表示に渡す拡張。`documentExtensions()` と同じスキーマ */
export function editorExtensions(context: EditorContext = {}): Extensions {
  return [
    ...documentExtensions({
      codeBlock: MermaidCodeBlock,
      image: MediaImage,
      rawBlock: rawBlockView(context),
      embed: EmbedView,
      mention: mentionView(context.mentions),
    }),
    PermalinkPreview,
    TableSelectAll,
    MarkdownClipboard,
  ];
}
