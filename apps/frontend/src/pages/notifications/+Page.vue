<script setup lang="ts">
import LoadErrorState from '@/components/LoadErrorState.vue';
import { Loader2 } from '@lucide/vue';
import { computed, ref } from 'vue';
import { useQueryClient } from '@tanstack/vue-query';
import { Button, Spinner, toast } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import {
  NOTIFICATIONS_PATH,
  useMarkAllNotificationsReadMutation,
  useMarkNotificationReadMutation,
  useNotificationsQuery,
  useTenantsQuery,
} from '@/lib/api-vue-query';
import { notificationHref, notificationText } from '@/lib/notifications';
import { relativeTime } from '@/lib/task-activity';
import { taskSeqKey } from '@/lib/task-display';

type NotificationItem = components['schemas']['NotificationItem'];

const queryClient = useQueryClient();
const notificationsQuery = useNotificationsQuery();
const tenantsQuery = useTenantsQuery();
const markRead = useMarkNotificationReadMutation();
const markAllRead = useMarkAllNotificationsReadMutation();

const notifications = computed(
  () => notificationsQuery.data.value?.pages.flatMap((page) => page.notifications) ?? [],
);
const unreadCount = computed(() => notificationsQuery.data.value?.pages[0]?.unread_count ?? 0);

// 通知はテナントをまたぐ。画面 URL に要る display_id はテナント一覧から引く
const tenantSlugs = computed(
  () => new Map((tenantsQuery.data.value ?? []).map((tenant) => [tenant.id, tenant.display_id])),
);

function hrefOf(item: NotificationItem) {
  const slug = item.project ? (tenantSlugs.value.get(item.project.tenant_id) ?? null) : null;
  return notificationHref(item, slug);
}

function titleOf(item: NotificationItem) {
  if (!item.task) return null;
  return item.project
    ? `${taskSeqKey(item.project.key, item.task.seq_id)} ${item.task.title}`
    : item.task.title;
}

// 一覧と未読数の両方を前方一致で取り直す
function refreshNotifications() {
  return queryClient.invalidateQueries({ queryKey: ['get', NOTIFICATIONS_PATH] });
}

const pendingIds = ref(new Set<string>());

async function markOneRead(item: NotificationItem) {
  if (item.read_at || pendingIds.value.has(item.id)) return;
  pendingIds.value.add(item.id);
  try {
    // shortcut: openapi.json に `{id}` の path 引数の宣言が無く、型が path を受け付けない。
    // 実行時は openapi-fetch が params.path で置き換える。backend の utoipa に params を足したら外す
    await markRead.mutateAsync({ params: { path: { id: item.id } } } as never);
    await refreshNotifications();
  } catch {
    toast.error('既読にできませんでした');
  } finally {
    pendingIds.value.delete(item.id);
  }
}

// 開いた通知は既読にする。遷移は止めず、結果も待たない
function onOpen(item: NotificationItem) {
  void markOneRead(item);
}

async function onMarkAllRead() {
  try {
    await markAllRead.mutateAsync({});
    await refreshNotifications();
  } catch {
    toast.error('既読にできませんでした');
  }
}
</script>

<template>
  <div class="mx-auto flex w-full max-w-3xl flex-col gap-6">
    <div class="flex items-center justify-between gap-4">
      <h1 class="text-2xl font-semibold tracking-tight">通知</h1>
      <Button
        variant="tertiary"
        label="すべて既読にする"
        :disabled="unreadCount === 0 || markAllRead.isPending.value"
        @click="onMarkAllRead"
      />
    </div>

    <div v-if="notificationsQuery.isLoading.value" class="flex justify-center py-8">
      <Loader2 class="h-6 w-6 animate-spin text-muted-foreground" aria-label="読み込み中" />
    </div>

    <LoadErrorState
      v-else-if="notificationsQuery.isError.value && !notifications.length"
      message="通知の読み込みに失敗しました"
      @retry="notificationsQuery.refetch()"
    />

    <p v-else-if="!notifications.length" class="py-8 text-center text-sm text-muted-foreground">
      通知はありません
    </p>

    <template v-else>
      <ul class="flex flex-col gap-2">
        <li
          v-for="item in notifications"
          :key="item.id"
          data-testid="notification-row"
          :data-unread="item.read_at ? undefined : 'true'"
          class="flex items-center gap-3 rounded-md border px-3 py-2"
        >
          <span
            class="size-2 shrink-0 rounded-full"
            :class="item.read_at ? '' : 'bg-primary'"
            aria-hidden="true"
          />
          <span v-if="!item.read_at" class="sr-only">未読</span>
          <component
            :is="hrefOf(item) ? 'a' : 'div'"
            :href="hrefOf(item) ?? undefined"
            class="flex min-w-0 flex-1 flex-col gap-0.5"
            :class="[
              item.read_at ? 'text-muted-foreground' : '',
              hrefOf(item) ? 'hover:underline' : '',
            ]"
            @click="hrefOf(item) && onOpen(item)"
          >
            <span v-if="titleOf(item)" class="truncate text-sm font-medium">{{
              titleOf(item)
            }}</span>
            <span class="text-sm">{{ notificationText(item) }}</span>
          </component>
          <span v-if="item.project" class="shrink-0 rounded bg-muted px-2 py-0.5 text-xs">{{
            item.project.key
          }}</span>
          <time
            :datetime="item.created_at"
            :title="new Date(item.created_at).toLocaleString('ja-JP')"
            class="shrink-0 text-xs text-muted-foreground"
            >{{ relativeTime(item.created_at) }}</time
          >
          <Button
            v-if="!item.read_at"
            variant="ghost"
            label="既読にする"
            aria-label="既読にする"
            :disabled="pendingIds.has(item.id)"
            @click="markOneRead(item)"
          />
        </li>
      </ul>

      <div
        v-if="notificationsQuery.isFetchNextPageError.value"
        class="flex flex-col items-center gap-2 pt-2"
      >
        <p role="alert" class="text-destructive text-sm">続きを読み込めませんでした</p>
        <Button
          variant="tertiary"
          label="もう一度読み込む"
          :disabled="notificationsQuery.isFetchingNextPage.value"
          @click="notificationsQuery.fetchNextPage()"
        />
      </div>

      <div v-else-if="notificationsQuery.hasNextPage.value" class="flex justify-center pt-2">
        <Button
          variant="tertiary"
          :disabled="notificationsQuery.isFetchingNextPage.value"
          :label="notificationsQuery.isFetchingNextPage.value ? '読み込み中…' : 'もっと見る'"
          @click="notificationsQuery.fetchNextPage()"
        >
          <template #icon
            ><Spinner v-if="notificationsQuery.isFetchingNextPage.value" hide-label
          /></template>
        </Button>
      </div>
    </template>
  </div>
</template>
