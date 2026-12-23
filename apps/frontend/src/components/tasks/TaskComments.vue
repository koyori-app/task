<script setup lang="ts">
import { ArrowLeft, AtSign, SendHorizontal } from '@lucide/vue';
import { getActivePinia } from 'pinia';
import { computed, nextTick, onBeforeUnmount, onMounted, ref, useTemplateRef, watch } from 'vue';

import CommentEditor from '@/components/tasks/CommentEditor.vue';
import TaskActivityEntry from '@/components/tasks/TaskActivityEntry.vue';
import TaskCommentItem from '@/components/tasks/TaskCommentItem.vue';
import { Button, Skeleton, Spinner } from '@koyori-app/ui-vue';
import {
  beginCommentDraftSend,
  getCommentDraft,
  isCommentDraftSending,
  setCommentDraft,
} from '@/composables/useCommentDrafts';
import { useAuthStore } from '@/stores/auth';
import { useNow } from '@/composables/useNow';
import { useProjectFileUpload } from '@/composables/useProjectFileUpload';
import type { ReactionController } from '@/composables/useReactions';
import type { CommentThread } from '@/composables/useTaskComments';
import { buildTimeline, type ActivityFilter, type ActivityLookups } from '@/lib/activity-timeline';
import type { MentionCandidate, MentionTable } from '@/lib/comment-mention';
import type { ActivityItem } from '@/lib/task-activity';

const props = defineProps<{
  /**
   * 表示中のタスク。全画面の詳細はタスクを移っても作り直されないので、
   * 移った時に前のタスクのスクロールの状態を持ち越さないために受け取る
   */
  taskId?: string;
  /**
   * 下書きの置き場をテナントとプロジェクトで分けるための ID。taskId は `ENG-42` のような
   * 表示用 ID で別テナントに同じ値があり得るので、これが無いと下書きが混ざる
   */
  tenantId?: string | null;
  projectId?: string | null;
  threads: CommentThread[];
  /** 本文の `<@利用者ID>` の印から引ける表示情報（コメント一覧 API の `mentions`） */
  mentions?: MentionTable;
  /** `@` で出す候補（担当者候補と同じ集合。通知の境と一致する） */
  mentionCandidates?: readonly MentionCandidate[];
  /** 一覧の読み込み中 */
  loading?: boolean;
  /**
   * 一覧の読み込み失敗。コメント節の中だけで倒し、ページ本体には影響させない。
   * 投稿（POST）は一覧（GET）と独立に成功しうるため、投稿フォームは出したままにする
   */
  listError?: boolean;
  /** 一覧の再試行（listError 表示の「再試行」から呼ぶ） */
  onRetry?: () => void;
  /**
   * 操作履歴。コメントと別の口で取るので、片方が落ちてももう片方は読み書きできる。
   * 取得の状態もコメントと別に持つ。
   */
  activities?: readonly ActivityItem[];
  activitiesLoading?: boolean;
  activitiesError?: boolean;
  onRetryActivities?: () => void;
  /** まだ取れていない履歴があるか */
  hasMoreActivities?: boolean;
  activitiesFetchingMore?: boolean;
  onLoadMoreActivities?: () => void;
  /** 列の見出しの絞り込み（TaskActivityFilter） */
  filter?: ActivityFilter;
  /** 履歴の ID や名前から、名前と色を引く表 */
  lookups?: ActivityLookups;
  /** ログイン中ユーザーの ID。編集ボタンの出し分けに使う（TaskCommentItem 参照） */
  currentUserId?: string | null;
  /** 見ている人がオーナーまたはテナント Admin か。他人のコメントの削除を出すかに使う（TaskCommentItem 参照） */
  isTenantAdmin?: boolean;
  /** 投稿者のプロフィール画面の URL（TaskCommentItem 参照） */
  profileHref?: (userId: string) => string;
  /** 本文の札をプロフィールへの link にするテナント（表示用 id。CommentBody 参照） */
  mentionTenant?: string;
  /** 絵文字リアクションの操作。渡さなければリアクションの UI を出さない */
  reactionController?: ReactionController;
  /** タスクの表示制限を変えられる人か（詳細の can_manage_visibility） */
  canManageVisibility?: boolean;
  /** 表示制限の変更が進行中のコメント ID */
  visibilityPendingId?: string | null;
  /** 表示制限の変更の失敗メッセージ */
  visibilityError?: string | null;
  /** コメントの表示制限の変更（useTaskComments.setCommentVisibility） */
  onSetCommentVisibility?: (commentId: string, membersOnly: boolean) => Promise<boolean>;
  /** 投稿（新規・返信共通）の進行中 */
  submitPending?: boolean;
  /** 新規投稿の失敗。新規投稿フォームの直下に出す */
  submitError?: string | null;
  /**
   * 返信の失敗。`replyErrorThreadId` のスレッドの中にだけ出す。
   *
   * 新規投稿の `submitError` と表示の文脈を分ける（片方の失敗がもう片方の
   * 入力欄の下に出ると、どちらが失敗したのか分からない）。
   */
  replyError?: string | null;
  replyErrorThreadId?: string | null;
  /** 更新リクエスト進行中のコメント ID */
  updatingCommentId?: string | null;
  /** 更新失敗のメッセージと対象コメント ID（当該コメントの中に出す） */
  updateError?: string | null;
  updateErrorCommentId?: string | null;
  /** 削除リクエスト進行中のコメント ID */
  deletingCommentId?: string | null;
  /** 削除失敗のメッセージと対象コメント ID（当該コメントの中に出す） */
  deleteError?: string | null;
  deleteErrorCommentId?: string | null;
  /**
   * 投稿の確定（useTaskComments.submitComment）。成功で true を返したら
   * 下書きを消す。失敗時は下書きを残し、submitError が拒否理由を表示する。
   */
  onSubmit: (
    body: string,
    parentCommentId?: string | null,
    membersOnly?: boolean,
  ) => Promise<boolean>;
  /** 編集の確定（useTaskComments.updateComment） */
  onUpdate: (commentId: string, body: string) => Promise<boolean>;
  /** 削除の確定（useTaskComments.deleteComment） */
  onDelete: (commentId: string) => Promise<boolean>;
  /** 返信フォームを開き直すときに前回の失敗表示を消す（useTaskComments.clearReplyError） */
  onClearReplyError?: () => void;
  /** 編集 UI の開閉で前回の失敗表示を消す（useTaskComments.clearUpdateError） */
  onClearUpdateError?: () => void;
  /** 削除確認の開閉で前回の失敗表示を消す（useTaskComments.clearDeleteError） */
  onClearDeleteError?: () => void;
}>();

