import { useIsMutating, useQueryClient } from '@tanstack/vue-query';
import { computed, ref } from 'vue';

import { meQueryOptions, useMeQuery, useUpdateProfileMutation } from '@/lib/api-vue-query';
import { useAuthStore } from '@/stores/auth';

/** アカウントに保存する真偽の切り替え項目。 */
export type ProfileToggleKey =
  | 'developer_mode'
  | 'review_auto_approve'
  | 'review_auto_request_changes';

/**
 * アカウントに保存する切り替えの保存処理。表示はサーバーの値に従い、保存の応答で me の
 * クエリと authStore を更新してから変わる（楽観更新しない）。同じ画面の PATCH が飛んでいる間は
 * 二重送信しない（同じキーを送るので、どちらの欄からも止まる）。
 */
export function useProfileToggle() {
  const queryClient = useQueryClient();
  const authStore = useAuthStore();
  const me = useMeQuery();
  const updateProfile = useUpdateProfileMutation();
  const pending = useIsMutating({ mutationKey: ['patch', '/v1/auth/me'] });
  const error = ref(false);

  const ready = computed(() => me.data.value !== undefined && pending.value === 0);

  async function save(key: ProfileToggleKey, value: boolean): Promise<void> {
    if (pending.value > 0) return;
    error.value = false;
    try {
      const updated = await updateProfile.mutateAsync({ body: { [key]: value } });
      // 保存前の取得の応答が後から着いて、保存結果を上書きしないようにする
      await queryClient.cancelQueries({ queryKey: meQueryOptions().queryKey });
      const currentId = authStore.user?.id ?? me.data.value?.id;
      // 保存中に別の利用者へ切り替わっていたら、その人の表示を書き換えない
      if (currentId === undefined || currentId === updated.id) {
        queryClient.setQueryData(meQueryOptions().queryKey, updated);
        authStore.setUser(updated);
      }
    } catch {
      error.value = true;
      // 失敗しても表示を反転させず、サーバーの確定値で確かめ直す
      void me.refetch();
    }
  }

  return { me, ready, error, save };
}
