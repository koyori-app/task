<script setup lang="ts">
import { X } from '@lucide/vue';
import { Button, Dialog } from '@koyori-app/ui-vue';
import GlowLight from '@/components/GlowLight.vue';
import TaskDetailPane, { type TaskRefLink } from '@/components/tasks/TaskDetailPane.vue';
import {
  shouldKeepOverlayOnEscape,
  shouldKeepOverlayOnPointerDownOutside,
} from '@/components/tasks/overlay-dismiss-guard';

/**
 * タスク一覧（List・Table 表示）・カレンダー・ガントのタスク詳細。ページに重ねて出す。
 *
 * 中身は {@link TaskDetailPane}（＝ useTaskDetail + TaskDetailHub）で、
 * 器だけを差し替える。タイトルの変更はここでしかできない導線なので、詳細の機能は
 * 削らずそのまま載せる。
 */
defineProps<{
  open: boolean;
  tenantDisplayId: string;
  projectKey: string;
  /** URL と同じ seq key 形式（例: "ENG-42"） */
  taskId: string;
  /** 正の値で、読み込み後にブロック関係の欄へ送る（TaskDetailPane へ渡す） */
  focusBlockingNonce?: number;
}>();

const emit = defineEmits<{
  'update:open': [value: boolean];
  'open-task': [task: import('@/generated/api').components['schemas']['TaskResponse']];
  'open-task-ref': [ref: TaskRefLink];
}>();

// 入力途中・IME 変換中は Esc で閉じない（下書きを器ごと消さない）。
// koyori の Dialog は Esc を dialog の cancel で受けて onClose を呼ぶが、onClose に event は来ない。
// そこで keydown の既定動作を止めて cancel そのものを起こさせない（cancel を止めるだけだと、
// Chromium は操作を挟まない 2 回目の Esc の cancel を止めさせずに閉じてしまう）
function onKeydown(event: KeyboardEvent) {
  if (event.key === 'Escape' && shouldKeepOverlayOnEscape(event)) event.preventDefault();
}

// 背景の pointerdown（と止めなかった Esc）で呼ばれる。pointerdown の時点ではまだ入力欄に
// フォーカスがあるので、1 回目は入力欄の blur だけ起こし、2 回目で閉じる
function onClose() {
  if (shouldKeepOverlayOnPointerDownOutside(document.activeElement)) return;
  emit('update:open', false);
}
</script>

<template>
  <div
    class="contents [--koyori-dialog-width:80rem] [--koyori-dialog-height:calc(100vh-3rem)]"
    @keydown="onKeydown"
  >
    <!-- 見出しは詳細側が出すので、title は plain で視覚的に隠れてダイアログの名前にだけ残る -->
    <Dialog :open="open" title="タスクの詳細" plain :on-close="onClose">
      <!--
        koyori の Dialog は閉じても DOM に残る（退場アニメーションも無い）。閉じている間に
        ペインが動き続けないよう、v-if で中身を外す
      -->
      <!--
        閉じるボタンは器が描く。ペインの header は読み込み中・失敗・見つからない時には出ないので、
        そこに置くと削除済み・権限の無いタスクを開いたときに閉じる手段が Esc と背景だけになる。
        Hub の header 右端の pr-12 がこの置き場で、header の高さ（h-12）に縦位置を揃える。
        2 列の幅では右の列（器の縁まで広がる面）の見出しの行に入る。
        dialog 自体が位置指定の基準になる。明示操作なので、下書きがあっても 1 回で閉じる
      -->
      <div v-if="open" class="absolute top-0 right-2 z-10 flex h-12 items-center">
        <Button
          type="button"
          variant="ghost"
          ariaLabel="詳細を閉じる"
          title="閉じる"
          @click="emit('update:open', false)"
        >
          <template #icon><X class="size-4" /></template>
        </Button>
      </div>
      <!-- 中身の下に光を薄く敷き、開いた瞬間に 1 度だけ強める。中の面は不透明なので光は透けない -->
      <div v-if="open" class="relative isolate flex min-h-0 flex-1 flex-col">
        <GlowLight state="sheet" flare-on-mount class="opacity-50" />
        <TaskDetailPane
          :tenant-display-id="tenantDisplayId"
          :project-key="projectKey"
          :task-id="taskId"
          :focus-blocking-nonce="focusBlockingNonce"
          @close="emit('update:open', false)"
          @open-task="emit('open-task', $event)"
          @open-task-ref="emit('open-task-ref', $event)"
        />
      </div>
    </Dialog>
  </div>
</template>
