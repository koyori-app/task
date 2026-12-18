<script setup lang="ts">
import TaskMatchText from './query/TaskMatchText.vue';
import TaskMatchSnippets from './query/TaskMatchSnippets.vue';
import { computed, nextTick, ref, watch } from 'vue';
import {
  PhCalendarBlank,
  PhCalendarPlus,
  PhCaretRight,
  PhChat,
  PhFlag,
  PhTag,
} from '@phosphor-icons/vue';

import { Button, Dropdown, Input, Textarea, type DropdownItem } from '@koyori-app/ui-vue';
import {
  formatDeadline,
  isoToLocalDateInput,
  localDateInputToIso,
  PRIORITY_CONFIG,
} from '@/lib/task-display';
import type { components } from '@/generated/api';
import type { TaskRowField } from '@/composables/useTaskRowMutations';
import { TASK_ROW_GRID } from '@/components/tasks/task-grouped-columns';
import TaskAssigneePicker from '@/components/tasks/TaskAssigneePicker.vue';
import LabelMark from '@/components/tasks/LabelMark.vue';
import TaskBlockMark from '@/components/tasks/TaskBlockMark.vue';
import TaskChecklistProgress from '@/components/tasks/TaskChecklistProgress.vue';
import TaskIdCopyButton from '@/components/tasks/TaskIdCopyButton.vue';
import UserAvatar from '@/components/UserAvatar.vue';
import { countChecklist } from '@/lib/task-checklist';
import { DEADLINE_ORDER_MESSAGE, softNotBeforeHard } from '@/lib/task-date';

type TaskResponse = components['schemas']['TaskResponse'];
type LabelResponse = components['schemas']['LabelResponse'];
type StatusResponse = components['schemas']['ProjectStatusResponse'];
type ProjectMember = { id: string; username: string; avatar_url?: string | null };

const props = withDefaults(
  defineProps<{
    task: TaskResponse;
    /** タスク ID（`KEY-N`）を組み立てるプロジェクトキー */
    projectKey: string;
    statuses: StatusResponse[];
    projectLabels: LabelResponse[];
    members: ProjectMember[];
    /** 担当者候補の取得状態。取得中・失敗を「候補 0 人」と混ぜない */
    membersState?: { loading?: boolean; error?: boolean; onRetry?: () => void };
    /** 更新中の項目。飛行中は同じ行の操作を止める */
    pendingField?: TaskRowField;
    error?: string;
    commentPending?: boolean;
    /** 空白部分から選ばれた行。選択後だけ展開矢印を見せる。 */
    selected?: boolean;
    expanded?: boolean;
    match?: import('@/generated/api').components['schemas']['TaskSearchMatch'];
    showSubtaskToggle?: boolean;
    /** 一覧では 1 段だけネスト表示する。 */
    depth?: 0 | 1;
    /** ブロック関係のチップを出すか（環境設定 taskListBlockMarks） */
    showBlockMarks?: boolean;
    /** コメントの追加。成功したときだけ下書きを捨てるので、成否を返してもらう */
    onComment: (body: string) => Promise<boolean>;
  }>(),
  {
    selected: false,
    expanded: false,
    showSubtaskToggle: true,
    depth: 0,
  },
);

const emit = defineEmits<{
  open: [taskId: string];
  select: [];
  'toggle:subtasks': [];
  'update:status': [statusId: string];
  'update:priority': [priority: TaskResponse['priority']];
  'update:softDeadline': [iso: string | null];
  'toggle:assignee': [userId: string, checked: boolean];
  'toggle:label': [labelId: string, checked: boolean];
  editBlocking: [];
}>();

// 表示（並び・ラベル・色・アイコン）はテーブル表示と同じ定義を使う。
// ここで別に持つと同じ優先度が 2 つの見た目で出る
const PRIORITIES = Object.keys(PRIORITY_CONFIG) as TaskResponse['priority'][];

