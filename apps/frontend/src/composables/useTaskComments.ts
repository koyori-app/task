import { computed, type MaybeRefOrGetter, toValue } from 'vue';
import { useQuery, useQueryClient } from '@tanstack/vue-query';

import { fetchClient, apiClient, queryErrorStatus } from '@/lib/api-vue-query';
import { collectPages } from '@/lib/cursor-pages';
import type { components } from '@/generated/api';
import { useMutationPendingFor } from '@/composables/useMutationPendingFor';
import { useOperationStates } from '@/composables/useOperationStates';
import { ACTIVITIES_PATH } from '@/composables/useTaskActivities';
import { forgeOperationScope } from '@/composables/useTaskForge';

export const LIST_COMMENTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments' as const;
const COMMENT_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments/{cid}' as const;
const COMMENT_VISIBILITY_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/comments/{cid}/visibility' as const;

export type CommentThread = components['schemas']['CommentThread'];
export type CommentReply = components['schemas']['CommentReply'];
export type MentionedUser = components['schemas']['MentionedUser'];

/**
 * API のエラーボディ（{ message }）をそのまま利用者へ見せるための整形。
 * 権限判定は backend が唯一の判断者であり、frontend は拒否理由を推測せず
 * 拒まれた通りに表示する。message が取れない失敗（ネットワーク断など）は
 * 日本語の概要だけを出す。
 */
export function apiErrorMessage(error: unknown, summary: string): string {
  // apiClient.useMutation の reject は OpenApiVueQueryError で、解析済みの
  // エラーボディは .error に入る（.message はラッパーの定型文なので見ない）
  const body =
    error && typeof error === 'object' && 'error' in error
      ? (error as { error: unknown }).error
      : null;
  if (
    body &&
    typeof body === 'object' &&
    'message' in body &&
    typeof (body as { message: unknown }).message === 'string' &&
    (body as { message: string }).message
  ) {
    return `${summary}（${(body as { message: string }).message}）`;
  }
  return summary;
}

export interface UseTaskCommentsParams {
  /** 解決済みテナント UUID（useTaskDetail が返すもの）。null なら未取得 */
  tenantId: MaybeRefOrGetter<string | null | undefined>;
  /** 解決済みプロジェクト UUID（useTaskDetail が返すもの）。null なら未取得 */
  projectId: MaybeRefOrGetter<string | null | undefined>;
  /** タスク識別子（URL と同じ seq key 形式。例: "ENG-42"）。空文字なら未取得 */
  taskId: MaybeRefOrGetter<string>;
}

/** 1 つのコメントの編集・削除・表示制限の変更の処理中と失敗の文言 */
export type CommentOperation = {
  updating: boolean;
  deleting: boolean;
  visibilityPending: boolean;
  updateError: string | null;
  deleteError: string | null;
  visibilityError: string | null;
};

function deleteFailureMessage(error: unknown) {
  return queryErrorStatus(error) === 403
    ? 'コメントを削除できるのは、投稿者とテナントのオーナー・Admin だけです。'
    : apiErrorMessage(error, 'コメントを削除できませんでした');
}

/**
 * タスクコメント（一覧・投稿・編集・削除）のロジック。
 * useTaskDetail と同じ流儀: vue-query の一覧 query + apiClient.useMutation、
 * mutateAsync の Promise 側でキャッシュ更新（query key は開始時点で固定）、
 * 投稿・編集・削除の失敗は宛先ごとに `useOperationStates` に持って表示側へ渡す。
 * コメントは client 取得のため、失敗してもページ本体（タスク詳細）には影響しない。
 */
