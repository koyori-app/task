<script setup lang="ts">
/**
 * 本人名義の自動の承認・変更要求の切り替え。アカウントに保存し、GitHub・Forgejo の
 * 全プロジェクトに共通で効く。表示はサーバーの値に従い、保存の応答で me のクエリと
 * authStore を更新してから変わる（楽観更新しない）
 */
import { computed } from 'vue';

import SettingToggleList from '@/components/settings/SettingToggleList.vue';
import { useProfileToggle } from '@/composables/useProfileToggle';
import type { SettingTable } from '@/lib/local-settings';

const TABLE = {
  review_auto_request_changes: {
    name: '変更を自動で要求する',
    description:
      '未解決の High / Medium の指摘があるとき、本人名義で変更を要求します。先に出した承認の取り消しも含みます。OFF にすると、既存の承認は残ります。',
    default: true,
  },
  review_auto_approve: {
    name: '自動で承認する',
    description:
      'マージ可のとき、本人名義で承認します。取り消された承認の再承認も含みます。OFF にすると、残った変更要求はホストで手動で解消する必要があります。',
    default: true,
  },
} satisfies SettingTable;

const { me, ready, error, save } = useProfileToggle();

// 旧サーバーは値を返さない。設定できたように見せず、両値が boolean になるまで操作不可にする
const hasValues = computed(
  () =>
    typeof me.data.value?.review_auto_approve === 'boolean' &&
    typeof me.data.value?.review_auto_request_changes === 'boolean',
);
const toggleReady = computed(() => ready.value && hasValues.value);
const values = computed(() => ({
  review_auto_request_changes: me.data.value?.review_auto_request_changes ?? false,
  review_auto_approve: me.data.value?.review_auto_approve ?? false,
}));

function change(key: string, value: boolean | string) {
  void save(key as 'review_auto_approve' | 'review_auto_request_changes', value === true);
}
</script>

<template>
  <div class="flex flex-col gap-4" data-review-settings-section>
    <div class="flex flex-col gap-1">
      <h3 class="text-base font-semibold">レビュー</h3>
      <p class="text-muted-foreground text-sm">
        GitHub・Forgejo
        の全プロジェクトで、本人名義の自動の承認・変更要求に効きます。この設定はアカウントに保存され、ほかの端末にも引き継がれます。連携する前でも保存できます。
      </p>
    </div>

    <SettingToggleList :table="TABLE" :values="values" :ready="toggleReady" @change="change" />

    <p v-if="error" role="alert" class="text-destructive text-sm">
      保存できませんでした。時間をおいて再度お試しください。
    </p>
  </div>
</template>