const isBusy = computed(() => props.pendingField !== undefined);
// 完了の状態にある task は期限切れにしない（formatDeadline の注釈を参照）
const isDone = computed(
  () => props.statuses.find((status) => status.id === props.task.status_id)?.is_done_state ?? false,
);
const deadline = computed(() =>
  formatDeadline(props.task.soft_deadline, {
    done: isDone.value,
    completedAt: props.task.completed_at,
  }),
);
const assignees = computed(() => props.task.assignees.map((entry) => entry.user));
const checklist = computed(() => countChecklist(props.task.description));
// 狭い幅の 2 段目はラベルを先頭の 1 つと「+N」に畳む。全件は詳細で見る
const firstLabel = computed(() => props.task.labels[0] ?? null);
const hiddenLabelCount = computed(() => Math.max(0, props.task.labels.length - 1));
const statusColor = computed(
  () => props.statuses.find((status) => status.id === props.task.status_id)?.color ?? null,
);
const statusName = computed(
  () => props.statuses.find((status) => status.id === props.task.status_id)?.name ?? '—',
);

// ---- 期限のインライン編集 ----
const editingDeadline = ref(false);
const deadlineDraft = ref('');
const deadlineInputRef = ref<InstanceType<typeof Input> | null>(null);

async function startEditingDeadline() {
  if (isBusy.value) return;
  deadlineDraft.value = isoToLocalDateInput(props.task.soft_deadline);
  editingDeadline.value = true;
  await nextTick();
  // koyori の Input の root は枠の span なので、中の input に当てる
  (deadlineInputRef.value?.$el as HTMLElement | undefined)?.querySelector('input')?.focus();
}

/**
 * 下書きの期限が保存済みの最終期限と同じか後（サーバーが 400 で弾く）。変えていない値では止めない。
 * 下書きは送る値（localDateInputToIso）にし、最終期限は保存済みの時刻のまま比べる（詳細と同じ規則）
 */
const deadlineOrderInvalid = computed(() => {
  if (!editingDeadline.value) return false;
  const raw = deadlineDraft.value.trim();
  if (!raw || raw === isoToLocalDateInput(props.task.soft_deadline)) return false;
  return softNotBeforeHard(localDateInputToIso(raw), props.task.hard_deadline);
});

/**
 * 編集中に保存済みの期限か最終期限が変わったら（詳細のペインで直したなど）、入力欄にフォーカスが
 * 無ければ送らずに編集を閉じる。一覧が狭い間は入力欄と警告が隠れるだけで下書きは残るので、
 * 閉じないと、送っていない値が保存済みのように見える入力欄が警告なしで戻ってくる
 */
watch(
  () => [props.task.soft_deadline, props.task.hard_deadline],
  () => {
    if (!editingDeadline.value) return;
    const el = deadlineInputRef.value?.$el as HTMLElement | undefined;
    if (el?.contains(document.activeElement)) return;
    editingDeadline.value = false;
  },
);

function commitDeadline() {
  if (!editingDeadline.value) return;
  const raw = deadlineDraft.value.trim();
  const current = isoToLocalDateInput(props.task.soft_deadline);
  // 矛盾していれば送らずに編集を開いたまま警告を見せる
  if (deadlineOrderInvalid.value) return;
  editingDeadline.value = false;
  if (raw === current) return;
  // 変換は詳細画面と同じヘルパーを使う（画面ごとに時刻の寄せ方が変わらないように）
  emit('update:softDeadline', raw ? localDateInputToIso(raw) : null);
}

// ---- コメントのその場追加 ----
const commentOpen = ref(false);
const commentDraft = ref('');
const commentInputRef = ref<InstanceType<typeof Textarea> | null>(null);

async function toggleComment() {
  commentOpen.value = !commentOpen.value;
  if (!commentOpen.value) return;
  await nextTick();
  (commentInputRef.value?.$el as HTMLTextAreaElement | undefined)?.focus();
}

async function submitComment() {
  const body = commentDraft.value.trim();
  if (!body || props.commentPending) return;
  // 失敗したら下書きを残したまま欄を開けておく。閉じてから失敗を知らせても
  // 本文が戻らず、投稿できたと誤解させる
  if (!(await props.onComment(body))) return;
  commentDraft.value = '';
  commentOpen.value = false;
}

