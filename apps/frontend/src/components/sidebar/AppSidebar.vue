<script setup lang="ts">
import { Sidebar } from '@koyori-app/ui-vue';
import { useExperimentFlag } from '@/composables/useLocalSettings';
import { useRouteAlignedTenantId } from '@/composables/useRouteAlignedTenantId';
import { useTenantStore } from '@/stores/tenant';
import { isTenantAdmin } from '@/lib/tenant-permissions';
import { useMeQuery, useProjectsQuery, useUnreadNotificationCountQuery } from '@/lib/api-vue-query';
import { unreadBadge } from '@/lib/notifications';
import { usePageContext } from 'vike-vue/usePageContext';
import { navigate } from 'vike/client/router';
import { computed, watch } from 'vue';

import {
  Bell,
  Calendar,
  ChartGantt,
  ChevronsLeft,
  ChevronsRight,
  House,
  ListTodo,
} from '@lucide/vue';
import NavMain from '@/components/sidebar/NavMain.vue';
import NavAdmin from '@/components/sidebar/NavAdmin.vue';
import NavProjects from '@/components/sidebar/NavProjects.vue';
import { shouldCloseSidebarOnNavigate } from '@/components/sidebar/sidebar-navigation';
import SidebarTenantHeader from '@/components/sidebar/SidebarTenantHeader.vue';
import SidebarUserPanel from '@/components/sidebar/SidebarUserPanel.vue';
import { useAuthSession } from '@/composables/useAuthSession';
import { tenantStatusLabel } from '@/lib/tenant-status-label';
import { useAuthStore } from '@/stores/auth';

defineProps<{
  /** アイコンだけの表示（広い画面の畳んだ状態）。状態は呼び出し側が持つ */
  rail?: boolean;
  /** 下端のユーザーを出さない（広い画面ではヘッダーが持つ） */
  hideUser?: boolean;
}>();

const emit = defineEmits<{
  'update:rail': [rail: boolean];
  /** ナビから遷移した。狭い画面ではサイドバー（Drawer）を閉じる */
  close: [];
}>();

const pageContext = usePageContext();
const meQuery = useMeQuery();
const tenantStore = useTenantStore();

const routeTenantSlug = computed(() => {
  const { tenant } = pageContext.routeParams;
  return typeof tenant === 'string' ? tenant : '';
});

// テナント外のページ（/settings/... など）では、レールで選んでいるテナントのナビを出す
const tenantSlug = computed(
  () => routeTenantSlug.value || (tenantStore.selectedTenant?.display_id ?? ''),
);

// ガントは arc が alpha なので、実験的機能の「ガントチャート」を有効にした人にだけ出す。
// 残った値は SSR で読めないので、mount の後に出る（useExperimentFlag が mount の前は既定値＝無効を返す）
const showGantt = useExperimentFlag('koyoriArcIntegration');

const myTasksUrl = computed(() => (tenantSlug.value ? `/${tenantSlug.value}/my-tasks` : '#'));

const routeAlignedTenantId = useRouteAlignedTenantId(
  computed(() => tenantStore.tenants),
  tenantSlug,
);

const projectsQuery = useProjectsQuery(routeAlignedTenantId);
// 共有プロジェクトを作れるのはテナントのオーナーと Admin だけ（作成 API が他は 403 にする）
const canCreateProject = computed(() =>
  isTenantAdmin(tenantStore.tenants.find((tenant) => tenant.id === routeAlignedTenantId.value)),
);
const unreadCountQuery = useUnreadNotificationCountQuery();
const isAdmin = computed(() => meQuery.data.value?.is_admin === true);

const tenantLabel = computed(() =>
  tenantStatusLabel({
    loading: tenantStore.isLoading,
    error: tenantStore.error,
    tenants: tenantStore.tenants,
    selected: tenantStore.selectedTenant,
  }),
);

const authStore = useAuthStore();
const { logout } = useAuthSession();
const user = computed(() => ({
  name: authStore.user?.username ?? 'User',
  email: authStore.user?.email ?? '',
  avatar: authStore.user?.avatar_url ?? '',
}));

const navProjects = computed(() => projectsQuery.data.value ?? []);

const navProjectsLoading = computed(
  () =>
    projectsQuery.isLoading.value ||
    (Boolean(tenantSlug.value) && routeAlignedTenantId.value === null && tenantStore.isLoading),
);

