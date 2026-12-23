<script setup lang="ts">
import { usePageContext } from 'vike-vue/usePageContext';
import AccountSettingsNav from '@/components/settings/AccountSettingsNav.vue';
import DeveloperModeSection from '@/components/settings/DeveloperModeSection.vue';
import PreferencesSection from '@/components/settings/PreferencesSection.vue';
import ReviewSettingsSection from '@/components/settings/ReviewSettingsSection.vue';

const pageContext = usePageContext();
</script>

<template>
  <div class="mx-auto flex w-full max-w-5xl flex-col gap-6 py-6">
    <header class="flex flex-col gap-1">
      <h1 class="text-2xl font-bold">アカウント設定</h1>
    </header>

    <div class="flex flex-col gap-8 md:flex-row">
      <aside class="md:w-56 md:shrink-0">
        <AccountSettingsNav :current-path="pageContext.urlPathname" />
      </aside>

      <section class="flex min-w-0 flex-1 flex-col gap-6">
        <div class="flex flex-col gap-1">
          <h2 class="text-lg font-semibold">環境設定</h2>
          <p class="text-muted-foreground text-sm">この端末での使い心地を設定します。</p>
        </div>

        <PreferencesSection />
        <ReviewSettingsSection />
        <DeveloperModeSection />
      </section>
    </div>
  </div>
</template>
