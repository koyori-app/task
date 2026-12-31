<script setup lang="ts">
/**
 * ドキュメントの共同編集のエディタ（Tiptap）。文書は渡された Y.Doc に結び、保存は
 * セッション（useDocumentCollab）が行う。DocumentDetail から defineAsyncComponent で読む。
 */
import {
  AlignCenter,
  AlignLeft,
  AlignRight,
  BetweenHorizontalEnd,
  BetweenHorizontalStart,
  BetweenVerticalEnd,
  BetweenVerticalStart,
  Bold,
  Code,
  ExternalLink,
  GripVertical,
  Heading1,
  Heading2,
  Heading3,
  Italic,
  Link,
  List,
  ListOrdered,
  ListPlus,
  ListTodo,
  MessageSquareWarning,
  Paperclip,
  SquareCode,
  SquarePlay,
  Strikethrough,
  Table,
  TextQuote,
  Trash2,
} from '@lucide/vue';
import { Button } from '@koyori-app/ui-vue';
import { type Editor, Extension, getMarkRange, type Range } from '@tiptap/core';
import { Collaboration } from '@tiptap/extension-collaboration';
import { CollaborationCaret } from '@tiptap/extension-collaboration-caret';
import DragHandle from '@tiptap/extension-drag-handle-vue-3';
import { Suggestion } from '@tiptap/suggestion';
import { EditorContent, useEditor } from '@tiptap/vue-3';
import { BubbleMenu } from '@tiptap/vue-3/menus';
import { PluginKey, type EditorState } from '@tiptap/pm/state';
import {
  type Component,
  computed,
  h,
  onBeforeUnmount,
  type Ref,
  ref,
  type ShallowRef,
  shallowRef,
  toRaw,
  useTemplateRef,
  watch,
} from 'vue';
import type { Awareness } from 'y-protocols/awareness';
import type * as Y from 'yjs';

import type { CollabUser } from '@/composables/useDocumentCollab';
import type { UploadedFile } from '@/lib/drive-upload';
import { COLLAB_FIELD } from '@/lib/documents/editor/codec';
import { RemotePointers } from '@/lib/documents/editor/collab-pointer';
import { CollabMove } from '@/lib/documents/editor/collab-move';
import { CollabSplit } from '@/lib/documents/editor/collab-split';
import { docToMarkdown, markdownToDoc } from '@/lib/documents/editor/markdown';
import { createMentionSource } from '@/lib/documents/editor/mention';
import { LinkOpen } from '@/lib/documents/editor/link-open';
import { editorExtensions } from '@/lib/documents/editor/node-views';
import { filterSlashItems, type SlashItem, slashItems } from '@/lib/documents/editor/slash-items';
import { type OutlineItem, outlineFromDoc } from '@/lib/documents/outline';
import { selectionTitleFromText } from '@/lib/documents/selection';
import {
  type DriveFileTaskLink,
  refreshTaskRefs,
  TaskRefDecorations,
} from '@/lib/documents/task-ref-chip';
import { shouldUploadPaste, uploadedFileLink } from '@/lib/paste-upload-extension';
import { classifyLink } from '@/lib/external-link';
import { KFM_CONTENT_CLASS } from '@/lib/remark-gfm/content-class';
import { openLink } from '@/composables/useExternalLinkGuard';
import UserAvatar from '@/components/UserAvatar.vue';
import { filterCandidates, type MentionCandidate } from '@/lib/comment-mention';
import { nameTableOf } from '@/lib/comment-mention-extensions';
import DocumentSlashMenu from './DocumentSlashMenu.vue';
import {
  applyEmbedChoice,
  EMBED_CHOICES,
  EmbedPaste,
  embedPasteKey,
  type EmbedChoice,
  type EmbedPasteState,
} from '@/lib/documents/editor/embed-paste';
import type { EditorView } from '@tiptap/pm/view';

const OUTLINE_DELAY_MS = 300;

const props = defineProps<{
  doc: Y.Doc;
  awareness: Awareness;
  user: CollabUser;
  disabled: boolean;
  uploadFile: ((file: File, signal: AbortSignal) => Promise<UploadedFile>) | undefined;
  /** タスク参照のリンク先のテナント（URL の表示 ID） */
  tenant: string;
  tasks: readonly DriveFileTaskLink[];
  /** ソースのブロックの描画（閲覧と同じ KFM の HTML） */
  renderMarkdown?: (markdown: string) => Promise<string | null>;
  /** `@` で出すメンションの候補（担当者候補と同じ集合） */
  mentionCandidates?: readonly MentionCandidate[];
  currentUserId?: string | null;
}>();

const emit = defineEmits<{
  'update:uploading': [uploading: boolean];
  outline: [items: OutlineItem[]];
  'create-task': [];
}>();

