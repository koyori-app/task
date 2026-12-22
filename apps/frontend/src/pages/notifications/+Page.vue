<script setup lang="ts">
import LoadErrorState from '@/components/LoadErrorState.vue';
import { Check, Loader2 } from '@lucide/vue';
import { computed, ref } from 'vue';
import { useQueries, useQueryClient } from '@tanstack/vue-query';
import { Button, Spinner, toast } from '@koyori-app/ui-vue';
import type { components } from '@/generated/api';
import {
  LIST_PROJECTS_PATH,
  NOTIFICATIONS_PATH,
  fetchClient,
  useMarkAllNotificationsReadMutation,
  useMarkNotificationReadMutation,
  useNotificationsQuery,
  useTenantsQuery,
} from '@/lib/api-vue-query';
import { notificationHref, notificationText } from '@/lib/notifications';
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

// プロジェクトのアイコンと名前を出すため、テナントごとのプロジェクト一覧を引く
type ProjectInfo = components['schemas']['ProjectResponse'];
const projectQueries = useQueries({
  queries: computed(() =>
    (tenantsQuery.data.value ?? []).map((tenant) => ({
      queryKey: [
        'get',
        LIST_PROJECTS_PATH,
        { params: { path: { tenant_id: tenant.id } } },
      ] as const,
      queryFn: async () => {
        const { data, error } = await fetchClient.GET(LIST_PROJECTS_PATH, {
          params: { path: { tenant_id: tenant.id } },
        });
        if (error) throw error;
        return Array.isArray(data) ? data : [];
      },
      staleTime: 60_000,
      retry: false,
    })),
  ),
});
const projectById = computed(() => {
  const map = new Map<string, ProjectInfo>();
  for (const query of projectQueries.value) {
    for (const project of (query.data as ProjectInfo[] | undefined) ?? [])
      map.set(project.id, project);
  }
  return map;
});
function projectOf(item: NotificationItem) {
  return item.project ? (projectById.value.get(item.project.id) ?? null) : null;
}

/** 期限通知の生の日時（「2026/12/22 9:00:00」）は短く読みやすい形に直して出す */
function textOf(item: NotificationItem) {
  if (item.notification_type !== 'deadline_soon') return notificationText(item);
  // 古い行は payload や欄が欠けることがある。null を渡すと 1970 年になるので、値の型も見る
  const kind = item.payload?.kind;
  const deadline = item.payload?.deadline;
  const label = kind === 'soft' ? '仮締め' : kind === 'hard' ? 'Deadline' : '期限';
  const at = new Date(
    typeof deadline === 'string' || typeof deadline === 'number' ? deadline : NaN,
  );
  if (Number.isNaN(at.getTime())) return `${label}が近づいています`;
  return `${label}が近づいています（${at.toLocaleString('ja-JP', { month: 'numeric', day: 'numeric', hour: 'numeric', minute: '2-digit' })}）`;
}

/** 日付ごとのまとまり。今日・昨日はその名で、それ以外は M月D日 */
const dayGroups = computed(() => {
  const today = new Date();
  const startOfDay = (d: Date) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime();
  const todayStart = startOfDay(today);
  const groups: { key: string; label: string; items: NotificationItem[] }[] = [];
  for (const item of notifications.value) {
    const at = new Date(item.created_at);
    const day = startOfDay(at);
    const key = `${at.getFullYear()}-${at.getMonth() + 1}-${at.getDate()}`;
    let group = groups.find((g) => g.key === key);
    if (!group) {
      const diff = Math.round((todayStart - day) / 86_400_000);
      const label =
        diff === 0
          ? '今日'
          : diff === 1
            ? '昨日'
            : at.toLocaleDateString('ja-JP', { month: 'long', day: 'numeric' });
      group = { key, label, items: [] };
      groups.push(group);
    }
    group.items.push(item);
  }
  return groups;
});

