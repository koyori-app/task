<script setup lang="ts">
import { computed } from 'vue';
import { Button, Dialog } from '@koyori-app/ui-vue';
import type { FolderMoveConsent } from '@/lib/drive-folder-move';

/**
 * フォルダの移動で共有が絡むことへの同意の dialog。二種類ある。
 * - 動かす側の共有: 移す前に取り消される
 * - 移し先の共有: 取り消されず、移した中身がその共有から見えるようになる
 * 数と種類（公開リンクがあるか）と、置き場のフォルダ名を見せる。宛先の利用者やリンクの
 * トークンはサーバーも返さない。開くたびに `v-if` でマウントすること。
 */
const props = defineProps<{ consent: FolderMoveConsent }>();
const emit = defineEmits<{ confirm: []; cancel: [] }>();

const title = computed(() => {
  const { sourceShares, destinationShares } = props.consent;
  if (sourceShares && destinationShares)
    return '共有を取り消し、共有されたフォルダの下へ移しますか？';
  if (destinationShares) return '共有されたフォルダの下へ移しますか？';
  return '共有を取り消して移しますか？';
});
const confirmLabel = computed(() =>
  props.consent.sourceShares ? '共有を取り消して移す' : '共有されたフォルダへ移す',
);
</script>

<template>
  <Dialog
    :open="true"
    :title="title"
    description="移すとプロジェクトが変わります。このフォルダ、または移し先に共有があります。"
    :on-close="() => emit('cancel')"
  >
    <div class="flex flex-col gap-4 text-sm">
      <section v-if="consent.sourceShares" data-testid="folder-move-source-shares">
        <p class="mb-1 font-medium">このフォルダと配下の共有は、移す前に取り消されます</p>
        <ul class="list-disc pl-5">
          <li>利用者を指定した共有 {{ consent.sourceShares.user_count }} 件</li>
          <li>公開リンク {{ consent.sourceShares.public_link_count }} 件</li>
        </ul>
        <p
          v-if="consent.sourceShares.public_link_count > 0"
          role="alert"
          class="mt-1 text-destructive"
        >
          公開リンクは取り消すと、URL を知っている人も開けなくなります。
        </p>
        <ul class="mt-1 list-disc pl-5">
          <li v-for="folder in consent.sourceShares.folders" :key="folder.id">
            {{ folder.name }}（利用者 {{ folder.user_count }}・公開リンク
            {{ folder.public_link_count }}）
          </li>
        </ul>
      </section>
      <section v-if="consent.destinationShares" data-testid="folder-move-destination-shares">
        <p class="mb-1 font-medium">
          移し先には共有があります。共有は取り消されず、移した中身がその共有から見えるようになります
        </p>
        <ul class="list-disc pl-5">
          <li>利用者を指定した共有 {{ consent.destinationShares.user_count }} 件</li>
          <li>公開リンク {{ consent.destinationShares.public_link_count }} 件</li>
        </ul>
        <p
          v-if="consent.destinationShares.public_link_count > 0"
          role="alert"
          class="mt-1 text-destructive"
        >
          公開リンクの URL を知っている人にも、移した中身が見えます。
        </p>
        <ul class="mt-1 list-disc pl-5">
          <li v-for="folder in consent.destinationShares.folders" :key="folder.id">
            {{ folder.name }}（利用者 {{ folder.user_count }}・公開リンク
            {{ folder.public_link_count }}）
          </li>
        </ul>
      </section>
    </div>
    <template #actions>
      <Button type="button" variant="tertiary" label="キャンセル" @click="emit('cancel')" />
      <Button type="button" :label="confirmLabel" @click="emit('confirm')" />
    </template>
  </Dialog>
</template>