// ---- `/` と `@` の候補のメニュー（キー操作は同じ） ----
type MenuState<T> = {
  items: T[];
  command: (item: T) => void;
  clientRect: (() => DOMRect | null) | null;
};

/** 選択を動かすキーなら移動の向き（1 = 次、-1 = 前）、違えば 0 */
function menuStep(event: KeyboardEvent): 1 | -1 | 0 {
  if (event.key === 'ArrowDown') return 1;
  if (event.key === 'ArrowUp') return -1;
  // 変換中の Tab は IME が変換候補の移動に使う。修飾キー付きの Tab はブラウザーや OS の操作
  if (
    event.key === 'Tab' &&
    !event.isComposing &&
    !event.ctrlKey &&
    !event.metaKey &&
    !event.altKey
  )
    return event.shiftKey ? -1 : 1;
  return 0;
}

function suggestionMenu<T>(state: ShallowRef<MenuState<T> | null>, selected: Ref<number>) {
  return () => {
    let query: string | null = null;
    const show = (next: {
      query: string;
      items: T[];
      command: (item: T) => void;
      clientRect?: (() => DOMRect | null) | null;
    }) => {
      // 他の人の入力でも onUpdate は来る（項目を取り直す間は 0 件で来る）ので、
      // 打った文字が変わったときだけ先頭へ戻す
      const same = next.query === query;
      if (!same) selected.value = 0;
      else if (next.items.length > 0 && selected.value >= next.items.length) selected.value = 0;
      query = next.query;
      // 同じ文字なら項目も同じなので、取り直す間の 0 件は出さない
      const items = same && next.items.length === 0 && state.value ? state.value.items : next.items;
      state.value = {
        items,
        command: next.command,
        clientRect: next.clientRect ?? null,
      };
    };
    return {
      onStart: show,
      onUpdate: show,
      onExit: () => {
        query = null;
        state.value = null;
      },
      onKeyDown: ({ event }: { event: KeyboardEvent }) => {
        const current = state.value;
        if (!current) return false;
        const count = current.items.length;
        const step = menuStep(event);
        if (step !== 0) {
          // 選ぶ候補が無い間の Tab は、表のセルの移動やリストの字下げに渡す
          if (count === 0) return event.key !== 'Tab';
          selected.value = (selected.value + step + count) % count;
          return true;
        }
        if (event.key === 'Enter') {
          const item = current.items[selected.value];
          if (!item) return false;
          current.command(item);
          return true;
        }
        return false;
      },
    };
  };
}

/** `pos` の字が、リンクの文字のうち URL そのものの部分（貼った URL など）にあるか */
function insideBareUrl(state: EditorState, pos: number) {
  const type = state.schema.marks.link;
  if (!type) return false;
  const $pos = state.doc.resolve(pos);
  const mark = $pos.parent.childAfter($pos.parentOffset).node?.marks.find((m) => m.type === type);
  const href = mark?.attrs.href as string | undefined;
  if (!mark || !href) return false;
  const range = getMarkRange($pos, type, mark.attrs);
  if (!range) return false;
  // 同じ URL の隣り合うリンクは 1 つにまとまるので（`[資料](url)` の直後に url を貼るなど）、文字の中を探す
  const text = state.doc.textBetween(range.from, range.to);
  const offset = pos - range.from;
  for (let at = text.indexOf(href); at >= 0; at = text.indexOf(href, at + 1)) {
    if (at <= offset && offset < at + href.length) return true;
  }
  return false;
}

// 変換中の日本語入力と、コードの中では開かない。URL を貼ったときのメニューが出ている間も開かない。
// 文字が URL そのもののリンクの中の `@` や `/` は URL の一部なので、メニューを閉じた後も開かない
const allowSuggestion = ({
  editor: target,
  state,
  range,
}: {
  editor: Editor;
  state: EditorState;
  range: Range;
}) =>
  !target.view.composing &&
  !state.doc.resolve(range.from).parent.type.spec.code &&
  !embedPasteKey.getState(state) &&
  !insideBareUrl(state, range.from);

const slash = shallowRef<MenuState<SlashItem> | null>(null);
const slashSelected = ref(0);
const ALL_SLASH_ITEMS = slashItems();
const slashContext = { attachFile: () => fileInput.value?.click() };

const SlashCommand = Extension.create({
  name: 'slashCommand',
  addProseMirrorPlugins() {
    return [
      Suggestion<SlashItem, SlashItem>({
        editor: this.editor,
        char: '/',
        allow: allowSuggestion,
        items: ({ query }) => filterSlashItems(ALL_SLASH_ITEMS, query),
        command: ({ editor, range, props: item }) => item.run(editor, range, slashContext),
        render: suggestionMenu(slash, slashSelected),
      }),
    ];
  },
});

