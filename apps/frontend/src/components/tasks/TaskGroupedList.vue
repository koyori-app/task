<script setup lang="ts">
import {
  computed,
  nextTick,
  onBeforeUnmount,
  onMounted,
  ref,
  shallowRef,
  watch,
  type Ref,
} from 'vue';
import { getActivePinia } from 'pinia';
import {
  handleNodePointerdown,
  isDragState,
  isSynthDragState,
  state as dndState,
} from '@formkit/drag-and-drop';
import { dragAndDrop } from '@formkit/drag-and-drop/vue';
import { defaultWindow, useEventListener } from '@vueuse/core';
import { canStartRowDrag, statusIdAt } from '@/components/tasks/task-grouped-dnd';
import { PhCaretDown, PhPlus } from '@phosphor-icons/vue';
import { CornerDownLeft } from '@lucide/vue';
import { PhCalendarPlus, PhFlag, PhTag } from '@phosphor-icons/vue';

import { Button, Dropdown, Input, type DropdownItem } from '@koyori-app/ui-vue';
import TaskGroupedRow from '@/components/tasks/TaskGroupedRow.vue';
import TaskListSkeleton from '@/components/tasks/TaskListSkeleton.vue';
import TaskSubtaskBranch from '@/components/tasks/TaskSubtaskBranch.vue';
import type { components } from '@/generated/api';
import type { CreateTaskInput, TaskRowField } from '@/composables/useTaskRowMutations';
import type { TaskGroup } from '@/components/tasks/task-grouped-columns';
import {
  localDateInputToIso,
  PRIORITY_CONFIG,
  type ApiPriority as TaskPriority,
} from '@/lib/task-display';
import TaskAssigneePicker from '@/components/tasks/TaskAssigneePicker.vue';
import { TASK_HEADER_GRID } from '@/components/tasks/task-grouped-columns';
import TaskListSortHeader from '@/components/tasks/TaskListSortHeader.vue';
import { usePreference } from '@/composables/useLocalSettings';
import { useAuthStore } from '@/stores/auth';
import {
  TASK_LIST_SORT_COLUMNS,
  type TaskListSortingState,
} from '@/components/tasks/task-list-sort';

type TaskResponse = components['schemas']['TaskResponse'];
type LabelResponse = components['schemas']['LabelResponse'];
type StatusResponse = components['schemas']['ProjectStatusResponse'];
type ProjectMember = { id: string; username: string; avatar_url?: string | null };

/**
 * 見出しに並べる列。行（TaskGroupedRow）の列と数を揃える。
 * ステータスはグループの見出しが表し、ID は名前の列の 2 段目にあって列を持たない。
 * どちらの並べ替えもツールバーのメニューから選べる。
 */
const TASK_HEADER_COLUMNS = TASK_LIST_SORT_COLUMNS.filter(
  (c) => c.id !== 'status' && c.id !== 'key',
);

const props = defineProps<{
  groups: TaskGroup[];
  /** タスク ID（`KEY-N`）を組み立てるプロジェクトキー */
  projectKey: string;
  tenantId: string | null | undefined;
  projectId: string | null | undefined;
  subtaskFilters?: import('@/composables/useTaskSubtasks').TaskSubtaskFilters;
  flat?: boolean;
  hideEmptyGroups?: boolean;
  projectLabels: LabelResponse[];
  members: ProjectMember[];
  /** 担当者候補の取得状態。取得中・失敗を「候補 0 人」と混ぜない */
  membersState?: { loading?: boolean; error?: boolean; onRetry?: () => void };
  statuses: StatusResponse[];
  pending: Record<string, TaskRowField | undefined>;
  errors: Record<string, string | undefined>;
  commentPendingTaskIds?: Record<string, boolean>;
  /** 追加中のグループ。二重送信を止める */
  creatingStatusIds?: Record<string, boolean>;
  /** グループごとの作成失敗。追加行の下に出す */
  createErrors?: Record<string, string | undefined>;
  /** 行からのコメント追加。成功したときだけ下書きを捨てるので成否を返してもらう */
  onComment: (task: TaskResponse, body: string) => Promise<boolean>;
  /**
   * DnD で群をまたいだときのステータス変更。保存が確定する（成否を問わない）まで待ち、
   * そのあと表示を正本から引き直すので、確定を待てる Promise を返してもらう
   */
  onMoveStatus: (task: TaskResponse, statusId: string) => Promise<unknown>;
  /** タスクの作成。同上 */
  onCreate: (input: CreateTaskInput) => Promise<boolean>;
  sorting: TaskListSortingState;
  /** 環境設定「タスク一覧でサブタスクを最初から展開する」。true なら上書きの無い親行を展開して描く */
  expandSubtasks?: boolean;
  /** 環境設定「タスク一覧にブロック関係の印を出す」 */
  showBlockMarks?: boolean;
}>();

const emit = defineEmits<{
  open: [task: TaskResponse];
  more: [statusId: string];
  'update:status': [task: TaskResponse, statusId: string];
  'update:priority': [task: TaskResponse, priority: TaskResponse['priority']];
  'update:softDeadline': [task: TaskResponse, iso: string | null];
  'toggle:assignee': [task: TaskResponse, userId: string, checked: boolean];
  'toggle:label': [task: TaskResponse, labelId: string, checked: boolean];
  'update:sorting': [sorting: TaskListSortingState];
  editBlocking: [task: TaskResponse];
}>();

