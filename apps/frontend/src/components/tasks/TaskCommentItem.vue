<script setup lang="ts">
import { Ellipsis, Loader2 } from '@lucide/vue';
import { computed, nextTick, ref } from 'vue';

import { Alert, Button, Dropdown } from '@koyori-app/ui-vue';
import CommentBody from '@/components/tasks/CommentBody.vue';
import CommentEditor from '@/components/tasks/CommentEditor.vue';
import ReactionAddButton from '@/components/reactions/ReactionAddButton.vue';
import ReactionBar from '@/components/reactions/ReactionBar.vue';
import UserAvatar from '@/components/UserAvatar.vue';
import { timelineDateTime, timelineTime } from '@/lib/activity-timeline';
import { commentBodyError, trimCommentBody } from '@/lib/comment-body';
import type { MentionCandidate, MentionTable } from '@/lib/comment-mention';
import { useProjectFileUpload } from '@/composables/useProjectFileUpload';
import type { ReactionController } from '@/composables/useReactions';
import type { CommentReply, CommentThread } from '@/composables/useTaskComments';

const props = defineProps<{
  /** スレッド先頭・返信のどちらも同じ形で表示する */
  comment: CommentThread | CommentReply;
  /** 本文の `<@利用者ID>` の印から引ける表示情報 */
  mentions?: MentionTable;
  /** 編集で `@` を打った時に出す候補 */
  mentionCandidates?: readonly MentionCandidate[];
  /** このコメントの更新リクエストが進行中 */
  updating?: boolean;
  /** このコメントの削除リクエストが進行中 */
  deleting?: boolean;
  /**
   * ログイン中ユーザーの ID（/v1/auth/me）。未取得なら null。
   * 編集は投稿者本人だけ、削除は投稿者本人とテナントのオーナー・Admin だけを backend が通す
   * （delete_comment と同じ）。どちらにも当たらないコメントには出さない。
   */
  currentUserId?: string | null;
  /** 見ている人がオーナーまたはテナント Admin か。他人のコメントの削除を出すかに使う */
  isTenantAdmin?: boolean;
  /** 本文の札をプロフィールへの link にするテナント（表示用 id。CommentBody 参照） */
  mentionTenant?: string;
  /** プロフィールのカードがプロフィール API を引くテナント（UUID）。無ければカードは名前と画像だけ */
  tenantId?: string | null;
  /** 編集で貼り付けたファイルを上げる先のプロジェクト（UUID）。無ければ貼り付けは文字だけを扱う */
  projectId?: string | null;
  /** このコメントの更新失敗メッセージ（対象コメントの中に出す） */
  updateError?: string | null;
  /** このコメントの削除失敗メッセージ（対象コメントの中に出す） */
  deleteError?: string | null;
  /** 編集の確定。成功で true を返したら編集 UI を閉じる（失敗時は下書きを残す）。 */
  onUpdate: (body: string) => Promise<boolean>;
  /** 削除の確定。成功で true。 */
  onDelete: () => Promise<boolean>;
  /** 編集 UI を開閉するときに前回の失敗表示を消す（返信の onClearReplyError と同型） */
  onClearUpdateError?: () => void;
  /** 削除確認を開閉するときに前回の失敗表示を消す（返信の onClearReplyError と同型） */
  onClearDeleteError?: () => void;
  /** 日付の見出しの下に並ぶときは時刻だけを出す */
  timeOnly?: boolean;
  /** 投稿者のプロフィール画面の URL。渡すと名前をリンクにする */
  profileHref?: (userId: string) => string;
  /** 絵文字リアクションの操作。渡さなければリアクションの UI を出さない */
  reactionController?: ReactionController;
  /** 表示制限の変更が進行中 */
  visibilityPending?: boolean;
  /** 表示制限の変更。成功で true */
  onSetVisibility?: (membersOnly: boolean) => Promise<boolean>;
  /** このコメントの表示制限の変更の失敗メッセージ（対象コメントの中に出す） */
  visibilityError?: string | null;
  /** 閉じるボタンで、表示制限の変更の失敗表示を消す */
  onClearVisibilityError?: () => void;
}>();

const editing = ref(false);
const editDraft = ref('');
const confirmingDelete = ref(false);
const editorRef = ref<InstanceType<typeof CommentEditor> | null>(null);
const uploadFile = useProjectFileUpload(
  () => props.tenantId,
  () => props.projectId,
);
/** 編集の入力欄が貼り付けたファイルを上げている最中か。その間は保存を止める（途中の本文を送らない） */
const editUploading = ref(false);

const reactionBarRef = ref<InstanceType<typeof ReactionBar> | null>(null);
const hasReactions = computed(
  () => !!props.reactionController && props.comment.reactions.length > 0,
);
/** 札が無い時の追加ボタンは ⋯ の左に出す（札がある時は札の行の末尾） */
const showHeaderAddButton = computed(
  () =>
    !!props.reactionController &&
    !props.comment.is_deleted &&
    !editing.value &&
    !hasReactions.value,
);