export function useTaskComments(params: UseTaskCommentsParams) {
  const tenantId = computed(() => toValue(params.tenantId) ?? null);
  const projectId = computed(() => toValue(params.projectId) ?? null);
  const taskId = computed(() => String(toValue(params.taskId) ?? ''));

  const queryClient = useQueryClient();
  const operations = useOperationStates();

  /** 投稿の宛先。新規と返信先のスレッドごとに分ける */
  function submitKey(parentCommentId?: string | null) {
    const scope = forgeOperationScope(tenantId.value, projectId.value, taskId.value);
    return `${scope}comment/${parentCommentId ? `reply/${parentCommentId}` : 'new'}/`;
  }
  function submitFailure(summary: string, parentCommentId?: string) {
    const state = operations.state(submitKey(parentCommentId));
    return state?.status === 'failed' ? apiErrorMessage(state.error, summary) : null;
  }

  /** 編集・削除・表示制限の変更の宛先。コメントごとに分ける */
  function commentKey(kind: 'update' | 'delete' | 'visibility', commentId: string) {
    const scope = forgeOperationScope(tenantId.value, projectId.value, taskId.value);
    return `${scope}comment/${kind}/${commentId}/`;
  }

  const commentsQueryKey = computed(
    () =>
      [
        'get',
        LIST_COMMENTS_PATH,
        {
          params: {
            path: {
              tenant_id: tenantId.value!,
              project_id: projectId.value!,
              id: taskId.value,
            },
          },
        },
      ] as const,
  );

  const commentsQuery = useQuery({
    queryKey: commentsQueryKey,
    queryFn: async ({ signal }) => {
      const pages = await collectPages(async (cursor) => {
        const { data, error, response } = await fetchClient.GET(LIST_COMMENTS_PATH, {
          params: {
            path: {
              tenant_id: tenantId.value!,
              project_id: projectId.value!,
              id: taskId.value,
            },
            query: cursor ? { cursor } : {},
          },
          signal,
        });
        if (error) throw error;
        return { data: data!, response };
      }, signal);
      const comments = pages.flatMap((page) => page.comments);
      const mentions: Record<string, MentionedUser> = {};
      for (const page of pages) {
        for (const [id, user] of Object.entries(page.mentions ?? {})) mentions[id] = user;
      }
      return { comments, mentions };
    },
    enabled: computed(() => !!tenantId.value && !!projectId.value && !!taskId.value),
  });

  // オフラインでも一時停止せずに要求を出し、通信エラーならすぐ失敗にする（既定の networkMode 'online' は
  // 一時停止して、復帰まで送信中・保存中・削除中のまま戻らない）。回線が切れていれば要求は届かないので、
  // 押し直しても二重にならない。回線が生きていれば届いて成功として扱う
  const createCommentMutation = apiClient.useMutation('post', LIST_COMMENTS_PATH, {
    networkMode: 'always',
  });
  const updateCommentMutation = apiClient.useMutation('put', COMMENT_PATH, {
    networkMode: 'always',
  });
  const deleteCommentMutation = apiClient.useMutation('delete', COMMENT_PATH, {
    networkMode: 'always',
  });
  const setCommentVisibilityMutation = apiClient.useMutation('put', COMMENT_VISIBILITY_PATH, {
    networkMode: 'always',
  });

  function taskPathParams() {
    return {
      tenant_id: tenantId.value!,
      project_id: projectId.value!,
      id: taskId.value,
    };
  }

  const threads = computed<CommentThread[]>(() => commentsQuery.data.value?.comments ?? []);

  // 投稿の失敗は、利用者が閉じるか送り直すまで残す（応答までに別のタスクへ移っても、戻れば出る）
  const submitError = computed(() => submitFailure('コメントを投稿できませんでした'));
  /** 返信の失敗（スレッドの ID → 文言）。一覧に無いスレッドの分は出さない */
  const replyErrors = computed(() => {
    const errors: Record<string, string> = {};
    for (const { id } of threads.value) {
      const message = submitFailure('返信を投稿できませんでした', id);
      if (message) errors[id] = message;
    }
    return errors;
  });
  function dismissSubmitError() {
    operations.dismiss(submitKey());
  }
  function dismissReplyError(threadId: string) {
    operations.dismiss(submitKey(threadId));
  }

  /**
   * 編集・削除・表示制限の変更の処理中と失敗（コメントの ID → 状態）。何も無いコメントは入れない。
   * 一覧に無いコメントの分は出さない。失敗は、利用者が閉じるかやり直すまで残す
   */
  const commentOperations = computed(() => {
    const found: Record<string, CommentOperation> = {};
    const ids = threads.value.flatMap((thread) => [
      thread.id,
      ...thread.replies.map((reply) => reply.id),
    ]);
    for (const id of ids) {
      const update = operations.state(commentKey('update', id));
      const remove = operations.state(commentKey('delete', id));
      const visibility = operations.state(commentKey('visibility', id));
      if (!update && !remove && !visibility) continue;
      found[id] = {
        updating: update?.status === 'pending',
        deleting: remove?.status === 'pending',
        visibilityPending: visibility?.status === 'pending',
        updateError:
          update?.status === 'failed'
            ? apiErrorMessage(update.error, 'コメントを更新できませんでした')
            : null,
        deleteError: remove?.status === 'failed' ? deleteFailureMessage(remove.error) : null,
        visibilityError:
          visibility?.status === 'failed'
            ? apiErrorMessage(visibility.error, '表示制限を変更できませんでした')
            : null,
      };
    }
    return found;
  });

  /** 編集 UI を開閉するとき、または閉じるボタンで、そのコメントの失敗表示を消す */
  function clearUpdateError(commentId: string) {
    operations.dismiss(commentKey('update', commentId));
  }

  /** 削除確認を開閉するとき、または閉じるボタンで、そのコメントの失敗表示を消す */
  function clearDeleteError(commentId: string) {
    operations.dismiss(commentKey('delete', commentId));
  }

  /** 閉じるボタンで、そのコメントの表示制限の変更の失敗表示を消す */
  function clearVisibilityError(commentId: string) {
    operations.dismiss(commentKey('visibility', commentId));
  }

  /**
   * 投稿。parentCommentId を渡すとそのスレッドへの返信になる。
   * 成功で true（呼び出し側が下書きを消してよい）、失敗で false（下書きを残す）。
   */
  async function submitComment(
    body: string,
    parentCommentId?: string | null,
    membersOnly?: boolean,
  ): Promise<boolean> {
    if (!tenantId.value || !projectId.value || !taskId.value) return false;
    // ペイン切替などで unmount しても完走した結果を対象タスクのキャッシュへ書けるよう、
    // query key は開始時点で固定する（useTaskDetail.mutateTask と同じ理由）
    const queryKey = commentsQueryKey.value;
    let posted = false;
    await operations.run(submitKey(parentCommentId), async () => {
      await createCommentMutation.mutateAsync({
        params: { path: taskPathParams() },
        body: {
          body,
          parent_comment_id: parentCommentId ?? null,
          members_only: membersOnly ?? false,
        },
      });
      posted = true;
      // 作成レスポンス（TaskCommentResponse）は一覧のスレッド形と型が違い
      // user 情報も含まないため、一覧を invalidate して取り直す。
      // 待たない。成否は POST で決まり、取り直しの遅延・失敗・一時停止で入力欄を止めない
      // （invalidateQueries は取り直しの失敗で reject しない）
      void invalidateAfterCommentMutation(queryKey);
    });
    return posted;
  }

  /**
   * コメントの一覧と履歴を取り直す。
   *
   * backend はコメントの追加・編集・削除でも `task_activities` を積むので、
   * 履歴を落とさないとアクティビティ欄だけが古いまま残る。
   */
  function invalidateAfterCommentMutation(queryKey: readonly unknown[]) {
    return Promise.all([
      queryClient.invalidateQueries({ queryKey }),
      queryClient.invalidateQueries({ queryKey: ['get', ACTIVITIES_PATH] }),
    ]);
  }

  /**
   * 編集。成功で true（呼び出し側が編集 UI を閉じてよい）、失敗と、同じコメントの応答待ちで false。
   * 失敗は宛先ごとに残るので、応答までに別のタスクへ移っても、戻ればそのコメントに出る
   */
  async function updateComment(commentId: string, body: string): Promise<boolean> {
    if (!tenantId.value || !projectId.value || !taskId.value) return false;
    const queryKey = commentsQueryKey.value;
    const path = { ...taskPathParams(), cid: commentId };
    let updated = false;
    await operations.run(commentKey('update', commentId), async () => {
      await updateCommentMutation.mutateAsync({ params: { path }, body: { body } });
      updated = true;
      // invalidateQueries は取り直しの失敗で reject しないので、要求の失敗だけが残る
      await invalidateAfterCommentMutation(queryKey);
    });
    return updated;
  }

  /**
   * コメントの表示制限を切り替える。成功で true、失敗と、同じコメントの応答待ちで false。
   * 失敗は宛先ごとに残るので、応答までに別のタスクへ移っても、戻ればそのコメントに出る
   */
  async function setCommentVisibility(commentId: string, membersOnly: boolean): Promise<boolean> {
    if (!tenantId.value || !projectId.value || !taskId.value) return false;
    const queryKey = commentsQueryKey.value;
    const path = { ...taskPathParams(), cid: commentId };
    let changed = false;
    await operations.run(commentKey('visibility', commentId), async () => {
      await setCommentVisibilityMutation.mutateAsync({
        params: { path },
        body: { members_only: membersOnly },
      });
      changed = true;
      await invalidateAfterCommentMutation(queryKey);
    });
    return changed;
  }

  /** 削除。成功で true、失敗と、同じコメントの応答待ちで false。 */
  async function deleteComment(commentId: string): Promise<boolean> {
    if (!tenantId.value || !projectId.value || !taskId.value) return false;
    const queryKey = commentsQueryKey.value;
    const path = { ...taskPathParams(), cid: commentId };
    let deleted = false;
    await operations.run(commentKey('delete', commentId), async () => {
      await deleteCommentMutation.mutateAsync({ params: { path } });
      deleted = true;
      await invalidateAfterCommentMutation(queryKey);
    });
    return deleted;
  }

  return {
    threads,
    /** 本文の `<@利用者ID>` の印から引ける表示情報（名前・アイコン・退会や対象外か） */
    mentions: computed<Record<string, MentionedUser>>(
      () => commentsQuery.data.value?.mentions ?? {},
    ),
    commentsLoading: computed(() => commentsQuery.isLoading.value),
    commentsError: computed(() => commentsQuery.isError.value),
    /** 一覧の再試行。エラー表示の「再試行」導線から呼ぶ */
    refetchComments: () => {
      void commentsQuery.refetch();
    },
    submitPending: useMutationPendingFor(['post', LIST_COMMENTS_PATH], taskPathParams),
    submitError,
    replyErrors,
    commentOperations,
    dismissSubmitError,
    dismissReplyError,
    clearUpdateError,
    clearDeleteError,
    clearVisibilityError,
    submitComment,
    updateComment,
    deleteComment,
    setCommentVisibility,
  };
}