// ---- 群のあいだの DnD（@formkit/drag-and-drop） ----
// 正本は親（query cache）である。lib には群ごとの鏡写しを渡す。
// 群の中の並べ替えは保存先（タスクの順序欄が API に無い）ゆえ扱わぬ。
//
// lib に任せるのは掴むところ（ドラッグ像・長押し・自動スクロール）までで、行き先と確定は
// ここで持つ。lib の transfer は行の上の dragover で即座に行を動かして確定する作りで、
// 落とせるのが行の上に限られ、通っただけの群へ保存が飛ぶ。
/** タッチで行を掴むまでの長押し時間。lib の既定（1 秒）では長すぎ、OS の長押しメニューに負ける */
const TOUCH_DRAG_LONG_PRESS_MS = 300;
const dndValues = new Map<string, Ref<TaskResponse[]>>();
const dndRegistered = new Set<string>();
/** ポインターのいる群。掴んだ行の元の群と群の外では null。強調に使う */
const dropTargetStatusId = ref<string | null>(null);
/** 落とされた群。lib の後始末が済む onDragend で確定する（取り消しでは入らない） */
let droppedStatusId: string | null = null;

function dndTasksOf(group: TaskGroup): TaskResponse[] {
  return dndValues.get(group.status.id)?.value ?? group.tasks;
}

function registerDndGroup(statusId: string, el: unknown) {
  if (!(el instanceof HTMLElement) || dndRegistered.has(statusId)) return;
  dndRegistered.add(statusId);
  const values = shallowRef<TaskResponse[]>([
    ...(props.groups.find((g) => g.status.id === statusId)?.tasks ?? []),
  ]);
  dndValues.set(statusId, values);
  dragAndDrop<TaskResponse>({
    parent: shallowRef(el),
    values,
    // 群の中の並べ替えも群をまたぐ transfer も lib では起こさない。
    sortable: false,
    dropZone: false,
    draggable: (child) => child.hasAttribute('data-dnd-task'),
    // タッチでは長押ししてから動かしたときだけ掴む。lib の既定は指が動いた瞬間に
    // 掴んで touchmove を preventDefault するので、行の上から始めたスクロールが
    // すべて drag になる（行がリストのほぼ全面を覆う）。マウスは native drag なので影響なし
    longPress: true,
    longPressDuration: TOUCH_DRAG_LONG_PRESS_MS,
    // 掴めるかは押した場所で決める。lib の既定は行の中へのフォーカスで draggable を
    // 切るが、行は tabindex を持ちボタンも並ぶので、未フォーカスの行は押した瞬間に
    // 掴めなくなり、文字の選択が始まる（ブラウザを問わない）。
    handleNodeFocus: () => {},
    handleNodeBlur: () => {},
    handleNodePointerdown: (data, state) => {
      const canDrag = canStartRowDrag(data.e.target);
      data.targetData.node.el.draggable = canDrag;
      if (canDrag) handleNodePointerdown(data, state);
    },
    onDragend: ({ draggedNode }) => {
      const statusId = droppedStatusId;
      droppedStatusId = null;
      dropTargetStatusId.value = null;
      if (statusId) moveRow(draggedNode.data.value as TaskResponse, statusId);
    },
  });
}

function trackDropTarget(el: EventTarget | null) {
  if (!isDragState(dndState)) return;
  const statusId = statusIdAt(el);
  const task = dndState.draggedNode.data.value as TaskResponse;
  // 保存中の行は status_id が古く、その群にもう居ない。動かすと行が重複するので落とし先を持たせない
  const saving = !dndValues.get(task.status_id)?.value.some((row) => row.id === task.id);
  dropTargetStatusId.value = saving || statusId === task.status_id ? null : statusId;
}

function dropOn(el: EventTarget | null) {
  trackDropTarget(el);
  droppedStatusId = dropTargetStatusId.value;
}

// 行とその親の handler が stopPropagation するので、window の capture で先に受ける。
const CAPTURE = { capture: true };
// native drag（マウス）。lib が dragenter を止めるのは行の上だけで、WebKit は止まっていない
// 要素へ入った直後に離すと drop を出さない（Chromium と Firefox は出す）。
useEventListener('dragenter', (e) => isDragState(dndState) && e.preventDefault(), CAPTURE);
useEventListener('dragover', (e) => trackDropTarget(e.target), CAPTURE);
useEventListener('drop', (e) => dropOn(e.target), CAPTURE);
// lib の pointer drag（タッチ）。指の下の要素は target に出ないので座標から引く。
useEventListener(
  'pointermove',
  (e) =>
    isSynthDragState(dndState) && trackDropTarget(document.elementFromPoint(e.clientX, e.clientY)),
  CAPTURE,
);
useEventListener(
  'pointerup',
  (e) => isSynthDragState(dndState) && dropOn(document.elementFromPoint(e.clientX, e.clientY)),
  CAPTURE,
);