const isAuthor = computed(
  () => !!props.currentUserId && props.comment.user.id === props.currentUserId,
);
const canDelete = computed(() => isAuthor.value || !!props.isTenantAdmin);

// コメントの表示制限を変えられるのは投稿者本人かプロジェクト Admin 以上（API が判定して返す）
const canManageVisibility = computed(() => props.comment.can_manage_visibility === true);
const menuItems = computed(() => [
  ...(hasReactions.value ? [{ value: 'reactions', label: 'リアクションを見る' }] : []),
  ...(isAuthor.value ? [{ value: 'edit', label: 'コメントを編集' }] : []),
  ...(canManageVisibility.value && props.onSetVisibility && !confirmingDelete.value
    ? [
        {
          value: 'visibility',
          label: props.comment.members_only ? 'メンバーのみを解除' : 'メンバーのみにする',
        },
      ]
    : []),
  ...(canDelete.value && !confirmingDelete.value
    ? [{ value: 'delete', label: 'コメントを削除', destructive: true }]
    : []),
]);

function onMenuSelect(value: string) {
  if (value === 'edit') void startEditing();
  else if (value === 'reactions') reactionBarRef.value?.openPeople();
  else if (value === 'visibility') void props.onSetVisibility?.(!props.comment.members_only);
  else openDeleteConfirm();
}

async function startEditing() {
  if (props.updating || props.deleting) return;
  props.onClearUpdateError?.();
  editDraft.value = props.comment.body ?? '';
  editing.value = true;
  closeDeleteConfirm();
  await nextTick();
  editorRef.value?.focus();
}

function cancelEditing() {
  props.onClearUpdateError?.();
  editing.value = false;
  editDraft.value = '';
}

function openDeleteConfirm() {
  props.onClearDeleteError?.();
  confirmingDelete.value = true;
}

function closeDeleteConfirm() {
  props.onClearDeleteError?.();
  confirmingDelete.value = false;
}

/** 保存する本文。「空白だけ」の判定と上限は API と同じ規則で見る */
const editBody = computed(() => trimCommentBody(editDraft.value));
const editLengthError = computed(() => commentBodyError(editBody.value));

async function commitEditing() {
  // キー（Ctrl+Enter）の経路は「保存」ボタンの disabled を通らないので、ここでも止める
  if (props.updating || editUploading.value || editLengthError.value) return;
  const next = editBody.value;
  if (!next || next === (props.comment.body ?? '')) {
    cancelEditing();
    return;
  }
  const saved = await props.onUpdate(next);
  if (saved) cancelEditing();
}

async function confirmDelete() {
  const deleted = await props.onDelete();
  if (deleted) confirmingDelete.value = false;
}
</script>