/**
 * 開いているスレッドの ID。
 *
 * 参照どおり、返信は一覧の中に折りたたむのではなく列ごとスレッドへ切り替える。
 * 一覧では返信件数だけを出し、押すとその親と返信だけが並ぶ。
 */
const composer = useTemplateRef<InstanceType<typeof CommentEditor>>('composer');

const openThreadId = defineModel<string | null>('openThreadId', { default: null });
const openThread = computed(() => props.threads.find((thread) => thread.id === openThreadId.value));

/**
 * 下書きは「一覧」と「スレッドごと」に分けて持つ。
 *
 * 入力欄は一覧とスレッドで 1 つを共有するので、単一の ref だと行き来した時点で
 * 書きかけが警告なしに消える。既存スレッドを覗くだけ・返信をやめて一覧へ戻るだけの
 * 操作で起きるので、破棄の確認を出すより持ち分けるほうが素直。
 */
// pinia の無い所（Storybook など）では利用者 ID 未取得扱い（メモリだけ）にする。
const authStore = getActivePinia() ? useAuthStore() : null;
const userId = computed(() => authStore?.user?.id ?? null);
// 下書きのキー。taskId は表示用 ID で別テナントに同じ値があり得るので、テナントとプロジェクトで分ける
const draftTaskKey = computed(() =>
  [props.tenantId ?? '', props.projectId ?? '', props.taskId ?? ''].join('/'),
);
const newDraft = computed({
  get: () => getCommentDraft(userId.value, draftTaskKey.value, openThreadId.value),
  set: (value: string) =>
    setCommentDraft(userId.value, draftTaskKey.value, openThreadId.value, value),
});

// 貼り付けたファイルはプロジェクトの Drive へ上げ、本文に行として入れる
const uploadFile = useProjectFileUpload(
  () => props.tenantId,
  () => props.projectId,
);
/** 今の宛先が送信中か（下書きと同じ置き場に持つので、ペインを作り直しても効く） */
const composerSending = computed(() =>
  isCommentDraftSending(userId.value, draftTaskKey.value, openThreadId.value),
);
/** 入力欄を止めるか。今の宛先が送信中か、このペインの POST が進行中 */
const composerBusy = computed(() => !!props.submitPending || composerSending.value);