function moveRow(task: TaskResponse, statusId: string) {
  const from = dndValues.get(task.status_id);
  const to = dndValues.get(statusId);
  if (from) from.value = from.value.filter((row) => row.id !== task.id);
  if (to) to.value = [...to.value, task];
  // 成否は親が表示する（行の下のエラー）。ここで reject を握らないと、
  // lib の handler から出た Promise は誰にも待たれず unhandled rejection になる。
  moveStatus(task, statusId).catch(() => {});
}

/**
 * 落とした時点で鏡写しを先に動かす。保存が失敗しても正本（props）は変わらないので
 * 下の watch は走らず、動いた行が残ってしまう。そこで確定を待ってから、成否を問わず
 * 鏡写しを正本から引き直す。成功なら再取得の済んだ姿に、失敗なら元の姿になる。
 *
 * 引き直すのは、飛行中の移動がすべて確定したときだけにする。別の行の保存が残って
 * いるうちに引き直すと、その行が再取得の前の姿へ一度戻ってから動き直す（二重に動く）。
 * nextTick を挟むのは、再取得の結果が props に届くのを待つため。
 */
let movesInFlight = 0;
/** 飛行中の移動が関わる群（移した元と先）。status id → 関わっている移動の数 */
const groupsInFlight = new Map<string, number>();

function countGroupsInFlight(statusIds: string[], delta: 1 | -1) {
  for (const id of statusIds) {
    const next = (groupsInFlight.get(id) ?? 0) + delta;
    if (next > 0) groupsInFlight.set(id, next);
    else groupsInFlight.delete(id);
  }
}

async function moveStatus(task: TaskResponse, statusId: string) {
  const touched = [task.status_id, statusId];
  movesInFlight += 1;
  countGroupsInFlight(touched, 1);
  try {
    await props.onMoveStatus(task, statusId);
  } finally {
    movesInFlight -= 1;
    countGroupsInFlight(touched, -1);
    if (movesInFlight === 0) {
      await nextTick();
      if (movesInFlight === 0) syncDndValues(props.groups);
    }
  }
}

function syncDndValues(groups: TaskGroup[]) {
  for (const g of groups) {
    const mirror = dndValues.get(g.status.id);
    if (mirror) mirror.value = [...g.tasks];
  }
}

// 飛行中の移動が関わる群は引き直さない。保存中に届いた一覧（別の群の取得や
// 再取得）は保存前の姿なので、引き直すと移した行が元の群へ戻り、確定後にまた動く。
// 関わらない群は今までどおり引き直す——止めると、保存のあいだ届いた群が空のまま残る。
// 取りこぼしは無い。最後の移動が確定したとき、moveStatus がその時点の
// props.groups で全部の群を引き直す。
watch(
  () => props.groups,
  (groups) => {
    syncDndValues(groups.filter((g) => !groupsInFlight.has(g.status.id)));
  },
);

// 折りたたみは画面内の一時状態。URL には載せない（共有したい情報ではない）
const collapsed = ref<Record<string, boolean>>({});
const selectedTaskId = ref<string | null>(null);
/** 利用者が矢印で変えた行だけを持つ上書き。無い行は expandSubtasks に従う */
const expandedTaskIds = ref<Record<string, boolean>>({});
/**
 * 枝が「取得が成功して子が 0 件」と報告した枝（true だけを持つ。暗黙の枝の矢印を閉じた見た目にする）。
 * キーは枝の実体ごとの `グループ:行`。行が別グループへ移ると、新しい枝の mount と古い枝の unmount の
 * 順序に依らず、古い枝の通知が新しい枝の記録を消さないようにする
 */
const emptyBranchIds = ref<Record<string, boolean>>({});

function toggle(statusId: string) {
  collapsed.value = { ...collapsed.value, [statusId]: !collapsed.value[statusId] };
}

function selectTask(taskId: string) {
  selectedTaskId.value = taskId;
}

/** 枝を描くか（枝の v-if に使う） */
function isBranchOpen(task: TaskResponse): boolean {
  return expandedTaskIds.value[task.id] ?? !!props.expandSubtasks;
}

/** オプションで開いた枝か（利用者が明示的に開いた枝ではない） */
function isImplicitBranch(task: TaskResponse): boolean {
  return expandedTaskIds.value[task.id] === undefined && !!props.expandSubtasks;
}

function branchKey(statusId: string, task: TaskResponse): string {
  return `${statusId}:${task.id}`;
}

/** 行の矢印に渡す見た目の展開。暗黙の枝で子が 0 件なら閉じて見せる */
function isRowExpanded(statusId: string, task: TaskResponse): boolean {
  return (
    isBranchOpen(task) &&
    !(isImplicitBranch(task) && emptyBranchIds.value[branchKey(statusId, task)])
  );
}

function toggleSubtasks(statusId: string, task: TaskResponse) {
  selectedTaskId.value = task.id;
  // 見た目で開いていれば閉じ、閉じていれば明示的に開く（空の暗黙の枝も 1 回で作成欄まで開く）
  expandedTaskIds.value = { ...expandedTaskIds.value, [task.id]: !isRowExpanded(statusId, task) };
}

