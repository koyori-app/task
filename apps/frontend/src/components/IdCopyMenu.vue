<script setup lang="ts">
/** 開発者モードの ID のコピーのメニュー。+Layout.vue に 1 つだけ置き、openIdCopyMenu で開く */
import { ContextMenu } from '@koyori-app/ui-vue';
import { computed } from 'vue';

import { copyIdWithToast, idCopyMenu } from '@/composables/useIdCopyMenu';

const emit = defineEmits<{
  /** コピーの前に出す。狭い画面では Drawer を閉じ、toast を Drawer の裏に隠さない */
  select: [];
}>();

const items = computed(() =>
  idCopyMenu.value
    ? [
        {
          value: 'copy-id',
          label:
            idCopyMenu.value.kind === 'user' ? 'ユーザー ID をコピー' : 'プロジェクト ID をコピー',
        },
      ]
    : [],
);

function close() {
  idCopyMenu.value = null;
}

function onSelect() {
  const target = idCopyMenu.value;
  close();
  if (!target) return;
  emit('select');
  void copyIdWithToast(target.id);
}
</script>

<template>
  <Teleport :to="idCopyMenu?.container ?? 'body'" :disabled="!idCopyMenu?.container">
    <ContextMenu
      :open="idCopyMenu !== null"
      :x="idCopyMenu?.x ?? 0"
      :y="idCopyMenu?.y ?? 0"
      :label="idCopyMenu ? `${idCopyMenu.name} のメニュー` : 'ID のメニュー'"
      :items="items"
      :on-select="onSelect"
      :on-close="close"
    />
  </Teleport>
</template>