/** 入力欄が貼り付けたファイルを上げている最中か。その間は送信を止める（途中の本文を送らない） */
const composerUploading = ref(false);
// 入力欄は一覧とスレッド・タスクの間で使い回す。下書きと同じ組で分け、前の宛先への貼り付けの
// 結果が今の下書きに入らないようにする
const uploadScope = computed(() => `${draftTaskKey.value}/${openThreadId.value ?? ''}`);

// 開いていたスレッドが消えた（削除・再取得で不在）ら一覧へ戻す
watch(
  () => props.threads,
  (threads) => {
    if (openThreadId.value && !threads.some((thread) => thread.id === openThreadId.value)) {
      openThreadId.value = null;
    }
  },
);

// 絞り込みを変えたらスレッドから一覧へ戻す（スレッドの中は絞り込まない）
watch(
  () => props.filter,
  () => {
    if (openThreadId.value) backToList();
  },
);

const now = useNow();
const sections = computed(() =>
  buildTimeline({
    threads: props.threads,
    activities: props.activities ?? [],
    hasMoreActivities: props.hasMoreActivities,
    filter: props.filter,
    now: now.value,
  }),
);
const showsComments = computed(() => props.filter !== 'history');
const showsHistory = computed(() => props.filter !== 'comments');
const skeletonRows = computed(() => {
  const pending =
    Number(showsComments.value && !!props.loading) +
    Number(showsHistory.value && !!props.activitiesLoading);
  return pending === 2 ? 3 : pending;
});
const emptyMessage = computed(() => {
  if (skeletonRows.value || props.listError || props.activitiesError || sections.value.length) {
    return null;
  }
  if (props.filter === 'comments') return 'コメントはまだありません';
  if (props.filter === 'history') return '履歴はありません';
  return 'アクティビティはまだありません';
});

/**
 * 新しい物が入力欄の隣に来るので、開いた時と増えた時は下端を保つ。
 * 上へ読み進めている間は動かさず、以前の分を足した時は読んでいた位置を保つ。
 * 本文の描画は後から高さが変わるので、中身の高さの変化で合わせ直す。
 */
const feed = useTemplateRef<HTMLElement>('feed');
const feedContent = useTemplateRef<HTMLElement>('feedContent');
let pinnedToBottom = true;
let distanceFromBottom: number | null = null;

function syncScroll() {
  const el = feed.value;
  if (!el) return;
  if (distanceFromBottom !== null) {
    el.scrollTop = el.scrollHeight - distanceFromBottom;
    distanceFromBottom = null;
  } else if (pinnedToBottom) {
    el.scrollTop = el.scrollHeight;
  }
}

function onFeedScroll() {
  const el = feed.value;
  if (el) pinnedToBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
}

function loadMore() {
  const el = feed.value;
  if (el) distanceFromBottom = el.scrollHeight - el.scrollTop;
  props.onLoadMoreActivities?.();
}

watch([sections, openThread], () => void nextTick(syncScroll));
watch([() => props.filter, openThreadId], () => {
  pinnedToBottom = true;
});
watch(
  () => props.taskId,
  () => {
    pinnedToBottom = true;
    distanceFromBottom = null;
    void nextTick(syncScroll);
  },
);

let resizeObserver: ResizeObserver | undefined;
onMounted(() => {
  syncScroll();
  if (typeof ResizeObserver === 'undefined' || !feedContent.value) return;
  resizeObserver = new ResizeObserver(syncScroll);
  resizeObserver.observe(feedContent.value);
});
onBeforeUnmount(() => resizeObserver?.disconnect());

/** 新規投稿・返信をメンバーのみにするか（送信中は変えられない） */
const newMembersOnly = ref(false);
/** 入力欄はふだん 1 行にして一覧の場所を空ける。書いている間と下書きがある間は広げる */
const composerFocused = ref(false);
const composerExpanded = computed(() => composerFocused.value || !!newDraft.value.trim());

function onComposerFocusOut(event: FocusEvent) {
  const form = event.currentTarget as HTMLElement;
  if (!form.contains(event.relatedTarget as Node | null)) composerFocused.value = false;
}

/**
 * 下端の入力欄。一覧では新規コメント、スレッドを開いているときはそのスレッドへの返信。
 * 入力欄を 1 つに保つことで、書いている途中に場所を見失わない。
 */
