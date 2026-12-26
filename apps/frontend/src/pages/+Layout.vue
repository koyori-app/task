<!-- https://vike.dev/Layout -->

<script setup lang="ts">
import AppSidebarSkeleton from '@/components/sidebar/AppSidebarSkeleton.vue';
import AppBreadcrumbs from '@/components/AppBreadcrumbs.vue';
import AppHeader from '@/components/AppHeader.vue';
import { useBreadcrumbs } from '@/composables/useBreadcrumbs';
import AppTenantRail from '@/components/tenant-rail/AppTenantRail.vue';
import TenantIcon from '@/components/tenant-rail/TenantIcon.vue';
import PendingInvitationsBanner from '@/components/tenants/PendingInvitationsBanner.vue';
import { tenantStatusLabel } from '@/lib/tenant-status-label';
import { useTenantStore } from '@/stores/tenant';
import { Alert, Button, Drawer, Toaster } from '@koyori-app/ui-vue';
import { PhSidebarSimple } from '@phosphor-icons/vue';
import { defaultDocument, useEventListener, useMediaQuery } from '@vueuse/core';
import EmailNotVerified from '@/components/auth/EmailNotVerified.vue';
import SessionExpiredNotice from '@/components/auth/SessionExpiredNotice.vue';
import ExternalLinkGuard from '@/components/ExternalLinkGuard.vue';
import IdCopyMenu from '@/components/IdCopyMenu.vue';
import { useAuthSession } from '@/composables/useAuthSession';
import { sessionRedirectHeld, sessionRedirectOnHold } from '@/lib/api-vue-query';
import { AUTH_PAGE_PATHS } from '@/lib/auth-pages';
import { ClientOnly } from 'vike-vue/ClientOnly';
import { usePageContext } from 'vike-vue/usePageContext';
import { computed, defineAsyncComponent, ref } from 'vue';

const TanStackDevtools = import.meta.env.DEV
  ? defineAsyncComponent(() => import('@/components/devtools/TanStackDevtoolsClient.vue'))
  : null;
const isDev = import.meta.env.DEV;

const pageContext = usePageContext();
const breadcrumbs = useBreadcrumbs(() => pageContext);
// サインイン前に開くページ。認証ガードを外さないと /signin へ飛ばされる
const isAuthPage = computed(() => AUTH_PAGE_PATHS.includes(pageContext.urlPathname));

const { meQuery, logout, isTransientError, retryMe, sessionExpired } = useAuthSession({
  guard: computed(() => !isAuthPage.value),
});

const isEmailVerified = computed(() => meQuery.data.value?.email_verified ?? true);
// 未保存を持つ画面（共同編集）が止めている間は、別のタブで替わった先のアカウントがメール未確認でも
// 本文を差し替えない。差し替えると編集画面が外れ、元のアカウントを待つ送信待ちを失う
const showEmailNotVerified = computed(
  () => !!meQuery.data.value && !isEmailVerified.value && !sessionRedirectHeld(),
);

// ---- サイドバーの開閉 ----
// 広い画面は常設で、サイドバーの下端のボタン（と Ctrl/⌘+B）がアイコンだけの表示（rail）を切り替える。
// 狭い画面はモーダルの Drawer で、本文の上の帯の開閉ボタンが Drawer を開け閉めする。
const isMobile = useMediaQuery('(max-width: 768px)');
// rail は cookie に残す。名前と値は旧サイドバーのものを引き継ぐ（sidebar_state=false が畳んだ状態 = rail）
const SIDEBAR_COOKIE = 'sidebar_state';
const rail = ref(defaultDocument?.cookie.includes(`${SIDEBAR_COOKIE}=false`) ?? false);
// 狭い画面の Drawer はページを覆うので、開いた状態は残さない
const drawerOpen = ref(false);
const sidebarRail = computed(() => !isMobile.value && rail.value);

function setRail(value: boolean) {
  rail.value = value;
  document.cookie = `${SIDEBAR_COOKIE}=${!value}; path=/; max-age=${60 * 60 * 24 * 7}`;
}

function toggleSidebar() {
  if (isMobile.value) drawerOpen.value = !drawerOpen.value;
  else setRail(!rail.value);
}

useEventListener('keydown', (event: KeyboardEvent) => {
  if (event.key === 'b' && (event.metaKey || event.ctrlKey)) {
    event.preventDefault();
    toggleSidebar();
  }
});

// 狭い画面の本文の上の帯に出す今のテナント。文言はサイドバーの見出しと揃える
const tenantStore = useTenantStore();
const currentTenantLabel = computed(() =>
  tenantStatusLabel({
    loading: tenantStore.isLoading,
    error: tenantStore.error,
    tenants: tenantStore.tenants,
    selected: tenantStore.selectedTenant,
  }),
);

const AppSidebar = defineAsyncComponent(() => import('@/components/sidebar/AppSidebar.vue'));
</script>

