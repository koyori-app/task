<script setup lang="ts">
import { Button, Skeleton } from '@koyori-app/ui-vue';
import { computed } from 'vue';

import UserAvatar from '@/components/UserAvatar.vue';
import { useTenantAuditLogsQuery } from '@/lib/api-vue-query';
import { auditActionLabel, auditDetail, auditTargetLabel } from '@/lib/tenant-audit-log';
import { isTenantAdmin } from '@/lib/tenant-permissions';
import type { Tenant } from '@/stores/tenant';

const props = defineProps<{ tenant: Tenant }>();

const canView = computed(() => isTenantAdmin(props.tenant));
const query = useTenantAuditLogsQuery(props.tenant.id, { enabled: canView });

/** 待っても直らない拒否。読めた分が残っていても出さない */
const denied = computed(() => {
  const error = query.error.value as { status?: number; message: string } | null;
  if (!canView.value) return 'role';
  if (error?.status !== 403) return null;
  return error.message === '2fa-setup-required' ? '2fa' : 'role';
});
/** 取り直しに失敗したままでは先頭が古いので、続きを読ませず取り直させる */
const stale = computed(() => query.isRefetchError.value);
const idle = computed(() => !query.isFetching.value);

const rows = computed(() =>
  query.data.value?.pages
    .flatMap((page) => page.logs)
    .map((log) => ({
      log,
      at: new Date(log.created_at).toLocaleString('ja-JP'),
      action: auditActionLabel(log),
      target: auditTargetLabel(log),
      detail: auditDetail(log),
    })),
);
</script>

<template>
  <div class="-mx-2 min-h-0 flex-1 overflow-auto px-2">
    <div class="mx-auto w-full max-w-5xl py-6">
      <h1 class="m-0 mb-6 text-2xl font-bold tracking-tight">監査ログ</h1>

      <p
        v-if="denied"
        class="rounded-[10px] border border-dashed p-3 text-sm text-muted-foreground"
        role="status"
      >
        <template v-if="denied === '2fa'">
          監査ログを見るには、あなた自身の 2 段階認証の設定が必要です。
          <a href="/settings/security" class="underline underline-offset-4">2 段階認証を設定する</a>
        </template>
        <template v-else>監査ログを見られるのは、テナントのオーナーと Admin だけです。</template>
      </p>

      <template v-else-if="rows">
        <div v-if="stale && idle" class="mb-4 flex flex-col items-start gap-2">
          <p role="alert" class="m-0 text-sm text-destructive">
            最新の記録を読み込めませんでした。
          </p>
          <Button variant="tertiary" label="再試行" @click="query.refetch()" />
        </div>
        <p v-if="rows.length === 0 && !stale" class="text-sm text-muted-foreground">
          記録はまだありません。
        </p>
        <ul v-else-if="rows.length > 0" class="divide-y overflow-hidden rounded-[10px] border">
          <li
            v-for="{ log, at, action, target, detail } in rows"
            :key="log.id"
            class="flex flex-col gap-1.5 p-4 text-sm"
          >
            <div class="flex flex-wrap items-center gap-x-3 gap-y-1">
              <span class="flex min-w-0 items-center gap-2 font-medium">
                <UserAvatar v-if="log.actor" :user="log.actor" size="md" decorative />
                <span class="min-w-0 break-words">{{ log.actor?.username ?? 'システム' }}</span>
              </span>
              <time :datetime="log.created_at" class="ml-auto text-xs text-muted-foreground">
                {{ at }}
              </time>
            </div>
            <p class="m-0 [overflow-wrap:anywhere]">
              {{ action }}<span class="text-muted-foreground">（対象: {{ target }}）</span>
            </p>
            <p v-if="detail" class="m-0 [overflow-wrap:anywhere]">{{ detail }}</p>
            <p
              v-if="log.ip_address || log.user_agent"
              class="m-0 flex flex-wrap gap-x-3 text-xs text-muted-foreground [overflow-wrap:anywhere]"
            >
              <span v-if="log.ip_address">IP アドレス: {{ log.ip_address }}</span>
              <span v-if="log.user_agent">User-Agent: {{ log.user_agent }}</span>
            </p>
          </li>
        </ul>

        <div
          v-if="query.isFetchNextPageError.value && idle"
          class="flex flex-col items-center gap-2 pt-4"
        >
          <p role="alert" class="m-0 text-sm text-destructive">続きを読み込めませんでした。</p>
          <Button variant="tertiary" label="再試行" @click="query.fetchNextPage()" />
        </div>
        <div v-else-if="query.hasNextPage.value && !stale" class="flex justify-center pt-4">
          <Button
            variant="tertiary"
            :label="query.isFetchingNextPage.value ? '読み込み中…' : 'さらに読み込む'"
            :disabled="query.isFetchingNextPage.value"
            @click="query.fetchNextPage()"
          />
        </div>
      </template>

      <div v-else-if="query.isError.value" class="flex flex-col items-start gap-2">
        <p role="alert" class="m-0 text-sm text-destructive">監査ログを読み込めませんでした。</p>
        <Button
          variant="tertiary"
          label="再試行"
          :disabled="query.isFetching.value"
          @click="query.refetch()"
        />
      </div>

      <Skeleton v-else height="12rem" />
    </div>
  </div>
</template>
