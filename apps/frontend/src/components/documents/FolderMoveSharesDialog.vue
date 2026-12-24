<script setup lang="ts">
import { Button, Dialog } from '@koyori-app/ui-vue';
import type { FolderMoveShares } from '@/lib/drive-folder-move';

/**
 * フォルダの移動で共有が消えることへの同意の dialog。
 * 数と種類（公開リンクがあるか）と、置き場のフォルダ名を見せる。宛先の利用者やリンクの
 * トークンはサーバーも返さない。開くたびに `v-if` でマウントすること。
 */
defineProps<{ shares: FolderMoveShares }>();
const emit = defineEmits<{ confirm: []; cancel: [] }>();
</script>

<template>
  <Dialog
    :open="true"
    title="共有を取り消して移しますか？"
    description="移すとプロジェクトが変わります。このフォルダと配下についている共有は、移す前に取り消されます。"
    :on-close="() => emit('cancel')"
  >
    <div class="flex flex-col gap-3 text-sm">
      <ul class="list-disc pl-5" data-testid="folder-move-shares-summary">
        <li>利用者を指定した共有 {{ shares.user_count }} 件</li>
        <li>公開リンク {{ shares.public_link_count }} 件</li>
      </ul>
      <p v-if="shares.public_link_count > 0" role="alert" class="text-destructive">
        公開リンクは取り消すと、URL を知っている人も開けなくなります。
      </p>
      <div>
        <p class="mb-1 font-medium">共有のあるフォルダ</p>
        <ul class="list-disc pl-5" data-testid="folder-move-shares-folders">
          <li v-for="folder in shares.folders" :key="folder.id">
            {{ folder.name }}（利用者 {{ folder.user_count }}・公開リンク
            {{ folder.public_link_count }}）
          </li>
        </ul>
      </div>
    </div>
    <template #actions>
      <Button type="button" variant="tertiary" label="キャンセル" @click="emit('cancel')" />
      <Button type="button" label="共有を取り消して移す" @click="emit('confirm')" />
    </template>
  </Dialog>
</template>
