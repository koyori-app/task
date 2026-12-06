<script setup lang="ts">
/**
 * 描画済みの本文（`.kfm-content`）の外部リンクを、新しいタブで開く前に確認する。
 * クリックは捕捉段階で拾い、shadow DOM（mermaid の図）の中のリンクも composedPath で見る。
 * 編集中の本文のリンクは、エディタのプラグイン（link-open.ts）が同じ openLink で開く
 */
import { Button, Checkbox, Dialog } from '@koyori-app/ui-vue';
import { defaultDocument, useEventListener } from '@vueuse/core';
import { ref, watch } from 'vue';

import {
  cancelPending,
  confirmPending,
  openLink,
  pendingExternal as pending,
} from '@/composables/useExternalLinkGuard';
import { classifyLink } from '@/lib/external-link';
import { KFM_CONTENT_CLASS } from '@/lib/remark-gfm/content-class';

const remember = ref(false);
watch(pending, () => (remember.value = false));

function onClick(event: MouseEvent) {
  if (event.defaultPrevented || event.button !== (event.type === 'click' ? 0 : 1)) return;
  const path = event.composedPath().filter((node): node is Element => node instanceof Element);
  const anchor = path.find(
    (element) =>
      element.localName === 'a' &&
      (element.hasAttribute('href') || element.hasAttribute('xlink:href')),
  );
  if (!anchor || !path.some((element) => element.classList.contains(KFM_CONTENT_CLASS))) return;
  if ((anchor as HTMLElement).isContentEditable) return;
  const href = anchor.getAttribute('href') ?? anchor.getAttribute('xlink:href')!;
  if (classifyLink(href, location.href)?.kind !== 'external') return;
  event.preventDefault();
  openLink(href);
}

useEventListener(defaultDocument, ['click', 'auxclick'], onClick, { capture: true });
</script>

<template>
  <Dialog
    :open="pending !== null"
    title="外部のサイトを開きますか？"
    :description="
      pending ? `このリンクは、このサイトの外（${pending.host}）へ移動します。` : undefined
    "
    :on-close="cancelPending"
  >
    <div v-if="pending" class="flex flex-col gap-3">
      <p class="text-sm break-all" data-external-link-url>{{ pending.url }}</p>
      <Checkbox
        :label="`${pending.host} は今後確認しない`"
        :checked="remember"
        :on-checked-change="(checked: boolean) => (remember = checked)"
      />
    </div>
    <template #actions>
      <Button
        type="button"
        variant="tertiary"
        label="キャンセル"
        autofocus
        @click="cancelPending"
      />
      <Button type="button" label="開く" @click="confirmPending(remember)" />
    </template>
  </Dialog>
</template>