// ---- `@` のメンション ----
// 名前の引き表。候補の取得が後から終わったら、入っている札を描き直す
const mentionSource = createMentionSource();
watch(
  () => [props.mentionCandidates, props.currentUserId] as const,
  ([candidates, currentUserId]) =>
    mentionSource.set(nameTableOf(candidates ?? [], {}), currentUserId ?? null),
  { immediate: true },
);

type MentionItem = { id: string; label: string; icon: Component };
const mention = shallowRef<MenuState<MentionItem> | null>(null);
const mentionSelected = ref(0);

const MentionSuggestion = Extension.create({
  name: 'mentionSuggestion',
  addProseMirrorPlugins() {
    return [
      Suggestion<MentionItem, MentionItem>({
        editor: this.editor,
        char: '@',
        pluginKey: new PluginKey('mentionSuggestion'),
        // 英数字の直後（メールアドレスなど）では開かない
        allowedPrefixes: [' ', '\u3000', '(', '（', '「', '『'],
        allow: allowSuggestion,
        items: ({ query }) =>
          filterCandidates(props.mentionCandidates ?? [], query, 8).map((user) => ({
            id: user.id,
            label: user.username,
            icon: () => h(UserAvatar, { user, size: 'xs', decorative: true }),
          })),
        command: ({ editor: target, range, props: item }) =>
          target
            .chain()
            .focus()
            .deleteRange(range)
            .insertContent([
              { type: 'mention', attrs: { id: item.id.toLowerCase() } },
              { type: 'text', text: ' ' },
            ])
            .run(),
        render: suggestionMenu(mention, mentionSelected),
      }),
    ];
  },
});

// 読み上げる文字。同名の候補へ移っても変わるように、位置を添える
const menuSelection = computed(() => {
  // `/(@` のように両方が開いているときは、候補がある側を読む
  const [menu, index] = slash.value?.items.length
    ? [slash.value, slashSelected.value]
    : [mention.value, mentionSelected.value];
  const item = menu?.items[index];
  return menu && item ? `${item.label}（${index + 1} / ${menu.items.length}）` : '';
});

// ---- 埋め込める URL を貼ったときのメニュー ----
type EmbedMenu = {
  items: { id: EmbedChoice; label: string; icon: Component }[];
  selected: number;
  clientRect: () => DOMRect | null;
};
const embedMenu = shallowRef<EmbedMenu | null>(null);
function onEmbedPaste(state: EmbedPasteState | null, view: EditorView) {
  if (!state) {
    embedMenu.value = null;
    return;
  }
  const labels: Record<EmbedChoice, { label: string; icon: Component }> = {
    embed: { label: `${state.label} を埋め込む`, icon: SquarePlay },
    link: { label: 'リンクのまま', icon: Link },
  };
  embedMenu.value = {
    items: EMBED_CHOICES.map((id) => ({ id, ...labels[id] })),
    selected: state.selected,
    clientRect: () => {
      if (view.isDestroyed) return null;
      const { left, top, bottom } = view.coordsAtPos(
        Math.min(state.to, view.state.doc.content.size),
      );
      return new DOMRect(left, top, 0, bottom - top);
    },
  };
}

// ---- ファイルの添付 ----
const fileInput = useTemplateRef<HTMLInputElement>('fileInput');
const uploading = ref(0);
const uploadError = ref<string | null>(null);
const controllers = new Set<AbortController>();

watch(
  () => uploading.value > 0,
  (value) => emit('update:uploading', value),
);

function insertUploaded(file: UploadedFile) {
  const { url, embed } = uploadedFileLink(file);
  editor.value
    ?.chain()
    .focus()
    .insertContent(
      embed
        ? { type: 'image', attrs: { src: url, alt: file.name } }
        : { type: 'text', text: file.name, marks: [{ type: 'link', attrs: { href: url } }] },
    )
    .run();
}

async function uploadFiles(files: readonly File[]) {
  const upload = props.uploadFile;
  if (!upload || props.disabled || files.length === 0) return;
  uploadError.value = null;
  for (const file of files) {
    const controller = new AbortController();
    controllers.add(controller);
    uploading.value += 1;
    try {
      insertUploaded(await upload(file, controller.signal));
    } catch {
      if (!controller.signal.aborted) uploadError.value = `${file.name} を添付できませんでした`;
    } finally {
      controllers.delete(controller);
      uploading.value -= 1;
    }
  }
}

function onFileInput(event: Event) {
  const input = event.target as HTMLInputElement;
  const files = [...(input.files ?? [])];
  input.value = '';
  void uploadFiles(files);
}

