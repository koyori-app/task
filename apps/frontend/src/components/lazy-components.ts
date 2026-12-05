import { defineAsyncComponent, type Component } from 'vue';

/**
 * 開くまで読まない部品（閉じている詳細・ダイアログ・オーバーレイと、編集に入るまで要らない
 * CodeMirror 一式の編集器）。一覧・ガント・カレンダー・閲覧画面の初期 JS から外す。
 */
export const LazyTaskDetailPane = defineAsyncComponent(
  () => import('@/components/tasks/TaskDetailPane.vue'),
);
export const LazyTaskDetailOverlay = defineAsyncComponent(
  () => import('@/components/tasks/TaskDetailOverlay.vue'),
);
export const LazyCreateTaskDialog = defineAsyncComponent(
  () => import('@/components/tasks/CreateTaskDialog.vue'),
);
export const LazyMarkdownEditor = defineAsyncComponent(
  () => import('@/components/markdown/MarkdownEditor.vue'),
);

/** 先に読み込んでおく。読み込み済みの部品は、開いたその描画で同期に出る（試験もこれで待たずに済む） */
export function preloadLazyComponents(...components: Component[]) {
  return Promise.all(
    components.map(
      (component) =>
        (component as { __asyncLoader?: () => Promise<unknown> }).__asyncLoader?.() ??
        Promise.resolve(),
    ),
  );
}
