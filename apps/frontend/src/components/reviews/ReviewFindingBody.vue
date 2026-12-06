<script setup lang="ts">
import { useRenderedComment } from '@/composables/useRenderedComment';

// KFM サイドカー CSS の消費契約 (@/lib/markup-renderer/index.ts): v-html する消費側が
// 明示 import する。content-class.ts は leaf module なので KFM コアは entry へ載らない。
import { KFM_CONTENT_CLASS } from '@/lib/remark-gfm/content-class';
import '@/lib/remark-gfm/style.css';
import '@/lib/remark-koyori-alerts/style.css';
import '@/lib/rehype-starry-night/style.css';
import '@/lib/rehype-kfm-code/style.css';
import '@/lib/remark-kfm-embed/style.css';
import '@/lib/remark-kfm-permalink/style.css';
import '@/lib/rehype-kfm-link-favicon/style.css';
import '@/lib/remark-kfm-mermaid/style.css';

const props = defineProps<{
  /** 指摘の本文 (書き手の入れた markdown。生のまま v-html へ流してはならない) */
  body: string;
  /** 脚注 id (user-content-*) の衝突を避ける scope。指摘 id を渡す */
  findingId: string;
  /** 本文中の KEY-N をリンクにする先のテナント (URL の tenant display_id) */
  tenant: string;
}>();

/**
 * renderDescription (sanitize 済み KFM HTML) の出力。template の v-html に入れて
 * よいのはこれだけ (markup-renderer の契約。生テキストを v-html へ流す経路を作らない)。
 * 描画はサーバ (render-description) で行い、画面の指摘をまとめて送る。SSR と描き上がる
 * までは null で、素のテキスト表示へフォールバックする。本文が差し替わってから描き上がる
 * までの間は前の HTML を出し続け、遅れて終わった古い描画は新しい結果を上書きしない。
 */
const html = useRenderedComment(() => ({
  description: props.body,
  scope: `finding-${props.findingId}`,
  // 指摘の本文は GitHub の comment 欄の流儀 (空行を強制せず単一改行で行を分ける) で
  // 書かれるため、soft break を <br> として出す
  profile: 'comment',
  // 同じ本文でも KEY-N のリンク先がテナントで変わる
  tenant: props.tenant,
}));
</script>

<template>
  <div
    v-if="html !== null"
    :class="KFM_CONTENT_CLASS"
    class="mt-2 text-sm leading-relaxed"
    data-review-finding-body
    v-html="html"
  />
  <p v-else class="mt-2 text-sm whitespace-pre-wrap" data-review-finding-body>{{ body }}</p>
</template>