// ---- エディタ ----
let outlineTimer: ReturnType<typeof setTimeout> | undefined;
function scheduleOutline(target: Editor) {
  clearTimeout(outlineTimer);
  outlineTimer = setTimeout(
    () => emit('outline', outlineFromDoc(target.state.doc)),
    OUTLINE_DELAY_MS,
  );
}

// 親が reactive に入れていても、Y と awareness は素の物で渡す（Proxy だと y-tiptap が型を見失う）
const doc = toRaw(props.doc);
const awareness = toRaw(props.awareness);

const editor = useEditor({
  editable: !props.disabled,
  extensions: [
    CollabSplit.configure({ awareness }),
    CollabMove,
    ...editorExtensions({ renderMarkdown: props.renderMarkdown, mentions: mentionSource }),
    Collaboration.configure({ document: doc, field: COLLAB_FIELD }),
    CollaborationCaret.configure({ provider: { awareness }, user: { ...props.user } }),
    RemotePointers.configure({ awareness }),
    TaskRefDecorations.configure({ tenant: props.tenant, tasks: () => props.tasks }),
    SlashCommand,
    MentionSuggestion,
    EmbedPaste.configure({ onChange: onEmbedPaste }),
    LinkOpen,
  ],
  editorProps: {
    attributes: {
      class: `${KFM_CONTENT_CLASS} doc-editor__content`,
      'aria-label': '本文',
      'data-document-editor': '',
    },
    handlePaste: (_view, event) => {
      if (!props.uploadFile || !shouldUploadPaste(event.clipboardData)) return false;
      void uploadFiles([...event.clipboardData!.files]);
      return true;
    },
    handleDrop: (view, event, _slice, moved) => {
      const files = [...(event.dataTransfer?.files ?? [])];
      if (moved || files.length === 0 || !props.uploadFile) return false;
      const hit = view.posAtCoords({ left: event.clientX, top: event.clientY });
      if (hit) editor.value?.commands.setTextSelection(hit.pos);
      void uploadFiles(files);
      return true;
    },
  },
  onCreate: ({ editor: created }) => emit('outline', outlineFromDoc(created.state.doc)),
  onUpdate: ({ editor: updated }) => scheduleOutline(updated),
});

watch(
  () => props.disabled,
  (disabled) => editor.value?.setEditable(!disabled),
);
watch(
  () => props.tasks,
  () => {
    if (editor.value && !editor.value.isDestroyed) refreshTaskRefs(editor.value.view);
  },
);

onBeforeUnmount(() => {
  clearTimeout(outlineTimer);
  for (const controller of controllers) controller.abort();
});

// ---- バブルメニューと表のメニュー ----
const showTextMenu = ({ editor: target, from, to }: { editor: Editor; from: number; to: number }) =>
  target.isEditable && from !== to && !target.isActive('codeBlock');
const showTableMenu = ({ editor: target }: { editor: Editor }) =>
  target.isEditable && target.isActive('table');
const showLinkMenu = ({ editor: target, from, to }: { editor: Editor; from: number; to: number }) =>
  target.isEditable && from === to && target.isActive('link');
const linkHref = (target: Editor): string => target.getAttributes('link').href ?? '';
const canOpenLink = (href: string) => classifyLink(href, location.href) !== null;

function toggleLink() {
  const target = editor.value;
  if (!target) return;
  if (target.isActive('link')) {
    target.chain().focus().unsetLink().run();
    return;
  }
  const href = window.prompt('リンクの URL')?.trim();
  if (href) target.chain().focus().setLink({ href }).run();
}

/** カーソルのあるセルの位置。見出しの行（GFM の表の先頭行）かどうかも返す */
function currentCell(target: Editor) {
  const { $from } = target.state.selection;
  for (let depth = $from.depth; depth > 2; depth -= 1) {
    const node = $from.node(depth);
    if (node.type.name === 'tableCell' || node.type.name === 'tableHeader') {
      return { depth, column: $from.index(depth - 1), headerRow: $from.index(depth - 2) === 0 };
    }
  }
  return null;
}

const inHeaderRow = () => (editor.value ? (currentCell(editor.value)?.headerRow ?? false) : false);

/** GFM の桁そろえは列ごとなので、列のセルを全部そろえる */
function alignColumn(align: 'left' | 'center' | 'right') {
  const target = editor.value;
  const cell = target && currentCell(target);
  if (!target || !cell) return;
  const { $from } = target.state.selection;
  const tableDepth = cell.depth - 2;
  const table = $from.node(tableDepth);
  const tableStart = $from.start(tableDepth);
  const tr = target.state.tr;
  table.forEach((row, rowOffset) => {
    row.forEach((node, cellOffset, index) => {
      if (index !== cell.column) return;
      tr.setNodeMarkup(tableStart + rowOffset + 1 + cellOffset, undefined, {
        ...node.attrs,
        align,
      });
    });
  });
  target.view.dispatch(tr);
  target.commands.focus();
}