function setBranchEmpty(statusId: string, task: TaskResponse, empty: boolean) {
  const key = branchKey(statusId, task);
  if (!empty) {
    if (!emptyBranchIds.value[key]) return;
    const { [key]: _removed, ...rest } = emptyBranchIds.value;
    emptyBranchIds.value = rest;
    return;
  }
  emptyBranchIds.value = { ...emptyBranchIds.value, [key]: true };
}

// ---- 暗黙の枝は、親行が画面（の近く）に入ってから mount する ----
// 自動展開を有効にすると親行ごとに子の取得が走る（100 行なら 100 本）。行がスクロール領域の
// 200px 手前まで来たものから取る。利用者が矢印で開いた枝は待たずに mount する。
// IntersectionObserver が無い環境（SSR を含む）では、mount の後に全部の枝を出す（従来どおり）
const listRoot = ref<HTMLElement | null>(null);
const isMounted = ref(false);
/** 画面に入ったことのある行（キーは branchKey）。一度入れば、スクロールで外れても枝は残す */
const seenRows = ref<Record<string, boolean>>({});
/** 見張っている行の要素 → キー。行の差し替えで外れた要素の通知は、ここに無いので捨てる */
const rowKeyOf = new Map<Element, string>();
const rowElementOf = new Map<string, Element>();
let rowObserver: IntersectionObserver | null = null;

/** 一番近いスクロール領域。無ければ viewport */
function scrollParentOf(el: HTMLElement | null): HTMLElement | null {
  for (let node = el?.parentElement ?? null; node; node = node.parentElement) {
    const { overflowY } = getComputedStyle(node);
    if (overflowY === 'auto' || overflowY === 'scroll') return node;
  }
  return null;
}

function forgetRow(key: string) {
  const el = rowElementOf.get(key);
  if (!el) return;
  rowElementOf.delete(key);
  rowKeyOf.delete(el);
  rowObserver?.unobserve(el);
}

/** 行の function ref。描き直しのたびに古い ref が null で、新しい ref が要素で呼ばれる */
function observeRow(statusId: string, task: TaskResponse, target: unknown) {
  const key = branchKey(statusId, task);
  const el = (target as { $el?: unknown } | null)?.$el;
  if (!(el instanceof Element)) {
    forgetRow(key);
    return;
  }
  if (seenRows.value[key] || rowElementOf.get(key) === el) return;
  forgetRow(key);
  rowElementOf.set(key, el);
  rowKeyOf.set(el, key);
  rowObserver?.observe(el);
}

onMounted(() => {
  isMounted.value = true;
  if (typeof IntersectionObserver === 'undefined') return;
  rowObserver = new IntersectionObserver(
    (entries) => {
      const keys = entries
        .filter((entry) => entry.isIntersecting)
        .map((entry) => rowKeyOf.get(entry.target))
        .filter((key): key is string => !!key);
      if (!keys.length) return;
      const next = { ...seenRows.value };
      for (const key of keys) {
        next[key] = true;
        forgetRow(key);
      }
      seenRows.value = next;
    },
    { root: scrollParentOf(listRoot.value), rootMargin: '200px 0px' },
  );
  for (const el of rowKeyOf.keys()) rowObserver.observe(el);
});
onBeforeUnmount(() => rowObserver?.disconnect());

// ---- 貼り付いた見出し ----
// 群と列の見出しは、上に貼り付いている間だけ面の色を敷く（常に敷くと、下端の光の上で四角く見える）。
// iPad の Safari は scroll-state のクエリを持たないので、スクロールのたびに位置で測る。
// class は Vue が描き直しで上書きするので、印は描画に使わない data 属性に付ける
const stickyScroller = shallowRef<HTMLElement | null>(null);
function updateStuck() {
  const scroller = stickyScroller.value;
  if (!scroller || !listRoot.value) return;
  const top = scroller.getBoundingClientRect().top;
  for (const head of listRoot.value.querySelectorAll<HTMLElement>('[data-sticky-head]')) {
    const offset = Number.parseFloat(getComputedStyle(head).top) || 0;
    head.toggleAttribute(
      'data-stuck',
      scroller.scrollTop > 0 && head.getBoundingClientRect().top <= top + offset + 0.5,
    );
  }
}
// スクロールする箱は画面の幅で替わる（狭い画面はページ全体、広い画面は一覧の中）。幅が変わるたびに探し直さないと、
// 古い箱の scroll を待ち続けて、貼り付いた見出しに地が付かない
function findStickyScroller() {
  stickyScroller.value = scrollParentOf(listRoot.value);
  updateStuck();
}
onMounted(findStickyScroller);
useEventListener(defaultWindow, 'resize', findStickyScroller, { passive: true });
useEventListener(stickyScroller, 'scroll', updateStuck, { passive: true });

/**
 * 枝を mount するか。閉じたグループの中では mount しない（開閉のアニメーションは外側の枠が持つ）。
 * 明示的に開いた枝はすぐ、暗黙の枝は行が画面に入ってから
 */
function shouldMountBranch(statusId: string, task: TaskResponse): boolean {
  if (!isBranchOpen(task) || collapsed.value[statusId]) return false;
  if (!isImplicitBranch(task)) return true;
  if (!rowObserver) return isMounted.value;
  return !!seenRows.value[branchKey(statusId, task)];
}

