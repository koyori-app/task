<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import { computed, ref } from 'vue';

import { Button, Dialog, Switch } from '@koyori-app/ui-vue';
import ReauthDialog from '@/components/settings/ReauthDialog.vue';
import { ReauthStatusError } from '@/composables/useReauthGate';
import { REAUTH_STATUS_FAILURE, useTenantReauth } from '@/composables/useTenantReauth';
import { apiClient } from '@/lib/api-vue-query';
import { isTenantAdmin } from '@/lib/tenant-permissions';
import type { Tenant } from '@/stores/tenant';

const props = defineProps<{ tenant: Tenant }>();

const queryClient = useQueryClient();
const require2faMutation = apiClient.useMutation('post', '/v1/tenants/{tenant_id}/require-2fa');
const revokeMutation = apiClient.useMutation('delete', '/v1/personal_tokens/revoke-all');

const canManage = computed(() => isTenantAdmin(props.tenant));

type Section = 'require-2fa' | 'tokens' | 'page';

const busy = ref(false);
const confirming = ref<'enable-2fa' | 'revoke-tokens' | null>(null);
const result = ref<{ section: Section; ok: boolean; text: string; needs2fa?: boolean } | null>(
  null,
);

const securityPath = `/${props.tenant.display_id}/settings/security`;
const { withReauth } = useTenantReauth(
  { kind: 'tenant-security', tenantId: props.tenant.id },
  securityPath,
  () => {
    result.value = {
      section: 'page',
      ok: true,
      text: '本人確認ができました。もう一度操作してください。',
    };
  },
);

function failureOf(e: unknown, fallback: string): { text: string; needs2fa?: boolean } {
  if (e instanceof ReauthStatusError) return { text: REAUTH_STATUS_FAILURE };
  const err = e as { error?: { message?: string }; response?: { status?: number } } | null;
  if (err?.response?.status === 403 && err.error?.message === '2fa-setup-required') {
    return {
      text: 'この操作には、あなた自身の 2 段階認証の設定が必要です。設定してから、もう一度お試しください。',
      needs2fa: true,
    };
  }
  return { text: fallback };
}

function askConfirm(target: 'enable-2fa' | 'revoke-tokens') {
  result.value = null;
  confirming.value = target;
}

function closeConfirm() {
  // 送っている間は閉じない（結果を見逃さないため）
  if (!busy.value) confirming.value = null;
}

/** 本人確認を通してから `op` を送る。`op` は成功の知らせの文を返す。 */
async function run(section: Section, op: () => Promise<string>, fallback: string) {
  if (busy.value) return;
  busy.value = true;
  result.value = null;
  let text = '';
  try {
    const done = await withReauth(async () => {
      text = await op();
    });
    // 取り消したら、確認の dialog を残して元に戻す
    if (!done) return;
    result.value = { section, ok: true, text };
  } catch (e) {
    result.value = { section, ok: false, ...failureOf(e, fallback) };
  } finally {
    busy.value = false;
  }
  confirming.value = null;
}

function setRequire2fa(enabled: boolean) {
  const tenantId = props.tenant.id;
  return run(
    'require-2fa',
    async () => {
      const updated = await require2faMutation.mutateAsync({
        // openapi.json のこの API に path の引数が無く、型が `undefined` になる
        params: { path: { tenant_id: tenantId } as never },
        body: { enabled },
      });
      await updateCachedList(tenantId, updated.require_2fa);
      return updated.require_2fa
        ? '2 段階認証を必須にしました。'
        : '2 段階認証の必須化をやめました。';
    },
    '2 段階認証の設定を変更できたか、確かめられませんでした。ページを再読み込みして、今の設定を確かめてください。',
  );
}

/** 取り直さない。取り直しに失敗すると、ページがエラーの表示に替わって知らせごと消える。 */
async function updateCachedList(tenantId: string, require2fa: boolean) {
  const queryKey = ['get', '/v1/tenants'];
  await queryClient.cancelQueries({ queryKey });
  queryClient.setQueriesData<Tenant[]>({ queryKey }, (list) =>
    list?.map((tenant) =>
      tenant.id === tenantId ? { ...tenant, require_2fa: require2fa } : tenant,
    ),
  );
}