async function submitDraft() {
  const body = newDraft.value.trim();
  if (!body || composerBusy.value || composerUploading.value) return;
  // 送信先と下書きの置き場は**開始時に固定する**。送信中も「コメント一覧へ戻る」は
  // 押せるし、スレッドが消えれば watch が一覧へ戻すので、await の後に
  // openThreadId を読み直すと別の下書きを消すことになる
  const threadId = openThreadId.value;
  // 送信中には同期で入れる。同じ tick の二度押しも止まる
  const finishSend = beginCommentDraftSend(userId.value, draftTaskKey.value, threadId);
  pinnedToBottom = true;
  let posted = false;
  try {
    posted = threadId
      ? await props.onSubmit(body, threadId, newMembersOnly.value)
      : await props.onSubmit(body, undefined, newMembersOnly.value);
    if (posted) newMembersOnly.value = false;
  } finally {
    // 送信中の解除と下書きの消去は同じ呼び出しで行う（下書きが残ったまま打てる瞬間を作らない）
    finishSend(posted);
  }
}

function setThreadVisibility(commentId: string, membersOnly: boolean): Promise<boolean> {
  return props.onSetCommentVisibility?.(commentId, membersOnly) ?? Promise.resolve(false);
}

function showThread(threadId: string) {
  props.onClearReplyError?.();
  openThreadId.value = threadId;
}

function backToList() {
  props.onClearReplyError?.();
  openThreadId.value = null;
}

async function deleteThread(threadId: string) {
  const deleted = await props.onDelete(threadId);
  // 削除済みスレッドへは返信できない（backend が 400 で弾く）ので一覧へ戻す
  if (deleted && openThreadId.value === threadId) backToList();
  return deleted;
}
</script>