// ---- メニュー ----
const statusItems = computed<DropdownItem[]>(() =>
  props.statuses.map((status) => ({
    value: status.id,
    label: status.name,
    kind: 'radio',
    checked: status.id === props.task.status_id,
  })),
);

function hasLabel(labelId: string) {
  return props.task.labels.some((label) => label.id === labelId);
}

const labelItems = computed<DropdownItem[]>(() =>
  props.projectLabels.map((label) => ({
    value: label.id,
    label: label.name,
    kind: 'checkbox',
    checked: hasLabel(label.id),
    disabled: isBusy.value,
  })),
);

const priorityItems = computed<DropdownItem[]>(() =>
  PRIORITIES.map((value) => ({
    value,
    label: PRIORITY_CONFIG[value].label,
    kind: 'radio',
    checked: value === props.task.priority,
  })),
);

/** 既存の入力・メニュー・タイトル操作を横取りせず、行の空白だけを選択に使う。 */
function selectFromBlank(event: MouseEvent) {
  const target = event.target;
  if (!(target instanceof Element)) return;
  if (
    target.closest(
      'button, a, input, textarea, select, [role="menuitem"], [role="checkbox"], [role="radio"], [contenteditable="true"]',
    )
  ) {
    return;
  }
  emit('select');
}

function selectFromKeyboard(event: KeyboardEvent) {
  if (event.target !== event.currentTarget) return;
  if (event.key !== 'Enter' && event.key !== ' ') return;
  event.preventDefault();
  emit('select');
}
</script>