// ---- 外へ出す操作 ----
function getMarkdown(): string {
  return editor.value ? docToMarkdown(editor.value.getJSON()) : '';
}

function selectionText(): string {
  const target = editor.value;
  if (!target) return '';
  const { from, to } = target.state.selection;
  return selectionTitleFromText(target.state.doc.textBetween(from, to, ' '));
}

function focus() {
  editor.value?.commands.focus();
}

function scrollTo(pos: number) {
  const target = editor.value;
  if (!target) return;
  target
    .chain()
    .setTextSelection(pos + 1)
    .focus()
    .run();
  (target.view.nodeDOM(pos) as HTMLElement | null)?.scrollIntoView?.({ block: 'start' });
}

/** 版へ戻す。文書の中身を置き換える 1 つの編集として送られ、取り消せる */
function setMarkdown(markdown: string) {
  editor.value?.commands.setContent(markdownToDoc(markdown));
}

defineExpose({ getMarkdown, focus, selectionText, scrollTo, setMarkdown });
</script>

<template>
  <div class="doc-editor flex flex-col gap-2">
    <div
      v-if="editor && !disabled"
      role="toolbar"
      aria-label="書式"
      class="sticky top-0 z-10 flex flex-wrap items-center gap-1 border-b bg-background py-1"
    >
      <Button
        v-for="level in [1, 2, 3] as const"
        :key="level"
        variant="ghost"
        :ariaLabel="`見出し ${level}`"
        :ariaPressed="editor.isActive('heading', { level }) ? 'true' : 'false'"
        @click="editor.chain().focus().toggleHeading({ level }).run()"
      >
        <template #icon>
          <Heading1 v-if="level === 1" class="size-4" />
          <Heading2 v-else-if="level === 2" class="size-4" />
          <Heading3 v-else class="size-4" />
        </template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="箇条書き"
        :ariaPressed="editor.isActive('bulletList') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleBulletList().run()"
      >
        <template #icon><List class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="番号つきリスト"
        :ariaPressed="editor.isActive('orderedList') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleOrderedList().run()"
      >
        <template #icon><ListOrdered class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="タスクリスト"
        :ariaPressed="editor.isActive('taskList') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleTaskList().run()"
      >
        <template #icon><ListTodo class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="引用"
        :ariaPressed="editor.isActive('blockquote') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleBlockquote().run()"
      >
        <template #icon><TextQuote class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="コードブロック"
        :ariaPressed="editor.isActive('codeBlock') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleCodeBlock().run()"
      >
        <template #icon><SquareCode class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="表"
        @click="editor.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run()"
      >
        <template #icon><Table class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="アラート"
        :ariaPressed="editor.isActive('kfmAlert') ? 'true' : 'false'"
        @click="
          editor.isActive('kfmAlert')
            ? editor.chain().focus().lift('kfmAlert').run()
            : editor.chain().focus().wrapIn('kfmAlert', { kind: 'note' }).run()
        "
      >
        <template #icon><MessageSquareWarning class="size-4" /></template>
      </Button>
      <Button
        v-if="uploadFile"
        variant="ghost"
        ariaLabel="ファイルを添付"
        @click="fileInput?.click()"
      >
        <template #icon><Paperclip class="size-4" /></template>
      </Button>
      <span v-if="uploading > 0" class="text-xs text-muted-foreground" role="status">
        添付中…
      </span>
      <span v-else-if="uploadError" class="text-xs text-destructive" role="alert">
        {{ uploadError }}
      </span>
    </div>

    <EditorContent :editor="editor" class="doc-editor__body" />

    <BubbleMenu
      v-if="editor"
      :editor="editor"
      plugin-key="docTextMenu"
      :should-show="showTextMenu"
      class="flex items-center gap-0.5 rounded-md border bg-popover p-1 shadow-md"
    >
      <Button
        variant="ghost"
        ariaLabel="太字"
        :ariaPressed="editor.isActive('bold') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleBold().run()"
      >
        <template #icon><Bold class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="斜体"
        :ariaPressed="editor.isActive('italic') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleItalic().run()"
      >
        <template #icon><Italic class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="取り消し線"
        :ariaPressed="editor.isActive('strike') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleStrike().run()"
      >
        <template #icon><Strikethrough class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="コード"
        :ariaPressed="editor.isActive('code') ? 'true' : 'false'"
        @click="editor.chain().focus().toggleCode().run()"
      >
        <template #icon><Code class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="リンク"
        :ariaPressed="editor.isActive('link') ? 'true' : 'false'"
        @click="toggleLink"
      >
        <template #icon><Link class="size-4" /></template>
      </Button>
      <Button variant="ghost" label="タスクを作成" @click="emit('create-task')">
        <template #icon><ListPlus class="size-4" /></template>
      </Button>
    </BubbleMenu>

    <BubbleMenu
      v-if="editor"
      :editor="editor"
      plugin-key="docLinkMenu"
      :should-show="showLinkMenu"
      class="flex items-center gap-0.5 rounded-md border bg-popover p-1 shadow-md"
      data-link-menu
    >
      <span class="max-w-xs truncate px-1 text-xs" :title="linkHref(editor)">
        {{ linkHref(editor) }}
      </span>
      <Button
        variant="ghost"
        ariaLabel="リンクを開く"
        :disabled="!canOpenLink(linkHref(editor))"
        @click="openLink(linkHref(editor))"
      >
        <template #icon><ExternalLink class="size-4" /></template>
      </Button>
    </BubbleMenu>

    <BubbleMenu
      v-if="editor"
      :editor="editor"
      plugin-key="docTableMenu"
      :should-show="showTableMenu"
      :options="{ placement: 'bottom' }"
      class="flex flex-wrap items-center gap-0.5 rounded-md border bg-popover p-1 shadow-md"
      data-table-menu
    >
      <Button
        variant="ghost"
        ariaLabel="上に行を足す"
        :disabled="inHeaderRow()"
        @click="editor.chain().focus().addRowBefore().run()"
      >
        <template #icon><BetweenHorizontalStart class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="下に行を足す"
        @click="editor.chain().focus().addRowAfter().run()"
      >
        <template #icon><BetweenHorizontalEnd class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="左に列を足す"
        @click="editor.chain().focus().addColumnBefore().run()"
      >
        <template #icon><BetweenVerticalStart class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        ariaLabel="右に列を足す"
        @click="editor.chain().focus().addColumnAfter().run()"
      >
        <template #icon><BetweenVerticalEnd class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        label="行を消す"
        :disabled="inHeaderRow()"
        @click="editor.chain().focus().deleteRow().run()"
      />
      <Button
        variant="ghost"
        label="列を消す"
        @click="editor.chain().focus().deleteColumn().run()"
      />
      <Button variant="ghost" ariaLabel="左にそろえる" @click="alignColumn('left')">
        <template #icon><AlignLeft class="size-4" /></template>
      </Button>
      <Button variant="ghost" ariaLabel="中央にそろえる" @click="alignColumn('center')">
        <template #icon><AlignCenter class="size-4" /></template>
      </Button>
      <Button variant="ghost" ariaLabel="右にそろえる" @click="alignColumn('right')">
        <template #icon><AlignRight class="size-4" /></template>
      </Button>
      <Button
        variant="ghost"
        tone="danger"
        ariaLabel="表を消す"
        @click="editor.chain().focus().deleteTable().run()"
      >
        <template #icon><Trash2 class="size-4" /></template>
      </Button>
    </BubbleMenu>

    <DragHandle v-if="editor && !disabled" :editor="editor" class="doc-editor__drag-handle">
      <GripVertical class="size-4" aria-hidden="true" />
    </DragHandle>

    <!-- フォーカスは本文に残るので、選んでいる候補を読み上げに伝える -->
    <p class="sr-only" aria-live="polite" data-menu-selection>
      {{ menuSelection }}
    </p>

    <DocumentSlashMenu
      v-if="slash"
      :items="slash.items"
      :selected="slashSelected"
      :client-rect="slash.clientRect"
      @select="slash.command($event)"
    />

    <DocumentSlashMenu
      v-if="mention"
      :items="mention.items"
      :selected="mentionSelected"
      :client-rect="mention.clientRect"
      label="メンションする人"
      @select="mention.command($event)"
    />

    <DocumentSlashMenu
      v-if="embedMenu && editor"
      :items="embedMenu.items"
      :selected="embedMenu.selected"
      :client-rect="embedMenu.clientRect"
      label="貼り付けた URL の出し方"
      @select="applyEmbedChoice(editor.view, $event.id)"
    />

    <input ref="fileInput" type="file" multiple hidden @change="onFileInput" />
  </div>