<template>
  <section class="flex min-h-0 flex-1 flex-col" data-task-comments>
    <!--
      アクティビティ列にそのまま収まる形にする（枠で囲わない・見出しは列側が持つ）。
      一覧は伸びる領域として上に、入力欄は列の下端に貼り付ける。
    -->
    <!-- スレッドを開いているときは、列の頭に戻る導線を出す -->
    <div v-if="openThread" class="-mx-4 flex items-center gap-1 px-2 pb-1">
      <Button type="button" variant="ghost" ariaLabel="コメント一覧へ戻る" @click="backToList">
        <template #icon><ArrowLeft class="size-4" aria-hidden="true" /></template>
      </Button>
      <p class="min-w-0 truncate text-sm font-medium">{{ openThread.user.name }} のスレッド</p>
    </div>

    <!--
      少ないときは下端へ寄せる。justify-end は上へ溢れた分へスクロールできないブラウザーがあるので、
      中身の margin-top: auto で寄せる。
      relative は、履歴の行の sr-only（absolute）をこの列に収め、Dialog のはみ出しにしないため（TASK-615）
    -->
    <div
      ref="feed"
      class="relative -mx-4 flex min-h-0 flex-1 flex-col overflow-y-auto p-2"
      data-activity-feed
      @scroll.passive="onFeedScroll"
    >
      <div ref="feedContent" class="mt-auto flex flex-col gap-0.5">
        <!-- スレッド表示。列ごと切り替える -->
        <template v-if="openThread">
          <TaskCommentItem
            :comment="openThread"
            :current-user-id="currentUserId"
            :is-tenant-admin="isTenantAdmin"
            :mentions="mentions"
            :mention-candidates="mentionCandidates"
            :profile-href="profileHref"
            :mention-tenant="mentionTenant"
            :tenant-id="tenantId"
            :project-id="projectId"
            :reaction-controller="reactionController"
            :updating="updatingCommentId === openThread.id"
            :deleting="deletingCommentId === openThread.id"
            :update-error="updateErrorCommentId === openThread.id ? updateError : null"
            :delete-error="deleteErrorCommentId === openThread.id ? deleteError : null"
            :on-update="(body) => onUpdate(openThread!.id, body)"
            :on-delete="() => deleteThread(openThread!.id)"
            :on-clear-update-error="onClearUpdateError"
            :on-clear-delete-error="onClearDeleteError"
            :can-manage-visibility="canManageVisibility"
            :visibility-pending="visibilityPendingId === openThread.id"
            :on-set-visibility="
              (membersOnly: boolean) => setThreadVisibility(openThread!.id, membersOnly)
            "
          />

          <div v-if="openThread.replies.length" class="flex items-center gap-2 px-2 pt-2 pb-1">
            <span class="shrink-0 text-xs text-muted-foreground">
              {{ openThread.replies.length }}件の返信
            </span>
            <span class="h-px flex-1 bg-border" aria-hidden="true" />
          </div>

          <TaskCommentItem
            v-for="reply in openThread.replies"
            :key="reply.id"
            :comment="reply"
            :current-user-id="currentUserId"
            :is-tenant-admin="isTenantAdmin"
            :mentions="mentions"
            :mention-candidates="mentionCandidates"
            :profile-href="profileHref"
            :mention-tenant="mentionTenant"
            :tenant-id="tenantId"
            :project-id="projectId"
            :reaction-controller="reactionController"
            :updating="updatingCommentId === reply.id"
            :deleting="deletingCommentId === reply.id"
            :update-error="updateErrorCommentId === reply.id ? updateError : null"
            :delete-error="deleteErrorCommentId === reply.id ? deleteError : null"
            :on-update="(body) => onUpdate(reply.id, body)"
            :on-delete="() => onDelete(reply.id)"
            :on-clear-update-error="onClearUpdateError"
            :on-clear-delete-error="onClearDeleteError"
            :can-manage-visibility="canManageVisibility"
            :visibility-pending="visibilityPendingId === reply.id"
            :on-set-visibility="
              (membersOnly: boolean) => setThreadVisibility(reply.id, membersOnly)
            "
          />

          <p
            v-if="replyError && replyErrorThreadId === openThread.id"
            class="px-2 text-xs text-destructive"
          >
            {{ replyError }}
          </p>
        </template>

        <template v-else>
          <!-- 取得の失敗はそれぞれの口の分だけ倒す。読めているほうは出し続ける -->
          <div
            v-if="showsHistory && activitiesError"
            class="flex items-center justify-between gap-2 px-2 py-1"
          >
            <p class="text-xs text-destructive">履歴を読み込めませんでした</p>
            <Button
              v-if="onRetryActivities"
              type="button"
              variant="tertiary"
              label="再試行"
              @click="onRetryActivities"
            />
          </div>
          <div
            v-if="showsComments && listError"
            class="flex items-center justify-between gap-2 px-2 py-1"
          >
            <p class="text-xs text-destructive">コメントを読み込めませんでした</p>
            <Button
              v-if="onRetry"
              type="button"
              variant="tertiary"
              label="再試行"
              @click="onRetry"
            />
          </div>

          <div v-if="showsHistory && hasMoreActivities && onLoadMoreActivities" class="flex px-2">
            <Button
              type="button"
              variant="ghost"
              :disabled="activitiesFetchingMore"
              :label="activitiesFetchingMore ? '読み込み中…' : '以前のアクティビティを見る'"
              @click="loadMore"
            />
          </div>

          <section
            v-for="section in sections"
            :key="section.key"
            :aria-label="section.label"
            data-activity-section
          >
            <div class="flex items-center gap-2 px-2 pt-3 pb-1">
              <h3 class="shrink-0 text-xs font-normal text-muted-foreground">
                {{ section.label }}
              </h3>
              <span class="h-px flex-1 bg-border" aria-hidden="true" />
            </div>
            <ol class="flex flex-col gap-0.5">
              <li v-for="entry in section.entries" :key="entry.id">
                <TaskActivityEntry
                  v-if="entry.kind === 'history'"
                  :entry="entry"
                  :lookups="lookups"
                />
                <TaskCommentItem
                  v-else
                  time-only
                  :comment="entry.thread"
                  :current-user-id="currentUserId"
                  :is-tenant-admin="isTenantAdmin"
                  :mentions="mentions"
                  :mention-candidates="mentionCandidates"
                  :profile-href="profileHref"
                  :mention-tenant="mentionTenant"
                  :tenant-id="tenantId"
                  :project-id="projectId"
                  :can-manage-visibility="canManageVisibility"
                  :visibility-pending="visibilityPendingId === entry.thread.id"
                  :on-set-visibility="
                    (membersOnly: boolean) => setThreadVisibility(entry.thread.id, membersOnly)
                  "
                  :reaction-controller="reactionController"
                  :updating="updatingCommentId === entry.thread.id"
                  :deleting="deletingCommentId === entry.thread.id"
                  :update-error="updateErrorCommentId === entry.thread.id ? updateError : null"
                  :delete-error="deleteErrorCommentId === entry.thread.id ? deleteError : null"
                  :on-update="(body) => onUpdate(entry.thread.id, body)"
                  :on-delete="() => deleteThread(entry.thread.id)"
                  :on-clear-update-error="onClearUpdateError"
                  :on-clear-delete-error="onClearDeleteError"
                >
                  <!--
                    削除済みスレッドには返信できない（backend の create_comment が 400 で弾く）が、
                    既にある返信は残るので、返信があるときは開く導線を残す。ここを隠すと
                    返信がデータ上は生きているのに読むことも消すこともできなくなる。
                  -->
                  <template v-if="!entry.thread.is_deleted || entry.thread.replies.length" #footer>
                    <button
                      type="button"
                      class="-ml-1 inline-flex h-6 w-fit touch-manipulation items-center rounded-md px-1 text-xs font-medium text-link select-none hover:underline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring active:bg-(--koyori-color-surface-active)"
                      @click="showThread(entry.thread.id)"
                    >
                      {{
                        entry.thread.replies.length
                          ? `${entry.thread.replies.length}件の返信`
                          : '返信'
                      }}
                    </button>
                  </template>
                </TaskCommentItem>
              </li>
            </ol>
          </section>

          <template v-if="skeletonRows">
            <p class="sr-only" role="status">読み込み中</p>
            <div
              v-for="row in skeletonRows"
              :key="row"
              class="flex items-start gap-2 px-2 py-2"
              data-activity-skeleton
              aria-hidden="true"
            >
              <Skeleton width="24px" height="24px" radius="50%" />
              <Skeleton class="min-w-0 flex-1" :lines="2" />
            </div>
          </template>

          <p v-if="emptyMessage" class="px-2 py-1 text-sm text-muted-foreground">
            {{ emptyMessage }}
          </p>
        </template>
      </div>
    </div>

    <!-- 入力欄。下端に貼り付ける。押せない操作は置かない -->
    <p
      v-if="openThread?.is_deleted"
      class="-mx-4 mt-auto shrink-0 border-t bg-background px-4 py-3 text-sm text-muted-foreground"
    >
      削除されたコメントには返信できません
    </p>
    <form
      v-else
      class="-mx-4 mt-auto shrink-0 border-t bg-background px-4 py-3"
      @submit.prevent="submitDraft"
      @focusin="composerFocused = true"
      @focusout="onComposerFocusOut"
    >
      <div
        class="rounded-lg border border-input bg-background focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-ring"
      >
        <CommentEditor
          ref="composer"
          v-model="newDraft"
          bare
          :min-height-class="composerExpanded ? 'min-h-14' : 'min-h-9'"
          :disabled="composerBusy"
          :aria-label="openThread ? '返信を入力' : 'コメントを入力'"
          :placeholder="openThread ? '返信を入力…' : 'コメントを入力…'"
          :candidates="mentionCandidates"
          :mentions="mentions"
          :upload-file="uploadFile"
          :upload-scope="uploadScope"
          @update:uploading="composerUploading = $event"
          @submit="submitDraft"
        />
        <div v-show="composerExpanded" class="flex items-center justify-between gap-1 p-0.5">
          <div class="flex items-center gap-1">
            <Button
              type="button"
              variant="ghost"
              ariaLabel="メンション"
              :disabled="composerBusy"
              @click="composer?.openMentionPicker()"
            >
              <template #icon><AtSign class="size-4" aria-hidden="true" /></template>
            </Button>
            <label class="flex items-center gap-1 text-xs text-muted-foreground">
              <input
                v-model="newMembersOnly"
                type="checkbox"
                :disabled="composerBusy"
                aria-label="メンバーのみ"
              />
              メンバーのみ
            </label>
          </div>
          <Button
            type="submit"
            :ariaLabel="composerBusy ? '送信中' : openThread ? '返信する' : 'コメントする'"
            :disabled="composerBusy || composerUploading || !newDraft.trim()"
          >
            <template #icon>
              <Spinner v-if="composerBusy" hide-label />
              <SendHorizontal v-else class="size-4" aria-hidden="true" />
            </template>
          </Button>
        </div>
      </div>
      <!--
        新規投稿の失敗は一覧の文脈でだけ出す。入力欄は一覧とスレッドで共有なので、
        そのまま出すとスレッドを開いた瞬間「まだ送っていない返信が失敗した」ように見える。
        消さずに隠すのは、下書きと同じで一覧へ戻れば理由がまた読めるようにするため。
      -->
      <p v-if="submitError && !openThread" class="mt-1 text-xs text-destructive">
        {{ submitError }}
      </p>

      <p v-if="visibilityError" role="alert" class="pt-1 text-xs text-destructive">
        {{ visibilityError }}
      </p>
    </form>
  </section>
</template>