<template>
  <article
    class="group/comment relative flex items-start gap-2.5 p-2"
    data-task-comment
    :data-comment-id="comment.id"
  >
    <!-- 投稿者のアイコン。avatar_url が無いユーザーは頭文字で描く。名前は隣に字で出す -->
    <!-- 履歴の行（TaskActivityEntry）と同じ 24px + 同じ gap にして、本文の開始位置を 1 本にそろえる -->
    <span class="flex size-6 shrink-0 items-center justify-center">
      <UserAvatar :user="comment.user" size="sm" decorative />
    </span>

    <div class="flex min-w-0 flex-1 flex-col gap-0.5">
      <!-- 時刻は列の沈んだ面に載るので、4.5:1 を保てる text-secondary にする -->
      <header
        class="flex min-h-6 flex-wrap items-center gap-x-1.5 text-xs text-(--koyori-color-text-secondary)"
        :class="showHeaderAddButton ? 'pr-16' : 'pr-8'"
      >
        <component
          :is="profileHref ? 'a' : 'span'"
          :href="profileHref?.(comment.user.id)"
          class="text-sm font-semibold text-foreground"
          :class="profileHref && 'hover:underline'"
          data-comment-author
          >{{ comment.user.name }}</component
        >
        <span
          v-if="comment.members_only"
          class="rounded border px-1 text-xs text-muted-foreground"
          data-comment-members-only
          >メンバーのみ</span
        >
        <time :datetime="comment.created_at" :title="timelineDateTime(comment.created_at)">{{
          timeOnly ? timelineTime(comment.created_at) : timelineDateTime(comment.created_at)
        }}</time>
        <!-- backend が作成時に created_at と updated_at へ同一の now を入れるため、
             不一致は「編集された」と等価（create_comment の now 一回化とペア） -->
        <span v-if="!comment.is_deleted && comment.updated_at !== comment.created_at">
          (編集済み)
        </span>
        <span v-if="updating || deleting || visibilityPending" class="inline-flex items-center">
          <Loader2 class="size-3 animate-spin" aria-hidden="true" />
        </span>
      </header>

      <!-- 操作はメニューに集める。ホバーできない端末では常に出す -->
      <div
        v-if="!comment.is_deleted && !editing && (menuItems.length || showHeaderAddButton)"
        class="absolute top-0 right-0 flex items-center focus-within:opacity-100 [@media(hover:hover)]:opacity-0 [@media(hover:hover)]:group-hover/comment:opacity-100 [@media(hover:hover)]:focus-within:opacity-100"
      >
        <ReactionAddButton
          v-if="showHeaderAddButton && reactionController"
          :disabled="reactionController.isBusy(comment.id)"
          @select="reactionController.toggle(comment.id, $event)"
        />
        <Dropdown
          v-if="menuItems.length"
          top-layer
          variant="ghost"
          ariaLabel="コメントの操作"
          :disabled="updating || deleting || visibilityPending"
          :items="menuItems"
          :on-select="onMenuSelect"
        >
          <template #icon><Ellipsis class="size-4" aria-hidden="true" /></template>
        </Dropdown>
      </div>

      <p v-if="comment.is_deleted" class="text-sm text-muted-foreground">削除されたコメント</p>

      <div v-else-if="editing" class="flex flex-col gap-2">
        <CommentEditor
          v-model="editDraft"
          ref="editorRef"
          min-height-class="min-h-20"
          :disabled="updating"
          aria-label="コメントを編集"
          :candidates="mentionCandidates"
          :mentions="mentions"
          :upload-file="uploadFile"
          :upload-scope="comment.id"
          @update:uploading="editUploading = $event"
          @submit="commitEditing"
        />
        <p v-if="editLengthError" class="text-xs text-destructive">{{ editLengthError }}</p>
        <div class="flex justify-end gap-2">
          <Button
            type="button"
            variant="tertiary"
            :disabled="updating"
            label="キャンセル"
            @click="cancelEditing"
          />
          <Button
            type="button"
            :disabled="updating || editUploading || !editBody || !!editLengthError"
            :label="updating ? '保存中…' : '保存'"
            @click="commitEditing"
          />
        </div>
      </div>

      <!--
        CommentBody が KFM 描画と sanitize の唯一の境界になる。
        コメントは吹き出し（投稿者の側の角だけ小さい）にして、1 行の文で出す履歴と見分ける
      -->
      <div
        v-else
        class="mt-0.5 rounded-[4px_16px_16px_16px] bg-background px-3 py-2"
        data-comment-bubble
      >
        <CommentBody
          :body="comment.body ?? ''"
          :comment-id="comment.id"
          :mentions="mentions"
          :current-user-id="currentUserId"
          :mention-tenant="mentionTenant"
          :tenant-id="tenantId"
        />
      </div>

      <ReactionBar
        v-if="reactionController && !comment.is_deleted && !editing"
        ref="reactionBarRef"
        class="mt-1"
        :reactions="comment.reactions"
        can-react
        :busy="reactionController.isBusy(comment.id)"
        :error="reactionController.errorFor(comment.id)"
        :fetch-users="(emoji) => reactionController!.fetchUsers(comment.id, emoji)"
        :profile-href="profileHref"
        :current-user-id="currentUserId"
        @toggle="reactionController.toggle(comment.id, $event)"
        @add="reactionController.toggle(comment.id, $event)"
      />

      <div
        v-if="confirmingDelete && !comment.is_deleted && !editing"
        class="flex items-center justify-end gap-2 text-xs"
      >
        <span class="text-muted-foreground">このコメントを削除しますか？</span>
        <Button
          type="button"
          variant="tertiary"
          :disabled="deleting"
          label="キャンセル"
          @click="closeDeleteConfirm"
        />
        <Button
          type="button"
          variant="danger"
          :disabled="deleting"
          :label="deleting ? '削除中…' : '削除する'"
          @click="confirmDelete"
        />
      </div>

      <!-- 失敗は失敗したコメントの中に出す。一覧末尾にまとめると、どの操作が
         失敗したのか分からない -->
      <Alert
        v-if="updateError"
        :message="updateError"
        dismiss-label="コメントの更新の失敗を閉じる"
        :on-dismiss="onClearUpdateError"
      />
      <Alert
        v-if="deleteError"
        :message="deleteError"
        dismiss-label="コメントの削除の失敗を閉じる"
        :on-dismiss="onClearDeleteError"
      />
      <Alert
        v-if="visibilityError"
        :message="visibilityError"
        dismiss-label="表示制限の変更の失敗を閉じる"
        :on-dismiss="onClearVisibilityError"
      />

      <slot name="footer" />
    </div>
  </article>
</template>