function revokeTokens() {
  return run(
    'tokens',
    async () => {
      await revokeMutation.mutateAsync({ body: { confirm_tenant_id: props.tenant.id } });
      return 'API トークンを失効しました。';
    },
    'API トークンを失効できませんでした。時間をおいて、もう一度実行してください。',
  );
}

function onRequire2faChange(enabled: boolean) {
  if (enabled) askConfirm('enable-2fa');
  else void setRequire2fa(false);
}
</script>

<template>
  <div class="min-h-0 flex-1 overflow-auto">
    <div class="mx-auto max-w-[760px] px-6 pb-14 pt-8">
      <h1 class="m-0 mb-6 text-2xl font-bold tracking-tight">セキュリティ</h1>

      <p
        v-if="!canManage"
        class="rounded-[10px] border border-dashed p-3 text-sm text-muted-foreground"
        role="status"
      >
        セキュリティの設定を変更できるのは、テナントのオーナーと Admin だけです。
      </p>

      <template v-else>
        <p v-if="result?.section === 'page'" role="status" class="mb-5 text-sm">
          {{ result.text }}
        </p>

        <section class="mb-5 rounded-[10px] border p-4">
          <h2 class="mb-1 text-sm font-semibold">2 段階認証の必須化</h2>
          <p id="require-2fa-help" class="mb-3.5 text-xs text-muted-foreground">
            有効にすると、2
            段階認証もパスキーも設定していない人は、設定を終えるまでこのテナントを使えません。発行済みの
            API トークンも使えなくなります。
          </p>
          <Switch
            label="2 段階認証を必須にする"
            :checked="tenant.require_2fa === true"
            :disabled="busy"
            aria-described-by="require-2fa-help"
            :on-checked-change="onRequire2faChange"
          />
          <p
            v-if="result?.section === 'require-2fa'"
            :role="result.ok ? 'status' : 'alert'"
            class="mt-3 text-sm"
            :class="{ 'text-destructive': !result.ok }"
          >
            {{ result.text }}
            <a v-if="result.needs2fa" href="/settings/security" class="underline underline-offset-4"
              >2 段階認証を設定する</a
            >
          </p>
        </section>

        <section class="rounded-[10px] border p-4">
          <h2 class="mb-3.5 text-sm font-semibold">API トークンの一括失効</h2>
          <div class="flex items-center gap-3">
            <p class="min-w-0 flex-1 text-xs text-muted-foreground">
              このテナントで使える API トークンを、ほかのメンバーと BOT
              のものも含めてすべて失効します。
            </p>
            <Button
              variant="danger"
              class="shrink-0"
              label="すべて失効"
              :disabled="busy"
              @click="askConfirm('revoke-tokens')"
            />
          </div>
          <p
            v-if="result?.section === 'tokens'"
            :role="result.ok ? 'status' : 'alert'"
            class="mt-3 text-sm"
            :class="{ 'text-destructive': !result.ok }"
          >
            {{ result.text }}
            <a v-if="result.needs2fa" href="/settings/security" class="underline underline-offset-4"
              >2 段階認証を設定する</a
            >
          </p>
        </section>

        <Dialog
          :open="confirming === 'enable-2fa'"
          title="2 段階認証を必須にしますか？"
          description="2 段階認証もパスキーも設定していない人は、設定を終えるまでこのテナントを使えません。発行済みの API トークンも使えなくなります。"
          :on-close="closeConfirm"
        >
          <template #actions>
            <Button variant="tertiary" :disabled="busy" label="キャンセル" @click="closeConfirm" />
            <Button
              :disabled="busy"
              :label="busy ? '変更中…' : '必須にする'"
              @click="setRequire2fa(true)"
            />
          </template>
        </Dialog>

        <Dialog
          :open="confirming === 'revoke-tokens'"
          title="このテナントの API トークンをすべて失効しますか？"
          description="ほかのメンバーと BOT のトークン、連携中のアプリの許可も含みます。この操作は取り消せません。ほかのテナントにも使えるトークンは、このテナントでだけ使えなくなります。"
          :on-close="closeConfirm"
        >
          <template #actions>
            <Button variant="tertiary" :disabled="busy" label="キャンセル" @click="closeConfirm" />
            <Button
              variant="danger"
              :disabled="busy"
              :label="busy ? '失効中…' : 'すべて失効'"
              @click="revokeTokens"
            />
          </template>
        </Dialog>
      </template>
    </div>

    <ReauthDialog :return-path="securityPath" />
  </div>
</template>