<template>
  <ClientOnly v-if="isDev && TanStackDevtools">
    <component :is="TanStackDevtools" />
  </ClientOnly>
  <!-- 一時的な失敗ではサインイン画面へ飛ばさず、今のセッションを保って再試行を出す -->
  <div
    v-if="!isAuthPage && (sessionExpired || isTransientError)"
    class="fixed inset-x-0 top-0 z-50 p-2"
  >
    <SessionExpiredNotice v-if="sessionExpired" :on-hold="sessionRedirectOnHold" />
    <Alert v-else message="サーバーに接続できませんでした。" :onRetry="retryMe" />
  </div>
  <slot v-if="isAuthPage" />
  <div
    v-else-if="meQuery.isPending.value"
    class="flex min-h-svh items-center justify-center text-muted-foreground text-sm"
  >
    読み込み中…
  </div>
  <EmailNotVerified
    v-else-if="showEmailNotVerified"
    :email="meQuery.data.value!.email"
    @logout="logout"
  />
  <!--
    左からテナントのレール、サイドバー、本文を横に並べ、スクロールは本文だけにする。
    広い画面では本文の上に帯（検索・設定・ユーザー）を置く。レールとサイドバーは画面の上端まで届く。
    狭い画面ではレールとサイドバーを Drawer に入れて横に並べる（幅 320px）。
    外枠（レール・サイドバー）は surface、本文は一段沈んだ pane の面にし、境目は線ではなく面の色と左上の角丸で分ける。
  -->
  <div v-else-if="meQuery.data.value" class="flex h-svh overflow-hidden bg-background">
    <div class="flex shrink-0 [--koyori-drawer-width:20rem]">
      <Drawer
        label="ナビゲーション"
        placement="left"
        :modal="isMobile"
        :open="drawerOpen"
        @close="drawerOpen = false"
      >
        <!-- modal の dialog は縦並びなので、横並びはこの入れ物が持つ。
             Sidebar 自身の枠と角丸は消し、レールとサイドバーは同じ面に続ける -->
        <div
          class="flex h-full min-h-0 [--koyori-sidebar-border:0] [--koyori-sidebar-radius:0]"
          data-slot="app-navigation"
        >
          <AppTenantRail @close="drawerOpen = false" />
          <div class="flex min-h-0" :class="isMobile ? 'min-w-0 flex-1' : 'shrink-0'">
            <Suspense>
              <AppSidebar
                :rail="sidebarRail"
                :hide-user="!isMobile"
                @update:rail="setRail"
                @close="drawerOpen = false"
              />
              <template #fallback>
                <AppSidebarSkeleton :rail="sidebarRail" />
              </template>
            </Suspense>
          </div>
        </div>
      </Drawer>
    </div>
    <div class="flex min-h-0 min-w-0 flex-1 flex-col">
      <!-- 狭い画面では隠すだけにして、ページが差し込む先（#app-header-search）を残す -->
      <AppHeader v-show="!isMobile" :on-logout="logout" />
      <!-- 角丸は本文の面の左上だけ。overflow で中身（貼り付く見出しなど）も角の内側に切る -->
      <main
        class="relative flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto bg-pane"
        :class="isMobile ? '' : 'rounded-tl-[28px]'"
      >
        <header class="flex shrink-0 items-center gap-2" :class="isMobile ? 'h-12' : 'h-16'">
          <div class="flex w-full min-w-0 items-center gap-2 px-4">
            <Button
              v-if="isMobile"
              variant="ghost"
              ariaLabel="サイドバーを開閉"
              :ariaExpanded="drawerOpen"
              ariaControls="app-sidebar"
              @click="toggleSidebar"
            >
              <template #icon><PhSidebarSimple /></template>
            </Button>
            <!-- 狭い画面はパンくずの代わりに今のテナントを出す。押すと Drawer を開く -->
            <button
              v-if="isMobile"
              type="button"
              class="flex min-w-0 items-center gap-2 rounded-md px-1 py-1 font-medium text-sm hover:bg-accent"
              aria-haspopup="dialog"
              aria-controls="app-sidebar"
              data-slot="current-tenant"
              @click="drawerOpen = true"
            >
              <TenantIcon :tenant="tenantStore.selectedTenant" :size="24" />
              <span class="truncate">{{ currentTenantLabel }}</span>
            </button>
            <AppBreadcrumbs v-else v-bind="breadcrumbs" />
            <!-- ページが右端に出す操作（新規タスクなど）を差し込む口 -->
            <div
              id="app-header-actions"
              class="ml-auto flex shrink-0 items-center gap-2 empty:hidden"
            />
          </div>
        </header>
        <!-- 高さいっぱいに収めて中でスクロールするページ（data-fill-height）のときだけ、高さを本文の面に収める。
             ほかのページは中身の高さのまま伸び、本文の面がスクロールする -->
        <!-- 高さを閉じ込めて一覧の中だけをスクロールさせるのは広い画面だけ。狭い画面（Drawer に切り替わる幅）では、
             上の検索や絞り込みが固定されると一覧の見える範囲が小さすぎるので、ページ全体をスクロールさせる -->
        <div
          class="flex flex-1 flex-col gap-4 p-4 pt-0 min-[769px]:has-[>[data-fill-height]]:min-h-0"
        >
          <PendingInvitationsBanner />
          <slot />
        </div>
      </main>
    </div>
  </div>
  <Toaster />
  <ExternalLinkGuard />
  <IdCopyMenu @select="drawerOpen = false" />
</template>