// プロジェクトが変わったら、行の記録と子の有無を捨てる
watch(
  () => [props.tenantId, props.projectId],
  () => {
    seenRows.value = {};
    emptyBranchIds.value = {};
  },
);
// 一覧から消えた行の記録を捨てる（残った行は描き直しても見張り直さない）
watch(
  () => props.groups,
  (groups) => {
    const live = new Set(
      groups.flatMap((g) => g.tasks.map((task) => branchKey(g.status.id, task))),
    );
    const kept = Object.keys(seenRows.value).filter((key) => live.has(key));
    if (kept.length === Object.keys(seenRows.value).length) return;
    seenRows.value = Object.fromEntries(kept.map((key) => [key, true]));
  },
);

// 設定を切り替えたら、利用者が個別に変えた行も含めて全行を設定に従わせる。
// 子の有無（emptyBranchIds）は枝が再マウントされず通知し直さないので残す。
// 枝が消えるとき（閉じる・行の移動）は枝が false を返して自分のキーの記録だけを消す
watch(
  () => props.expandSubtasks,
  () => {
    expandedTaskIds.value = {};
  },
);

// ---- グループ末尾からの追加 ----
// タイトルだけで作る。他の項目は作った行からそのまま触れる
const addingStatusId = ref<string | null>(null);
const draftTitle = ref('');
type InputRef = InstanceType<typeof Input>;
/**
 * v-for の内側に置いた ref は、対象が 1 つでも Vue が配列で入れる
 * （コンパイラが `ref_for` を付けるため）。追加行は同時に 1 つしか開かないので
 * 先頭を取る。素の `.$el` を読むと常に undefined でフォーカスが当たらない。
 * koyori の Input の root は枠の span なので、中の input に当てる。
 */
function focusDraft(target: InputRef | InputRef[] | null) {
  const instance = Array.isArray(target) ? target[0] : target;
  (instance?.$el as HTMLElement | undefined)?.querySelector('input')?.focus();
}

const draftInputRef = ref<InputRef | InputRef[] | null>(null);
/** 作成時にその場で決める項目。行と同じピッカーを使う */
const draftAssigneeIds = ref<string[]>([]);
const appliedDraftAssigneeIds = ref<string[]>([]);
const authStore = getActivePinia() ? useAuthStore() : null;
const assignSelfOnCreate = usePreference('assignSelfOnCreate');
const defaultDraftAssigneeIds = computed(() => {
  const userId = authStore?.user?.id;
  return assignSelfOnCreate.value && userId ? [userId] : [];
});
const draftDeadline = ref('');
const draftPriority = ref<TaskPriority | null>(null);
const draftLabelIds = ref<string[]>([]);

const draftAssignees = computed(() =>
  props.members.filter((member) => draftAssigneeIds.value.includes(member.id)),
);
const draftLabels = computed(() =>
  props.projectLabels.filter((label) => draftLabelIds.value.includes(label.id)),
);

function toggleDraftAssignee(userId: string, checked: boolean) {
  draftAssigneeIds.value = checked
    ? [...draftAssigneeIds.value, userId]
    : draftAssigneeIds.value.filter((id) => id !== userId);
}

/**
 * 候補がまだ使えないか。再取得の失敗でもキャッシュ済みの候補が残っていれば使える
 * （作成ダイアログの `membersError` と同じ判定）
 */
const draftMembersUnavailable = computed(
  () =>
    !!props.membersState?.loading || (!!props.membersState?.error && props.members.length === 0),
);

function applyDefaultDraftAssignees() {
  if (addingStatusId.value === null || draftMembersUnavailable.value) return;
  const selected = draftAssigneeIds.value;
  const applied = appliedDraftAssigneeIds.value;
  if (selected.length !== applied.length || !selected.every((id) => applied.includes(id))) return;
  const ids = defaultDraftAssigneeIds.value.filter((id) =>
    props.members.some((member) => member.id === id),
  );
  appliedDraftAssigneeIds.value = ids;
  draftAssigneeIds.value = ids;
}

watch(
  () => [props.members, draftMembersUnavailable.value, defaultDraftAssigneeIds.value] as const,
  ([members, unavailable]) => {
    if (unavailable) return;
    applyDefaultDraftAssignees();
    const known = new Set(members.map((member) => member.id));
    draftAssigneeIds.value = draftAssigneeIds.value.filter((id) => known.has(id));
  },
);

const draftPriorityItems = computed<DropdownItem[]>(() =>
  (Object.keys(PRIORITY_CONFIG) as TaskPriority[]).map((value) => ({
    value,
    label: PRIORITY_CONFIG[value].label,
    kind: 'radio',
    checked: value === draftPriority.value,
  })),
);
const draftLabelItems = computed<DropdownItem[]>(() =>
  props.projectLabels.map((label) => ({
    value: label.id,
    label: label.name,
    kind: 'checkbox',
    checked: draftLabelIds.value.includes(label.id),
  })),
);

function toggleDraftLabel(labelId: string, checked: boolean) {
  draftLabelIds.value = checked
    ? [...draftLabelIds.value, labelId]
    : draftLabelIds.value.filter((id) => id !== labelId);
}

