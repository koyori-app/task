<script setup lang="ts">
import { PhInfo } from '@phosphor-icons/vue';
import { computed, onMounted, ref } from 'vue';
import SettingToggleList from '@/components/settings/SettingToggleList.vue';
import { Button } from '@koyori-app/ui-vue';
import { useHydrated } from '@/composables/useHydrated';
import { clearTrustedHosts, trustedHosts } from '@/lib/external-link';
import { defaultValues } from '@/lib/local-settings';
import { PREFERENCE_TABLE, type PreferenceKey } from '@/lib/preferences';
import { useExperimentsStore } from '@/stores/experiments';
import { usePreferencesStore, type PreferenceValues } from '@/stores/preferences';

const store = usePreferencesStore();
const experiments = useExperimentsStore();
// localStorage は SSR で読めぬ。mount の後に残った値を出す（それまでは既定値で、server の HTML と揃う）
const ready = useHydrated();

const values = computed(() => (ready.value ? store.values : defaultValues(PREFERENCE_TABLE)));

/** 表示を無効にしたまま、有効のフラグが隠れて残っている件数（有効のままなので、画面で知らせる） */
const hiddenEnabledCount = computed(() =>
  ready.value && !store.values.showExperiments
    ? Object.values(experiments.values).filter(Boolean).length
    : 0,
);

// 外部のサイトを開く前の確認を省くドメインの数（リンクの確認のダイアログで覚えたもの）
const trustedHostCount = ref(0);
onMounted(() => (trustedHostCount.value = trustedHosts().length));
function forgetTrustedHosts() {
  clearTrustedHosts();
  trustedHostCount.value = 0;
}

// 値の型は項目ごとに違う（切り替えは真偽、選び肢は value）。SettingToggleList が項目に合う値を渡す
function change(key: string, value: boolean | string) {
  store.set(key as PreferenceKey, value as PreferenceValues[PreferenceKey]);
}
</script>

<template>
  <div class="flex flex-col gap-4" data-preferences-section>
    <p class="text-muted-foreground flex items-start gap-2 text-sm" data-device-notice>
      <PhInfo class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
      <span>
        この端末のこのブラウザだけで効く設定です。アカウントには保存されず、ほかの端末や別のブラウザには引き継がれません。
      </span>
    </p>

    <SettingToggleList :table="PREFERENCE_TABLE" :values="values" :ready="ready" @change="change" />

    <p v-if="hiddenEnabledCount > 0" class="text-sm" role="status" data-hidden-experiments-notice>
      実験的機能の表示は無効ですが、有効にした実験的機能が
      {{ hiddenEnabledCount }}
      件、そのまま働いています。切り替えるには、上の「実験的機能を表示する」を有効にしてください。
    </p>

    <div>
      <Button
        variant="tertiary"
        :disabled="!ready"
        label="すべて既定に戻す"
        @click="store.resetAll()"
      />
    </div>

    <div class="flex items-start justify-between gap-4 rounded-lg border p-4" data-trusted-hosts>
      <div class="flex min-w-0 flex-col gap-1">
        <p class="text-sm font-medium">確認せずに開くドメイン</p>
        <p class="text-muted-foreground text-sm">
          外部のサイトへのリンクを開くとき、確認を省くと選んだドメインが
          {{ trustedHostCount }} 件あります。
        </p>
      </div>
      <Button
        variant="tertiary"
        :disabled="trustedHostCount === 0"
        label="すべて消す"
        class="shrink-0"
        @click="forgetTrustedHosts"
      />
    </div>
  </div>
</template>
