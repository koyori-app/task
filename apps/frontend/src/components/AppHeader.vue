<script setup lang="ts">
import { PhGear } from '@phosphor-icons/vue';
import { usePageContext } from 'vike-vue/usePageContext';
import { computed } from 'vue';

import AppHeaderSearch from '@/components/AppHeaderSearch.vue';
import SidebarUserPanel from '@/components/sidebar/SidebarUserPanel.vue';
import { useAuthStore } from '@/stores/auth';

/**
 * 本文の面の上に置く帯（見た目の試作）。中央にタスクの検索、右に設定とユーザーを置く。広い画面だけに出す。
 *
 * 中央の `#app-header-search` は、ページが自分の検索欄を差し込む口（Teleport の先）。
 * 差し込みが無いページでは、テナントを横断する検索（AppHeaderSearch）を出す。
 */
defineProps<{ onLogout?: () => void | Promise<void> }>();

const pageContext = usePageContext();
const authStore = useAuthStore();
const user = computed(() => ({
  name: authStore.user?.username ?? 'User',
  email: authStore.user?.email ?? '',
  avatar: authStore.user?.avatar_url ?? '',
}));
const isAccountSettings = computed(() => /^\/settings(\/|$)/.test(pageContext.urlPathname));
</script>

<template>
  <header class="flex h-14 shrink-0 items-center gap-4 px-4" data-slot="app-header">
    <!-- 左右を同じ幅にして中央の検索を真ん中に置く。右の中身（設定・ユーザー）は縮めない -->
    <div class="min-w-0 flex-1 basis-0" />
    <div class="min-w-0 flex-[0_1_40rem]" role="search">
      <div id="app-header-search" class="flex min-w-0 empty:hidden" />
      <!-- ページの検索欄が差し込まれている間は隠す（同じ場所に検索が 2 つ並ばないように） -->
      <div class="[#app-header-search:not(:empty)~&]:hidden" data-slot="app-header-default-search">
        <AppHeaderSearch />
      </div>
    </div>
    <div class="flex min-w-fit flex-1 basis-0 items-center justify-end gap-1">
      <a
        href="/settings/profile"
        aria-label="アカウント設定"
        title="アカウント設定"
        class="flex size-9 items-center justify-center rounded-full text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring"
        :class="isAccountSettings ? 'bg-accent text-foreground' : ''"
        :aria-current="isAccountSettings ? 'page' : undefined"
      >
        <PhGear class="size-4.5" />
      </a>
      <SidebarUserPanel :user="user" :on-logout="onLogout" chip />
    </div>
  </header>
</template>