const showDraftDeadline = ref(false);
const draftDeadlineRef = ref<InputRef | InputRef[] | null>(null);

async function openDraftDeadline() {
  showDraftDeadline.value = true;
  await nextTick();
  focusDraft(draftDeadlineRef.value);
}

/**
 * 下書きの世代。開き直し・キャンセルのたびに進める。
 *
 * 下書きは全グループで 1 組の ref を共有しているので、作成の await のあいだに
 * キャンセルされたり別のグループ（あるいは同じグループ）で書き始められたら、
 * 手元の下書きはもうその作成のものではない。世代が変わっていたら触らない。
 */
let draftGeneration = 0;

function resetDraft() {
  draftTitle.value = '';
  draftAssigneeIds.value = [];
  appliedDraftAssigneeIds.value = [];
  applyDefaultDraftAssignees();
  draftDeadline.value = '';
  draftPriority.value = null;
  draftLabelIds.value = [];
  showDraftDeadline.value = false;
}

async function startAdding(statusId: string) {
  draftGeneration += 1;
  addingStatusId.value = statusId;
  resetDraft();
  await nextTick();
  focusDraft(draftInputRef.value);
}

function cancelAdding() {
  draftGeneration += 1;
  addingStatusId.value = null;
  resetDraft();
}

async function commitAdding(statusId: string) {
  const title = draftTitle.value.trim();
  if (!title) {
    cancelAdding();
    return;
  }
  const generation = draftGeneration;
  const created = await props.onCreate({
    title,
    statusId,
    assigneeIds: draftAssigneeIds.value,
    softDeadline: draftDeadline.value ? localDateInputToIso(draftDeadline.value) : null,
    priority: draftPriority.value,
    labelIds: draftLabelIds.value,
  });
  // 失敗したら入力を残す（消すと、何が失われたのか分からないまま打ち直しになる）
  if (!created) return;
  // 待っているあいだに下書きが別のものへ入れ替わっていたら消さない
  if (draftGeneration !== generation) return;
  // 続けて足せるように入力欄は開いたままにし、中身だけ空にする
  resetDraft();
}
</script>

