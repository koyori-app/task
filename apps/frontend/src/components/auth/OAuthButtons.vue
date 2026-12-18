<script setup lang="ts">
import { computed, onMounted, ref } from 'vue';
import { Button, Field, Input } from '@koyori-app/ui-vue';
import { useSignedInRedirect } from '@/composables/useSignedInRedirect';
import { useOAuthProvidersQuery } from '@/lib/api-vue-query';
import { instanceUrlPlaceholder, providerLabel, startOAuth } from '@/lib/oauth-providers';

const props = withDefaults(defineProps<{ redirectAfter?: string; errorRedirectAfter?: string }>(), {
  redirectAfter: '/',
  errorRedirectAfter: '/',
});

const { data } = useOAuthProvidersQuery();
// 連携専用のプロバイダー（PR 承認用の GitHub と Discord）はサインインに使えないので出さない
const signInProviders = computed(() => data.value?.providers.filter((p) => p.sign_in) ?? []);
const instanceUrls = ref<Record<string, string>>({});
const showOAuthError = ref(false);
const { redirectIfSignedIn } = useSignedInRedirect();

onMounted(() => {
  // OAuth コールバックが失敗すると backend が ?oauth_error= 付きで戻す。
  const params = new URLSearchParams(window.location.search);
  showOAuthError.value = params.has('oauth_error');
});

async function onStart(provider: string, requiresInstanceUrl: boolean) {
  const instanceUrl = requiresInstanceUrl ? instanceUrls.value[provider]?.trim() : undefined;
  if (requiresInstanceUrl && !instanceUrl) return;
  // 別のタブで既にログインしていれば、OAuth を始めずに戻り先へ進む（始めると連携の追加とみなされる）
  if (await redirectIfSignedIn(props.redirectAfter)) return;
  startOAuth(provider, {
    redirectAfter: props.redirectAfter,
    // プロバイダーエラー時は OAuth ボタンのあるページ（signin/signup）へ戻してエラーを表示させる。
    errorRedirectAfter: props.errorRedirectAfter,
    instanceUrl,
  });
}
</script>

<template>
  <div v-if="signInProviders.length > 0" class="flex flex-col gap-3">
    <div class="flex items-center gap-3">
      <span class="bg-border h-px flex-1" />
      <span class="text-muted-foreground text-xs">または</span>
      <span class="bg-border h-px flex-1" />
    </div>
    <p v-if="showOAuthError" class="text-destructive text-center text-sm">
      外部プロバイダーでの認証に失敗しました。もう一度お試しください。
    </p>
    <template v-for="provider in signInProviders" :key="provider.provider">
      <div v-if="provider.requires_instance_url" class="flex flex-col gap-2">
        <Field
          :id="`oauth-instance-${provider.provider}`"
          :label="`${providerLabel(provider.provider)} インスタンス URL`"
        >
          <Input
            type="url"
            input-mode="url"
            :placeholder="instanceUrlPlaceholder(provider.provider)"
            :value="instanceUrls[provider.provider] ?? ''"
            :on-value-change="(v: string) => (instanceUrls[provider.provider] = v)"
          />
        </Field>
        <Button
          type="button"
          variant="tertiary"
          class="w-full"
          :disabled="!instanceUrls[provider.provider]?.trim()"
          :label="`${providerLabel(provider.provider)} で続ける`"
          @click="onStart(provider.provider, true)"
        />
      </div>
      <Button
        v-else
        type="button"
        variant="tertiary"
        class="w-full"
        :label="`${providerLabel(provider.provider)} で続ける`"
        @click="onStart(provider.provider, false)"
      />
    </template>
  </div>
</template>