function timeOf(item: NotificationItem) {
  return new Date(item.created_at).toLocaleTimeString('ja-JP', {
    hour: '2-digit',
    minute: '2-digit',
  });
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
    await markRead.mutateAsync({ params: { path: { id: item.id } } });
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
  <div class="mx-auto flex w-full max-w-5xl flex-col gap-6 py-6">
    <div class="flex items-center justify-between gap-4">
      <h1 class="text-2xl font-bold">通知</h1>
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
      <!-- タスク一覧と同じく、角丸 20px の面の中に行を並べ、行の上で背景を変える。日付ごとにまとめる -->
      <section v-for="group in dayGroups" :key="group.key" class="flex flex-col gap-2">
        <h2 class="px-1 text-xs font-medium text-muted-foreground">{{ group.label }}</h2>
        <ul class="rounded-[20px] bg-background px-2 py-1">
          <li
            v-for="item in group.items"
            :key="item.id"
            data-testid="notification-row"
            :data-unread="item.read_at ? undefined : 'true'"
            class="flex items-start gap-3 rounded-xl px-3 py-3 transition-colors hover:bg-accent motion-reduce:transition-none"
          >
            <!-- どのプロジェクトの通知かがひと目で分かるよう、プロジェクトのアイコンを出す -->
            <span
              class="mt-0.5 grid size-8 shrink-0 place-items-center overflow-hidden rounded-lg bg-fill text-sm"
              aria-hidden="true"
            >
              <img
                v-if="projectOf(item)?.icon_url"
                :src="projectOf(item)!.icon_url!"
                alt=""
                class="size-full object-cover"
              />
              <template v-else>{{
                projectOf(item)?.icon_emoji ||
                Array.from(projectOf(item)?.name ?? item.project?.key ?? '・')[0]
              }}</template>
            </span>
            <component
              :is="hrefOf(item) ? 'a' : 'div'"
              :href="hrefOf(item) ?? undefined"
              class="flex min-w-0 flex-1 flex-col gap-0.5"
              :class="hrefOf(item) ? 'hover:underline' : ''"
              @click="hrefOf(item) && onOpen(item)"
            >
              <span class="flex min-w-0 items-center gap-2">
                <span
                  v-if="!item.read_at"
                  class="size-1.5 shrink-0 rounded-full bg-lead"
                  aria-hidden="true"
                />
                <span v-if="!item.read_at" class="sr-only">未読</span>
                <span
                  v-if="titleOf(item)"
                  class="truncate text-sm"
                  :class="item.read_at ? 'text-muted-foreground' : 'font-medium'"
                  >{{ titleOf(item) }}</span
                >
                <!-- タスクの無い通知は本文が題そのもの。折り返して全文を読めるようにする -->
                <span
                  v-else
                  class="text-sm"
                  :class="item.read_at ? 'text-muted-foreground' : 'font-medium'"
                  >{{ textOf(item) }}</span
                >
              </span>
              <span
                v-if="titleOf(item)"
                class="text-sm"
                :class="
                  item.read_at ? 'text-muted-foreground' : 'text-(--koyori-color-text-secondary)'
                "
                >{{ textOf(item) }}</span
              >
            </component>
            <div class="flex shrink-0 items-center gap-2 pt-0.5">
              <span
                v-if="projectOf(item)?.name ?? item.project?.key"
                class="text-xs text-muted-foreground"
                >{{ projectOf(item)?.name ?? item.project?.key }}</span
              >
              <time
                :datetime="item.created_at"
                :title="new Date(item.created_at).toLocaleString('ja-JP')"
                class="w-10 text-right text-xs text-muted-foreground tabular-nums"
                >{{ timeOf(item) }}</time
              >
              <Button
                v-if="!item.read_at"
                variant="ghost"
                ariaLabel="既読にする"
                :disabled="pendingIds.has(item.id)"
                @click="markOneRead(item)"
              >
                <template #icon><Check class="size-4" /></template>
              </Button>
              <span v-else class="size-8" aria-hidden="true" />
            </div>
          </li>
        </ul>
      </section>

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