</template>

<style>
.doc-editor__content {
  min-height: 12rem;
  outline: none;
}

/* タスクリスト。Tiptap は li の中に label（チェックボックス）と div（本文）を並べるので、横並びにして黒丸を消す */
.doc-editor__content ul[data-type='taskList'] {
  padding-left: 0;
}
.doc-editor__content ul[data-type='taskList'] > li {
  display: flex;
  align-items: flex-start;
  gap: 0.5em;
  list-style: none;
}
.doc-editor__content ul[data-type='taskList'] > li > label {
  display: flex;
  flex: none;
  align-items: center;
  height: 1lh;
  user-select: none;
}
.doc-editor__content ul[data-type='taskList'] > li > label input {
  margin: 0;
  cursor: pointer;
}
.doc-editor__content ul[data-type='taskList'] > li > div {
  flex: 1;
  min-width: 0;
}
.doc-editor__content ul[data-type='taskList'] > li > div > :first-child {
  margin-top: 0;
}

.doc-editor__content .collaboration-carets__caret {
  position: relative;
  margin-inline: -1px;
  border-inline: 1px solid;
  pointer-events: none;
  word-break: normal;
}

.doc-editor__content .collaboration-carets__label {
  position: absolute;
  top: -1.4em;
  left: -1px;
  padding: 0 0.25rem;
  border-radius: 3px 3px 3px 0;
  color: #fff;
  font-size: 0.75rem;
  font-weight: 600;
  line-height: normal;
  white-space: nowrap;
  user-select: none;
}

