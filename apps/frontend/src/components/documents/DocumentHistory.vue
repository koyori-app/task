<script setup lang="ts">
/**
 * ドキュメントの変更履歴。左に選んだ版を編集できないエディタで出し、1 つ前の版との文字単位の
 * 差分を重ねる。右は版の一覧（先頭は「現在」）。DocumentDetail と TaskDescriptionHistory から
 * defineAsyncComponent で読む。版の取得元は使う側が渡す。
 */
import { Button } from '@koyori-app/ui-vue';
import { Trash2 } from '@lucide/vue';
import { useQuery, type QueryFunction, type QueryKey } from '@tanstack/vue-query';
import { Editor } from '@tiptap/core';
import { computed, onBeforeUnmount, ref, shallowRef, useTemplateRef, watch } from 'vue';

import { documentSchema, markdownToDoc } from '@/lib/documents/editor/markdown';
import { editorExtensions } from '@/lib/documents/editor/node-views';
import { RevisionDiff } from '@/lib/documents/editor/revision-diff';
import { KFM_CONTENT_CLASS } from '@/lib/remark-gfm/content-class';

type Revision = {
  id: string;
  /** 版の時刻（ISO 8601） */
  at: string;
  /** 書いた人の表示名。空なら出さない */
  by: string;
  /** true の行にだけ削除ボタンを出す */
  canDelete?: boolean;
};

const CURRENT = 'current';

const props = defineProps<{
  /** 新しい順 */
  revisions: Revision[];
  listError: boolean;
  /** 1 つの版（本文つき）を取る query options */
  revisionOptions: (id: string) => {
    queryKey: QueryKey;
    queryFn: QueryFunction<{ body: string }>;
  };
  /** 今の本文（「現在」の行に出す） */
  current: string;
  canRestore: boolean;
  renderMarkdown?: (markdown: string) => Promise<string | null>;
}>();

const emit = defineEmits<{ restore: [body: string]; close: []; delete: [id: string] }>();

const revisions = computed(() => props.revisions);

const selected = ref<string>(CURRENT);
const selectedIndex = computed(() =>
  selected.value === CURRENT ? -1 : revisions.value.findIndex((r) => r.id === selected.value),
);
// 選んでいた版が一覧から消えたら（削除・刈り込み）「現在」に戻す
watch(revisions, (list) => {
  if (selected.value !== CURRENT && !list.some((r) => r.id === selected.value))
    selected.value = CURRENT;
});
/** 比べる相手は 1 つ古い版。「現在」は最新の版と比べる */
const previousId = computed(() => revisions.value[selectedIndex.value + 1]?.id ?? null);

const revisionQuery = (id: () => string | null) =>
  useQuery(
    computed(() => ({
      ...props.revisionOptions(id() ?? ''),
      enabled: !!id(),
      staleTime: 60_000,
    })),
  );
const selectedQuery = revisionQuery(() => (selected.value === CURRENT ? null : selected.value));
const previousQuery = revisionQuery(() => previousId.value);

const selectedBody = computed(() =>
  selected.value === CURRENT ? props.current : (selectedQuery.data.value?.body ?? null),
);
const previousBody = computed(() =>
  previousId.value ? (previousQuery.data.value?.body ?? null) : '',
);

const container = useTemplateRef<HTMLElement>('viewer');
const viewer = shallowRef<Editor | null>(null);

watch(
  [container, selectedBody, previousBody, previousId],
  ([element, body, previous, prevId]) => {
    viewer.value?.destroy();
    viewer.value = null;
    // 前の版がまだ届いていなければ待つ（差分なしで一度描いてから描き直さない）
    if (!element || body === null || (prevId && previous === null)) return;
    viewer.value = new Editor({
      element,
      editable: false,
      extensions: [
        ...editorExtensions({ renderMarkdown: props.renderMarkdown }),
        RevisionDiff.configure({
          previous: prevId ? documentSchema().nodeFromJSON(markdownToDoc(previous ?? '')) : null,
        }),
      ],
      content: markdownToDoc(body),
      editorProps: {
        attributes: {
          class: KFM_CONTENT_CLASS,
          'aria-label': '選んだ版の本文',
          'data-revision-view': '',
        },
      },
    });
  },
  { flush: 'post' },
);

onBeforeUnmount(() => viewer.value?.destroy());

const formatter = new Intl.DateTimeFormat('ja-JP', { dateStyle: 'medium', timeStyle: 'short' });
const formatAt = (iso: string) => {
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? '' : formatter.format(date);
};

function restore() {
  if (selected.value !== CURRENT && selectedBody.value !== null)
    emit('restore', selectedBody.value);
}
</script>

<template>
  <section aria-labelledby="document-history" class="flex flex-col gap-3">
    <div class="flex items-center gap-2">
      <h2 id="document-history" class="text-base font-semibold">変更履歴</h2>
      <span class="flex-1" />
      <Button
        v-if="canRestore && selected !== CURRENT"
        variant="secondary"
        label="この版に戻す"
        :disabled="selectedBody === null"
        @click="restore"
      />
      <Button variant="tertiary" label="閉じる" @click="emit('close')" />
    </div>
    <div class="grid gap-4 md:grid-cols-[1fr_16rem]">
      <div class="min-w-0">
        <p v-if="selectedBody === null" class="text-sm text-muted-foreground">読み込み中…</p>
        <div ref="viewer" class="doc-history__viewer" />
      </div>
      <nav aria-label="版の一覧">
        <p v-if="listError" class="text-xs text-destructive">履歴を読み込めませんでした</p>
        <ul class="flex flex-col gap-1 text-sm">
          <li>
            <button
              type="button"
              :aria-current="selected === CURRENT ? 'true' : undefined"
              class="w-full rounded px-2 py-1 text-left"
              :class="selected === CURRENT ? 'bg-accent' : 'hover:bg-accent/60'"
              @click="selected = CURRENT"
            >
              現在
            </button>
          </li>
          <li v-for="revision in revisions" :key="revision.id" class="flex items-start gap-1">
            <button
              type="button"
              :aria-current="selected === revision.id ? 'true' : undefined"
              class="flex min-w-0 flex-1 flex-col rounded px-2 py-1 text-left"
              :class="selected === revision.id ? 'bg-accent' : 'hover:bg-accent/60'"
              data-revision
              @click="selected = revision.id"
            >
              <time :datetime="revision.at">{{ formatAt(revision.at) }}</time>
              <span v-if="revision.by" class="truncate text-xs text-muted-foreground">{{
                revision.by
              }}</span>
            </button>
            <Button
              v-if="revision.canDelete"
              type="button"
              variant="ghost"
              ariaLabel="この版を削除"
              data-revision-delete
              @click="emit('delete', revision.id)"
            >
              <template #icon><Trash2 class="size-4" aria-hidden="true" /></template>
            </Button>
          </li>
        </ul>
      </nav>
    </div>
  </section>
</template>

<style>
.doc-history__viewer .doc-diff-added {
  background: color-mix(in srgb, #22c55e 25%, transparent);
}

.doc-history__viewer .doc-diff-removed {
  background: color-mix(in srgb, #ef4444 22%, transparent);
  text-decoration: line-through;
}
</style>