watch(routeTenantSlug, (slug) => void tenantStore.loadTenants(slug || undefined), {
  immediate: true,
});

function retryProjects() {
  void projectsQuery.refetch();
}

// ---- プロジェクト作成導線（編集・削除は各プロジェクトの設定ページへ集約） ----
function onCreateProject() {
  // 作成ボタンはリンクではないので、本文のイベント委譲では閉じられない
  emit('close');
  void navigate(`/${tenantSlug.value}/projects/new`);
}

const data = computed(() => ({
  navMain: [
    {
      title: 'ホーム',
      url: tenantSlug.value ? `/${tenantSlug.value}` : '/',
      icon: House,
      isActive: pageContext.urlPathname === `/${tenantSlug.value}`,
    },
    {
      title: 'My Tasks',
      url: myTasksUrl.value,
      icon: ListTodo,
      isActive: pageContext.urlPathname === `/${pageContext.routeParams.tenant}/my-tasks`,
    },
    {
      title: '通知',
      url: '/notifications',
      icon: Bell,
      isActive: pageContext.urlPathname === '/notifications',
      badge: unreadBadge(unreadCountQuery.data.value ?? 0),
    },
    {
      title: 'カレンダー',
      url: tenantSlug.value ? `/${tenantSlug.value}/calendar` : '#',
      icon: Calendar,
      isActive: pageContext.urlPathname === `/${pageContext.routeParams.tenant}/calendar`,
    },
    ...(showGantt.value
      ? [
          {
            title: 'ガント',
            url: tenantSlug.value ? `/${tenantSlug.value}/gantt` : '#',
            icon: ChartGantt,
            isActive: pageContext.urlPathname === `/${pageContext.routeParams.tenant}/gantt`,
          },
        ]
      : []),
  ],
}));

/**
 * ナビから遷移したら狭い画面のサイドバーを閉じる（判定は sidebar-navigation に切り出し）。
 * Sidebar の根の要素に付け、本文のリンクの click を委譲で拾う。
 */
function closeOnNavigate(event: MouseEvent) {
  if (shouldCloseSidebarOnNavigate(event)) emit('close');
}
</script>

<template>
  <Sidebar id="app-sidebar" label="ナビゲーション" :rail="rail" @click="closeOnNavigate">
    <template #header>
      <SidebarTenantHeader
        :tenant="tenantStore.selectedTenant"
        :label="tenantLabel"
        :rail="rail"
        @close="emit('close')"
      />
    </template>
    <!-- カードのリンクも Sidebar の中の <a> なので、closeOnNavigate が狭い画面の Drawer を閉じる -->
    <!-- 広い画面（ユーザーはヘッダーが持つ）では、下端に畳むボタンを置く。Sidebar に rail-change を渡さないので、
         見出しに乗せたときだけ出る畳むボタンは出ない。狭い画面の Drawer は畳めないので、ユーザーを出す -->
    <template #footer>
      <SidebarUserPanel v-if="!hideUser" :user="user" :on-logout="logout" :rail="rail" />
      <button
        v-else
        type="button"
        class="flex h-9 items-center gap-2 rounded-full text-sm text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        :class="rail ? 'w-9 justify-center' : 'w-full px-3'"
        :aria-label="rail ? 'サイドバーを広げる' : undefined"
        :title="rail ? 'サイドバーを広げる' : undefined"
        aria-controls="app-sidebar"
        data-sidebar-collapse
        @click="emit('update:rail', !rail)"
      >
        <component
          :is="rail ? ChevronsRight : ChevronsLeft"
          class="size-4 shrink-0"
          aria-hidden="true"
        />
        <span v-if="!rail">サイドバーを縮小</span>
      </button>
    </template>
    <!-- テナントが決まらない（読み込み中・所属テナントが無い）うちはリンク先も一覧も作れないので、
           テナント依存のナビ自体を出さない。 -->
    <NavMain v-if="tenantSlug" :items="data.navMain" />
    <NavProjects
      v-if="tenantSlug"
      :tenant-slug="tenantSlug"
      :projects="navProjects"
      :current-path="pageContext.urlPathname"
      :loading="navProjectsLoading"
      :error="projectsQuery.isError.value"
      :show-gantt="showGantt"
      :can-create="canCreateProject"
      @retry="retryProjects"
      @create="onCreateProject"
    />
    <NavAdmin v-if="isAdmin" :current-path="pageContext.urlPathname" />
  </Sidebar>
</template>