.doc-editor__body {
  position: relative;
}

/* 表のセルの選択（CellSelection）。ProseMirror は選択を描かず、このクラスだけを付ける。
   文字の選択と同じ系統の色にする（墨の配色のアクセントは灰色で、暗い地では見分けられない） */
.doc-editor__content .selectedCell {
  background: color-mix(in srgb, Highlight 40%, transparent);
}

.doc-editor__content a.doc-task-ref {
  cursor: pointer;
}

.doc-embed {
  margin: 0.5rem 0;
  border-radius: 0.375rem;
}

.doc-embed.ProseMirror-selectednode {
  outline: 2px solid var(--ring);
  outline-offset: 2px;
}

.doc-task-ref-proxy {
  position: absolute;
  pointer-events: none;
}

.doc-remote-pointers {
  position: absolute;
  inset: 0;
  overflow: visible;
  pointer-events: none;
}

.doc-remote-pointer {
  --pointer-color: #3b82f6;
  position: absolute;
  top: 0;
  left: 0;
  color: var(--pointer-color);
  /* 送る間隔（collab-pointer の SEND_INTERVAL_MS）と同じ長さで補う */
  transition: transform 250ms linear;
  user-select: none;
}

.doc-remote-pointer svg {
  display: block;
}

.doc-remote-pointer__name {
  position: absolute;
  top: 16px;
  left: 10px;
  padding: 0 0.25rem;
  border-radius: 3px;
  background: var(--pointer-color);
  color: #fff;
  font-size: 0.7rem;
  line-height: 1.4;
  white-space: nowrap;
}

@media (prefers-reduced-motion: reduce) {
  .doc-remote-pointer {
    transition: none;
  }
}