<template>
  <div class="group border-b border-border/60" :data-state="selected ? 'selected' : undefined">
    <!--
      最後の行の下の線を消すかは、行を並べる側が決める（TaskSubtaskBranch が
      last:border-b-0 を渡す）。ここに置くと、親の形で :last-child が変わったとき
      一覧の群の最後の行まで線が消える（DnD の container で包んだときに起きた）。
      根は単一の要素に保つ。渡された class は根へ付くので、註を根の外へ出して根が
      複数のノードになると、class がどこへ付くかが Vue の版と build の設定に依る。
    -->
    <div
      :class="[
        TASK_ROW_GRID,
        'transition-colors hover:bg-muted/40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring/50 focus-visible:ring-inset',
        selected && 'bg-muted/55',
      ]"
      tabindex="0"
      :aria-label="`タスク「${task.title}」を選択`"
      @click="selectFromBlank"
      @focus="emit('select')"
      @keydown="selectFromKeyboard"
    >
      <!-- 名前。タイトルの変更は詳細だけ（ここでは開く導線のみ） -->
      <div
        class="flex min-w-0 items-start gap-1 py-1 pr-2 @3xl:gap-2 @3xl:pl-2"
        :class="depth === 1 ? 'pl-4 @3xl:pl-4' : undefined"
      >
        <!--
          広い幅は矢印を丸の左に置く。狭い幅は丸の下へ積み、タイトルの幅を削らない。
          選択で矢印が出ても、丸とタイトルの位置は動かない。
          狭い幅は選択していなくても出す。2 段目まで詳細を開く的なので、空白で選択して
          矢印を出す手順が使いにくい（TASK-524）
        -->
        <div
          class="flex shrink-0 flex-col-reverse items-center @3xl:flex-row @3xl:items-start @3xl:gap-2"
        >
          <button
            v-if="showSubtaskToggle"
            type="button"
            class="grid size-6 shrink-0 @3xl:mt-1.5 place-items-center rounded transition-[background-color,opacity] duration-150 motion-reduce:transition-none"
            :class="
              selected || expanded
                ? 'bg-muted text-foreground opacity-100 hover:bg-muted-foreground/15'
                : 'text-muted-foreground @3xl:pointer-events-none @3xl:opacity-0'
            "
            :aria-label="expanded ? 'サブタスクを折りたたむ' : 'サブタスクを展開'"
            :aria-expanded="expanded"
            @click.stop="emit('toggle:subtasks')"
          >
            <PhCaretRight
              class="size-3.5 transition-transform duration-150 motion-reduce:transition-none"
              :class="expanded && 'rotate-90'"
              aria-hidden="true"
            />
          </button>
          <span v-else class="size-6 shrink-0 @max-3xl:hidden" aria-hidden="true" />

          <!-- グループがステータスなので列は持たず、名前の左の丸から変える（参照デザイン） -->
          <Dropdown
            class="shrink-0"
            top-layer
            :ariaLabel="`ステータス: ${statusName}`"
            :title="statusName"
            :disabled="isBusy"
            :icon="null"
            :items="statusItems"
            :on-select="(id: string) => emit('update:status', id)"
          >
            <template #trigger>
              <span
                class="grid size-4 place-items-center rounded-full border-2"
                :style="statusColor ? { borderColor: statusColor } : undefined"
              >
                <span
                  v-if="statusColor"
                  class="block size-1.5 rounded-full"
                  :style="{ backgroundColor: statusColor }"
                  aria-hidden="true"
                />
              </span>
            </template>
          </Dropdown>
        </div>

        <!--
          タイトルは省略せず折り返す。同じ段にラベルを並べると、縮めないラベルに押されて
          タイトルの幅が 0 になり、読めず押せもしなくなる（TASK-484）。
          狭い幅はタイトルの after をこの列（relative）いっぱいに広げ、タイトルと 2 段目の全体で
          詳細を開く（TASK-524）。包含ブロックは div なので、表の要素に頼らない。広い幅は 2 段目に
          コピーとラベルの操作があるので広げない。
          重なりの順は 2 段だけ: 的（after）は z-[1] で、位置指定を持つ子（BOT のアバターなど）より
          上に置く。的の上に出す操作は 2 段目の ID のボタンだけで、relative z-10。
          丸（ステータス）と矢印の列はこの列の外なので的に覆われない
        -->
        <div class="relative min-w-0 flex-1 py-2">
          <button
            type="button"
            class="block max-w-full text-left text-sm font-medium break-words hover:underline @max-3xl:after:absolute @max-3xl:after:inset-0 @max-3xl:after:z-[1] @max-3xl:after:content-['']"
            data-task-title-open
            @click="emit('open', task.id)"
          >
            <TaskMatchText v-if="match?.title" :segments="match.title" /><template v-else>{{
              task.title
            }}</template>
          </button>

          <!-- 広い幅の 2 段目。担当・期限・優先度は右の列にある -->
          <div class="mt-1 hidden flex-wrap items-center gap-1 @3xl:flex" data-row-labels>
            <TaskIdCopyButton class="mr-1" :project-key="projectKey" :seq-id="task.seq_id" />
            <!-- 数字は隣のタスク ID と同じ等幅にする。書体が違うと字面の高さがずれて見える -->
            <TaskChecklistProgress
              v-if="checklist"
              class="mr-1 font-mono"
              :done="checklist.done"
              :total="checklist.total"
            />
            <TaskBlockMark
              v-if="showBlockMarks"
              class="mr-1"
              :task-id="task.id"
              :seq-id="task.seq_id"
              :project-key="projectKey"
              :blockers="task.blockers"
              :blocking-count="task.blocking_count"
              @edit="emit('editBlocking')"
            />
            <span
              v-for="label in task.labels"
              :key="label.id"
              class="inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-[11px] text-muted-foreground"
            >
              <LabelMark :label="label" />
              {{ label.name }}
            </span>

            <!--
              ラベルの付け外し。行にカーソルを合わせたときだけ出す。一覧は根の中に出るので、
              開いている間（フォーカスが中にある間）も根を見せておく。
              更新中は項目だけを止める。Dropdown ごと disabled にすると一覧が閉じ、続けて選べない
            -->
            <Dropdown
              variant="ghost"
              top-layer
              class="-my-2 shrink-0 opacity-0 transition-opacity group-hover:opacity-100 focus-within:opacity-100"
              ariaLabel="ラベルを編集"
              title="ラベル"
              :items="labelItems"
              empty-message="ラベルがありません"
              :on-select="(id: string) => emit('toggle:label', id, !hasLabel(id))"
            >
              <template #icon><PhTag class="size-4" /></template>
            </Dropdown>
          </div>

          <!--
            狭い幅の 2 段目。担当・期限・優先度は小さな的で誤タップしやすいので、ここでは
            表示だけにして詳細で変える。旗と担当は右端から固定幅で並べ、行をまたいで縦に揃える
          -->
          <div
            class="mt-1 flex items-center gap-2 text-xs text-muted-foreground @3xl:hidden"
            data-row-summary
          >
            <!--
              左の群は 1 行（ID のボタンと同じ 24px）だけを見せる入れ物。1 行目に入らない要素は
              折り返して 2 行目へ回り、overflow-clip で見えなくなる。要素は丸ごと出るか出ないかの
              どちらかで、はみ出しも当たり判定も入れ物が切るので、右の固定幅の列には届かない。
              重ならないことは入れ物が守り、中の要素の縮み方では守らない。先に置いたものが残る
              （ID → 達成率 → ラベル）。hidden でなく clip にするのは、ページ内検索や scrollIntoView が
              入れ物をスクロールして、隠した 2 行目を出したまま ID の行を消さないようにするため
            -->
            <div
              class="flex h-6 min-w-0 flex-1 flex-wrap content-start items-center gap-x-1.5 overflow-clip"
              data-row-summary-left
            >
              <!--
                ID はどの幅でもコピーのボタン（TASK-524）。compact は番号を縮めず、入らないときは
                キーの側だけを省略する
              -->
              <TaskIdCopyButton
                class="relative z-10"
                compact
                :project-key="projectKey"
                :seq-id="task.seq_id"
              />
              <TaskChecklistProgress
                v-if="checklist"
                class="font-mono"
                :done="checklist.done"
                :total="checklist.total"
              />
              <!-- 的（after）より上に置き、押したら詳細ではなくブロック関係を開く -->
              <TaskBlockMark
                v-if="showBlockMarks"
                class="relative z-10"
                :task-id="task.id"
                :seq-id="task.seq_id"
                :project-key="projectKey"
                :blockers="task.blockers"
                :blocking-count="task.blocking_count"
                @edit="emit('editBlocking')"
              />
              <!-- ラベルは 1 つの塊。64px 以上残れば 1 行目に入って残りの幅まで伸び、名前を省略する -->
              <span
                v-if="firstLabel"
                class="flex min-w-0 flex-[1_1_4rem] items-center gap-1.5"
                data-row-label
              >
                <span aria-hidden="true">·</span>
                <LabelMark :label="firstLabel" />
                <span class="min-w-0 truncate">{{ firstLabel.name }}</span>
                <span v-if="hiddenLabelCount" class="shrink-0">+{{ hiddenLabelCount }}</span>
              </span>
            </div>
            <span
              class="w-16 shrink-0 truncate text-right"
              :class="deadline?.overdue && 'text-destructive'"
            >
              <template v-if="deadline"
                ><span class="sr-only">期限</span>{{ deadline.label }}</template
              >
            </span>
            <span class="flex w-12 shrink-0 items-center gap-1">
              <PhFlag
                class="size-4 shrink-0"
                :style="{ color: PRIORITY_CONFIG[task.priority].color }"
                aria-hidden="true"
              /><span class="sr-only">優先度</span>{{ PRIORITY_CONFIG[task.priority].label }}
            </span>
            <span class="flex w-10 shrink-0 items-center justify-end gap-0.5">
              <template v-if="assignees[0]">
                <span class="sr-only"
                  >担当: {{ assignees.map((user) => user.username).join('、') }}</span
                >
                <span v-if="assignees.length > 1" aria-hidden="true"
                  >+{{ assignees.length - 1 }}</span
                >
                <UserAvatar :user="assignees[0]" size="md" decorative />
              </template>
            </span>
          </div>
          <TaskMatchSnippets
            v-if="match?.snippets.length"
            :snippets="match.snippets"
            class="mt-1"
          />
        </div>
      </div>

      <!-- 担当者 -->
      <div class="hidden h-11 items-center px-2 @3xl:flex">
        <TaskAssigneePicker
          top-layer
          :members="members"
          :selected="assignees"
          :disabled="isBusy"
          :members-state="membersState"
          @toggle="(userId, checked) => emit('toggle:assignee', userId, checked)"
        />
      </div>

      <!-- 期限 -->
      <div class="hidden h-11 items-center px-2 text-sm @3xl:flex">
        <Input
          v-if="editingDeadline"
          ref="deadlineInputRef"
          type="date"
          aria-label="期限"
          :value="deadlineDraft"
          :on-value-change="(v: string) => (deadlineDraft = v)"
          :on-blur="commitDeadline"
          @keydown.enter.prevent="commitDeadline"
          @keydown.esc.prevent="editingDeadline = false"
        />
        <button
          v-else-if="deadline"
          type="button"
          class="inline-flex items-center gap-1.5 rounded px-1 py-0.5 break-keep hover:bg-muted"
          :class="deadline.overdue ? 'text-destructive' : 'text-muted-foreground'"
          :disabled="isBusy"
          @click="startEditingDeadline"
        >
          <PhCalendarBlank class="size-4" />
          {{ deadline.label }}
        </button>
        <Button
          v-else
          type="button"
          variant="ghost"
          :disabled="isBusy"
          ariaLabel="期限を設定"
          @click="startEditingDeadline"
        >
          <template #icon><PhCalendarPlus class="size-4" /></template>
        </Button>
      </div>

      <!-- 優先度。右の余白を取ると「重大」のボタンが列からはみ出し、旗が 2px ずれる -->
      <div class="hidden h-11 items-center pl-2 @3xl:flex">
        <!--
          優先度の色は旗だけに載せる。文字に載せると「中」や「高」が読めない。
          旗を先に置く。#icon は文字の後ろに出るので、文字数で旗の位置が動く
        -->
        <Dropdown
          variant="ghost"
          top-layer
          :disabled="isBusy"
          ariaLabel="優先度"
          :label="PRIORITY_CONFIG[task.priority].label"
          :icon="null"
          :items="priorityItems"
          :on-select="(value: string) => emit('update:priority', value as TaskResponse['priority'])"
        >
          <template #trigger>
            <span class="flex items-center gap-1.5 whitespace-nowrap">
              <PhFlag
                class="size-4 shrink-0"
                :style="{ color: PRIORITY_CONFIG[task.priority].color }"
                aria-hidden="true"
              />
              {{ PRIORITY_CONFIG[task.priority].label }}
            </span>
          </template>
        </Dropdown>
      </div>

      <!-- コメント。狭い幅では出さず、詳細から書く -->
      <div class="hidden h-11 items-center px-2 @3xl:flex">
        <Button type="button" variant="ghost" ariaLabel="コメントを追加" @click="toggleComment">
          <template #icon><PhChat class="size-4" /></template>
        </Button>
      </div>
    </div>

    <div v-if="commentOpen" class="flex items-start gap-2 border-t bg-muted/20 px-3 py-2">
      <Textarea
        ref="commentInputRef"
        :rows="2"
        class="flex-1"
        placeholder="コメントを追加"
        aria-label="コメント"
        :disabled="commentPending"
        :value="commentDraft"
        :on-value-change="(v: string) => (commentDraft = v)"
        @keydown.enter.meta.prevent="submitComment"
        @keydown.enter.ctrl.prevent="submitComment"
        @keydown.esc.prevent="commentOpen = false"
      />
      <div class="flex flex-col gap-1">
        <Button
          type="button"
          :disabled="commentPending || !commentDraft.trim()"
          label="送信"
          @click="submitComment"
        />
        <Button type="button" variant="ghost" label="閉じる" @click="commentOpen = false" />
      </div>
    </div>

    <!-- 期限の入力欄（広い幅の列）と同じ条件で出す。一覧が狭くなったら入力欄と一緒に隠れる -->
    <p
      v-if="deadlineOrderInvalid"
      role="alert"
      class="hidden px-3 pb-1.5 text-xs text-destructive @3xl:block"
    >
      {{ DEADLINE_ORDER_MESSAGE }}
    </p>
    <p v-if="error" class="px-3 pb-1.5 text-xs text-destructive">{{ error }}</p>
  </div>
</template>
