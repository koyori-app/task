<script setup lang="ts">
/**
 * 開発者モードの切り替え。環境設定（localStorage）と違い、アカウントに保存して端末をまたいで引き継ぐ。
 * 表示はサーバーの値に従い、保存の応答で me のクエリと authStore を更新してから変わる（楽観更新しない）
 */
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref } from 'vue';

import SettingToggleList from '@/components/settings/SettingToggleList.vue';
import { meQueryOptions, useMeQuery, useUpdateProfileMutation } from '@/lib/api-vue-query';
import type { SettingTable } from '@/lib/local-settings';
import { useAuthStore } from '@/stores/auth';

const TABLE = {
  developerMode: {
    name: '開発者モード',
    description:
      'テナント・プロジェクト・ユーザーを右クリックしたメニューに、ID をコピーする項目を出します。API や CLI に ID を渡すときに使います。',
    default: false,
  },
} satisfies SettingTable;

const queryClient = useQueryClient();
const authStore = useAuthStore();
const me = useMeQuery();
const updateProfile = useUpdateProfileMutation();
const saving = ref(false);
const error = ref(false);

const values = computed(() => ({ developerMode: me.data.value?.developer_mode ?? false }));
const ready = computed(() => me.data.value !== undefined && !saving.value);

async function change(_key: string, value: boolean | string) {
  if (saving.value) return;
  saving.value = true;
  error.value = false;
  try {
    const updated = await updateProfile.mutateAsync({ body: { developer_mode: value === true } });
    queryClient.setQueryData(meQueryOptions().queryKey, updated);
    authStore.setUser(updated);
  } catch {
    error.value = true;
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <div class="flex flex-col gap-4" data-developer-mode-section>
    <div class="flex flex-col gap-1">
      <h3 class="text-base font-semibold">開発者向け</h3>
      <p class="text-muted-foreground text-sm">
        この設定はアカウントに保存され、ほかの端末にも引き継がれます。
      </p>
    </div>

    <SettingToggleList :table="TABLE" :values="values" :ready="ready" @change="change" />

    <p v-if="error" role="alert" class="text-destructive text-sm">
      保存できませんでした。時間をおいて再度お試しください。
    </p>
  </div>
</template>