.doc-editor__drag-handle {
  display: flex;
  align-items: center;
  cursor: grab;
  color: var(--muted-foreground, #888);
}

.doc-code-block__diagram,
.doc-permalink-preview,
.doc-raw-block-view__preview {
  user-select: none;
}

.doc-raw-block-view {
  position: relative;
}

.doc-raw-block-view__label {
  font-size: 0.7rem;
  color: var(--muted-foreground, #888);
}

.doc-raw-block {
  font-family: var(--font-mono, monospace);
  white-space: pre-wrap;
}

/*
 * コードブロック。上の帯（左にファイル名、右にコピー・折り返し・言語）は、マウスを乗せたときと
 * カーソルがブロックにあるときだけ出す。帯は場所を取ったまま隠すので、出し入れで本文は動かない
 */
.doc-code-block {
  --doc-code-font: ui-monospace, SFMono-Regular, 'SF Mono', Menlo, Consolas, monospace;
  margin: 0.25rem 0 1rem;
}

.doc-code-block__header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 0.5rem;
  min-height: 2.25rem;
  margin-bottom: 0.375rem;
}

.doc-code-block__tools {
  display: flex;
  align-items: stretch;
  overflow: hidden;
  border: 1px solid var(--border);
  border-radius: 0.375rem;
  background: var(--card);
  visibility: hidden;
  opacity: 0;
  transition: opacity 120ms ease;
}

.doc-code-block:hover .doc-code-block__tools,
.doc-code-block.is-active .doc-code-block__tools,
.doc-code-block__header:has(:focus-visible) .doc-code-block__tools {
  visibility: visible;
  opacity: 1;
}

.doc-code-block__tool,
.doc-code-block__language {
  border: 0;
  background: transparent;
  color: var(--muted-foreground);
  font-size: 0.875rem;
}

.doc-code-block__tool {
  display: grid;
  place-items: center;
  width: 2.25rem;
  border-right: 1px solid var(--border);
  cursor: pointer;
}

.doc-code-block__language {
  padding: 0 0.5rem 0 0.75rem;
  cursor: pointer;
}

.doc-code-block__tool:hover,
.doc-code-block__language:hover:not(:disabled),
.doc-code-block__tool[aria-pressed='true'] {
  background: var(--muted);
  color: var(--foreground);
}

.doc-code-block__tool:focus-visible,
.doc-code-block__language:focus-visible {
  outline: 2px solid var(--ring);
  outline-offset: -2px;
}

/* ファイル名は書いてあれば常に出し、空なら帯を出しているときだけ入力欄を見せる */
.doc-code-block__title {
  flex: 1;
  min-width: 0;
  max-width: 24rem;
  padding: 0.125rem 0.375rem;
  border: 1px solid transparent;
  border-radius: 0.25rem;
  background: transparent;
  color: var(--muted-foreground);
  font-family: var(--doc-code-font);
  font-size: 0.8125rem;
}

.doc-code-block__title:placeholder-shown {
  visibility: hidden;
}

.doc-code-block:hover .doc-code-block__title,
.doc-code-block.is-active .doc-code-block__title,
.doc-code-block__title:focus {
  visibility: visible;
}

.doc-code-block__title:hover:not(:disabled),
.doc-code-block__title:focus-visible {
  border-color: var(--border);
  outline: none;
  color: var(--foreground);
}

.doc-code-block__body {
  display: flex;
  overflow: hidden;
  border: 1px solid var(--border);
  border-radius: 0.375rem;
  background: var(--card);
  font-family: var(--doc-code-font);
  font-size: 0.875rem;
  line-height: 1.6;
}

/* ProseMirror の既定（編集できない要素は white-space: normal）に勝つよう属性まで指す */
.doc-code-block__body > .doc-code-block__gutter[contenteditable] {
  flex: none;
  min-width: 2.5rem;
  padding: 0.75rem 0.5rem 0.75rem 0.75rem;
  color: var(--muted-foreground);
  text-align: right;
  white-space: pre;
  user-select: none;
  opacity: 0.6;
}

.doc-code-block.is-wrapped .doc-code-block__body > .doc-code-block__gutter[contenteditable] {
  display: none;
}

.doc-code-block__body > pre {
  flex: 1;
  min-width: 0;
  margin: 0;
  padding: 0.75rem 0.75rem 0.75rem 0.25rem;
  overflow-x: auto;
  font: inherit;
}

.doc-code-block.is-wrapped .doc-code-block__body > pre {
  padding-left: 0.75rem;
  white-space: pre-wrap;
  overflow-wrap: anywhere;
}

/* lowlight（highlight.js の class）の配色。編集中のコードブロックだけで使う */
.doc-code-block .hljs-comment,
.doc-code-block .hljs-quote {
  color: #6a737d;
}
.doc-code-block .hljs-keyword,
.doc-code-block .hljs-selector-tag,
.doc-code-block .hljs-built_in {
  color: #d73a49;
}
.doc-code-block .hljs-string,
.doc-code-block .hljs-attr,
.doc-code-block .hljs-regexp {
  color: #032f62;
}
.doc-code-block .hljs-number,
.doc-code-block .hljs-literal,
.doc-code-block .hljs-variable {
  color: #005cc5;
}
.doc-code-block .hljs-title,
.doc-code-block .hljs-section,
.doc-code-block .hljs-type {
  color: #6f42c1;
}
:root:not([data-theme='light']) .doc-code-block .hljs-comment,
:root:not([data-theme='light']) .doc-code-block .hljs-quote {
  color: #8b949e;
}
:root:not([data-theme='light']) .doc-code-block .hljs-keyword,
:root:not([data-theme='light']) .doc-code-block .hljs-selector-tag,
:root:not([data-theme='light']) .doc-code-block .hljs-built_in {
  color: #ff7b72;
}
:root:not([data-theme='light']) .doc-code-block .hljs-string,
:root:not([data-theme='light']) .doc-code-block .hljs-attr,
:root:not([data-theme='light']) .doc-code-block .hljs-regexp {
  color: #a5d6ff;
}
:root:not([data-theme='light']) .doc-code-block .hljs-number,
:root:not([data-theme='light']) .doc-code-block .hljs-literal,
:root:not([data-theme='light']) .doc-code-block .hljs-variable {
  color: #79c0ff;
}
:root:not([data-theme='light']) .doc-code-block .hljs-title,
:root:not([data-theme='light']) .doc-code-block .hljs-section,
:root:not([data-theme='light']) .doc-code-block .hljs-type {
  color: #d2a8ff;
}
</style>