<template>
  <div ref="listRoot" class="@container flex flex-col">
    <!-- 行の 2 段と列の切り替えは、この根の幅で決める（task-grouped-columns.ts） -->
    <!--
      群は 1 つずつ、地（pane）より一段明るい角丸の面にする。線で区切らず、面の切れ目でどこまでがどのステータスかを示す。
      貼り付く見出しの地も、この面と同じ色にする
    -->
    <section
      v-for="group in groups.filter(
        (g) => !hideEmptyGroups || g.isLoading || g.isError || g.total > 0,
      )"
      :key="group.status.id"
      :data-dnd-status-id="group.status.id"
      class="mb-3 rounded-[20px] px-2 py-1 last:mb-0"
      :class="
        dropTargetStatusId === group.status.id
          ? 'bg-fill ring-2 ring-ring/50 ring-inset'
          : 'bg-background'
      "
    >
      <div
        class="sticky top-0 z-20 -mx-2 flex h-8 items-center gap-2 px-2 data-stuck:bg-background"
        data-sticky-head
      >
        <Button
          type="button"
          variant="ghost"
          :ariaLabel="`${group.status.name} を折りたたむ`"
          :ariaExpanded="!collapsed[group.status.id]"
          :ariaControls="`task-group-${group.status.id}`"
          class="-outline-offset-2"
          @click="toggle(group.status.id)"
        >
          <template #icon>
            <!-- 2 つのアイコンを差し替えると切り替わるだけになるので、1 つを回して見せる -->
            <PhCaretDown
              class="size-3 transition-transform duration-200 ease-out motion-reduce:transition-none"
              :class="collapsed[group.status.id] && '-rotate-90'"
            />
          </template>
        </Button>
        <!-- 名前と件数を押しても開閉する（ポインター用の広い的）。キーボードと読み上げは左のボタンが受け持つ -->
        <span
          class="inline-flex h-8 cursor-pointer items-center gap-2 pr-2"
          data-task-group-label
          @click="toggle(group.status.id)"
        >
          <span class="inline-flex items-center gap-2 text-sm font-semibold">
            <span
              v-if="group.status.color"
              class="inline-block size-2 rounded-full"
              :style="{ backgroundColor: group.status.color }"
              aria-hidden="true"
            />
            {{ group.status.name }}
          </span>
          <span class="text-xs tabular-nums text-muted-foreground">{{ group.total }}</span>
        </span>
      </div>

      <!--
        開閉のアニメーション。高さを JS で測らずに済むよう grid-rows を 0fr↔1fr で
        遷移させる（中身の高さが変わっても指定を直さなくてよい）。
      -->
      <div
        :id="`task-group-${group.status.id}`"
        class="grid transition-[grid-template-rows] duration-200 ease-out motion-reduce:transition-none"
        :class="collapsed[group.status.id] ? 'grid-rows-[0fr]' : 'grid-rows-[1fr]'"
      >
        <!--
          開閉の枠が、行の Dropdown / 担当者の一覧を切り取る。
          中の Dropdown と担当者の選択は top-layer で一覧をトップレイヤーに出す。
        -->
        <!--
          縦だけ切る（clip）。hidden にするとスクロール領域になり、中の列の見出しが貼り付かない。
          横を切ると、行の丸から広がる完了の波が欠ける。
          clip はスクロール領域を作らないので、高さと幅の下限が中身のままになる。min-h-0 が無いと 0fr でも畳まれず、
          min-w-0 が無いと、中の入力欄（縮む前の幅を持つ）に押されて行が面の右へはみ出す
        -->
        <div class="min-h-0 min-w-0 overflow-x-visible overflow-y-clip">
          <div :inert="collapsed[group.status.id] || undefined">
            <!-- 群の見出し（高さ 32px）のすぐ下に貼り付く。1px 重ねて隙間を出さない -->
            <div
              :class="[
                TASK_HEADER_GRID,
                'sticky top-[31px] z-[15] h-7 text-xs text-muted-foreground data-stuck:bg-background',
              ]"
              data-sticky-head
              data-task-column-head
            >
              <TaskListSortHeader
                v-for="column in TASK_HEADER_COLUMNS"
                :key="column.id"
                :column="column"
                :sorting="sorting"
                @update:sorting="emit('update:sorting', $event)"
              />
              <div class="px-2"></div>
            </div>

            <!-- 既定順では続きが一覧の上へ増えるので、ボタンも上に置く -->
            <div v-if="group.oldestFirst && group.hasMore" class="px-2 py-1">
              <Button
                type="button"
                variant="ghost"
                :disabled="group.isLoading"
                :label="`もっと見る（残り ${group.total - group.tasks.length} 件）`"
                @click="emit('more', group.status.id)"
              />
            </div>

            <div :ref="(el) => registerDndGroup(group.status.id, el)">
              <template v-for="task in dndTasksOf(group)" :key="task.id">
                <TaskGroupedRow
                  :ref="(el) => observeRow(group.status.id, task, el)"
                  data-dnd-task
                  :project-key="projectKey"
                  :task="task"
                  :match="group.matches?.[task.id]"
                  :show-subtask-toggle="!flat"
                  :statuses="statuses"
                  :project-labels="projectLabels"
                  :members="members"
                  :pending-field="pending[task.id]"
                  :error="errors[task.id]"
                  :comment-pending="!!commentPendingTaskIds?.[task.id]"
                  :selected="selectedTaskId === task.id"
                  :expanded="isRowExpanded(group.status.id, task)"
                  @select="selectTask(task.id)"
                  @toggle:subtasks="toggleSubtasks(group.status.id, task)"
                  @open="emit('open', task)"
                  @update:status="(statusId) => emit('update:status', task, statusId)"
                  @update:priority="(priority) => emit('update:priority', task, priority)"
                  @update:soft-deadline="(iso) => emit('update:softDeadline', task, iso)"
                  @toggle:assignee="
                    (userId, checked) => emit('toggle:assignee', task, userId, checked)
                  "
                  @toggle:label="(labelId, checked) => emit('toggle:label', task, labelId, checked)"
                  :show-block-marks="showBlockMarks"
                  @edit-blocking="emit('editBlocking', task)"
                  :members-state="membersState"
                  :on-comment="(body: string) => onComment(task, body)"
                />
                <TaskSubtaskBranch
                  v-if="!flat && shouldMountBranch(group.status.id, task)"
                  :project-key="projectKey"
                  :parent-task="task"
                  :filters="{
                    status_id: group.status.id,
                    ...subtaskFilters,
                    is_archived: false,
                  }"
                  :tenant-id="tenantId"
                  :project-id="projectId"
                  :statuses="statuses"
                  :project-labels="projectLabels"
                  :members="members"
                  :members-state="membersState"
                  :pending="pending"
                  :errors="errors"
                  :comment-pending-task-ids="commentPendingTaskIds"
                  :on-comment="onComment"
                  :implicit="isImplicitBranch(task)"
                  :show-block-marks="showBlockMarks"
                  @edit-blocking="emit('editBlocking', $event)"
                  @empty="(empty) => setBranchEmpty(group.status.id, task, empty)"
                  @collapse="expandedTaskIds = { ...expandedTaskIds, [task.id]: false }"
                  @open="emit('open', $event)"
                  @update:status="(child, statusId) => emit('update:status', child, statusId)"
                  @update:priority="(child, priority) => emit('update:priority', child, priority)"
                  @update:soft-deadline="(child, iso) => emit('update:softDeadline', child, iso)"
                  @toggle:assignee="
                    (child, userId, checked) => emit('toggle:assignee', child, userId, checked)
                  "
                  @toggle:label="
                    (child, labelId, checked) => emit('toggle:label', child, labelId, checked)
                  "
                />
              </template>
            </div>

            <!-- 任意の並びでは API 順の末尾へ続きが増えるので、ボタンも下に置く -->
            <div v-if="!group.oldestFirst && group.hasMore" class="px-2 py-1">
              <Button
                type="button"
                variant="ghost"
                :disabled="group.isLoading"
                :label="`もっと見る（残り ${group.total - group.tasks.length} 件）`"
                @click="emit('more', group.status.id)"
              />
            </div>

            <!-- 失敗したページは取り直せるようにする。導線が無いと、以降のページへ進めない -->
            <div v-if="group.isError" class="flex items-center gap-2 px-3 py-2">
              <p class="text-sm text-destructive">読み込みに失敗しました</p>
              <Button
                type="button"
                variant="tertiary"
                :disabled="group.isLoading"
                label="再試行"
                @click="group.retry()"
              />
            </div>
            <TaskListSkeleton v-else-if="group.isLoading && !group.tasks.length" :rows="2" />
            <p v-else-if="!group.tasks.length" class="px-3 py-2 text-sm text-muted-foreground">
              タスクはありません
            </p>

            <div>
              <!--
                追加中の行は、できあがるタスクの行と同じ見た目にする（参照）。
                入力欄を枠で囲うと、行の並びから浮いて別の画面のように見える。
              -->
              <div
                v-if="addingStatusId === group.status.id"
                class="flex flex-wrap items-center gap-2 px-2 py-1.5"
              >
                <span
                  class="size-5 shrink-0 rounded-full border-2 border-dashed"
                  :style="group.status.color ? { borderColor: group.status.color } : undefined"
                  aria-hidden="true"
                />
                <Input
                  ref="draftInputRef"
                  class="min-w-48 flex-1"
                  placeholder="タスク名を入力"
                  :aria-label="`${group.status.name} にタスクを追加`"
                  :disabled="!!creatingStatusIds?.[group.status.id]"
                  :value="draftTitle"
                  :on-value-change="(v: string) => (draftTitle = v)"
                  @keydown.enter.prevent="commitAdding(group.status.id)"
                  @keydown.esc.prevent="cancelAdding"
                />
                <!-- 作成時にその場で決める（後から行で直せるが、入れ直す手間を省く） -->
                <TaskAssigneePicker
                  top-layer
                  :members="members"
                  :selected="draftAssignees"
                  :members-state="membersState"
                  @toggle="toggleDraftAssignee"
                />
                <!-- 参照はアイコンだけ。日付の入力欄は押したときに出す -->
                <Input
                  v-if="showDraftDeadline"
                  ref="draftDeadlineRef"
                  type="date"
                  class="w-36"
                  aria-label="期限"
                  :value="draftDeadline"
                  :on-value-change="(v: string) => (draftDeadline = v)"
                  :on-blur="() => (showDraftDeadline = false)"
                  @keydown.esc.prevent="showDraftDeadline = false"
                />
                <Button
                  v-else
                  type="button"
                  variant="ghost"
                  :class="
                    draftDeadline
                      ? 'text-(--koyori-color-text)'
                      : 'text-(--koyori-color-text-muted)'
                  "
                  ariaLabel="期限を設定"
                  @click="openDraftDeadline"
                >
                  <template #icon><PhCalendarPlus class="size-4" aria-hidden="true" /></template>
                </Button>
                <Dropdown
                  variant="ghost"
                  top-layer
                  :class="draftPriority ? '[&>button]:text-(--priority-color)' : ''"
                  :style="
                    draftPriority
                      ? { '--priority-color': PRIORITY_CONFIG[draftPriority].color }
                      : undefined
                  "
                  :ariaLabel="
                    draftPriority ? `優先度: ${PRIORITY_CONFIG[draftPriority].label}` : '優先度'
                  "
                  :items="draftPriorityItems"
                  :on-select="(value: string) => (draftPriority = value as TaskPriority)"
                >
                  <template #icon><PhFlag class="size-4" aria-hidden="true" /></template>
                </Dropdown>
                <Dropdown
                  variant="ghost"
                  top-layer
                  :class="
                    draftLabels.length
                      ? '[&>button]:text-(--koyori-color-text)'
                      : '[&>button]:text-(--koyori-color-text-muted)'
                  "
                  :ariaLabel="draftLabels.length ? `ラベル: ${draftLabels.length}件` : 'ラベル'"
                  :items="draftLabelItems"
                  empty-message="ラベルがありません"
                  :on-select="(id: string) => toggleDraftLabel(id, !draftLabelIds.includes(id))"
                >
                  <template #icon><PhTag class="size-4" aria-hidden="true" /></template>
                </Dropdown>

                <Button type="button" variant="ghost" label="キャンセル" @click="cancelAdding" />
                <Button
                  type="button"
                  :disabled="!!creatingStatusIds?.[group.status.id] || !draftTitle.trim()"
                  label="保存"
                  @click="commitAdding(group.status.id)"
                >
                  <template #icon><CornerDownLeft class="size-3" aria-hidden="true" /></template>
                </Button>
              </div>
              <Button
                v-else
                type="button"
                variant="ghost"
                class="ml-2"
                label="タスクを追加"
                @click="startAdding(group.status.id)"
              >
                <template #icon><PhPlus class="size-3.5" /></template>
              </Button>
              <p
                v-if="createErrors?.[group.status.id]"
                class="px-2 pb-1.5 text-xs text-destructive"
              >
                {{ createErrors[group.status.id] }}
              </p>
            </div>
          </div>
        </div>
      </div>
    </section>
  </div>
</template>
