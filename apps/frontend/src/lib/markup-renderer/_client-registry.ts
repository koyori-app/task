/**
 * _client-registry.ts — KFM カスタム要素の client 登録 seam。
 *
 * 🔴 SSR ガード: task frontend に main.ts は無く、+onCreateApp.ts は SSR でも走る。
 * customElements はブラウザ専用 API のため、登録は src/pages/+client.ts (client 専用
 * entry) から本関数を呼び、さらに関数自身も customElements 不在環境 (Node / SSR) で
 * no-op になる二重ガードとする。ガードを外すと kfm-client-registry テストが落ちる。
 *
 * SSR はカスタム要素を「不活性タグ ＋ light DOM 子」として出力し、client 登録後に
 * ブラウザが upgrade する (Vue 標準挙動)。constructor は factory で遅延させ、
 * HTMLElement が無い環境でモジュール評価が落ちないようにする。
 */
import { KFM_CODE_TAG } from '../rehype-kfm-code/_tag';
import { createKfmCodeElement } from '../rehype-kfm-code/element';
import { KFM_MEDIA_TAG } from '../rehype-kfm-drive-url/_tag';
import { createKfmMediaElement } from '../rehype-kfm-drive-url/element';
import { KFM_MERMAID_TAG } from '../remark-kfm-mermaid/_tag';
import { createKfmMermaidElement } from '../remark-kfm-mermaid/element';
import { KFM_EMBED_TAG } from '../remark-kfm-embed/_tag';
import { createKfmEmbedElement } from '../remark-kfm-embed/element';
import { KFM_PERMALINK_TAG } from '../remark-kfm-permalink/_tag';
import { createKfmPermalinkElement } from '../remark-kfm-permalink/element';

export type KfmCustomElementDefinition = readonly [
  tagName: `kfm-${string}`,
  factory: () => CustomElementConstructor,
];

// Phase 2 seam: kfm-animation / kfm-sparkle はこの配列へ追加する。
// タグを足すときは対応プラグインの SanitizeSchema.tags / attrs にも同じタグを宣言し、
// emit・sanitize・登録の三点を揃えること。
// ⚠ ここから静的 import してよいのは軽量シェル (element.ts) のみ。重量物 (mermaid 本体等)
// は要素側の dynamic import に閉じる (+client.ts が本ファイルを同期ロードするため)。
const KFM_CUSTOM_ELEMENTS: readonly KfmCustomElementDefinition[] = [
  [KFM_CODE_TAG, createKfmCodeElement],
  [KFM_MERMAID_TAG, createKfmMermaidElement],
  [KFM_MEDIA_TAG, createKfmMediaElement],
  [KFM_PERMALINK_TAG, createKfmPermalinkElement],
  [KFM_EMBED_TAG, createKfmEmbedElement],
];

export type RegisterKfmCustomElementsResult = {
  /** true = customElements 不在 (SSR / Node) につき何もしなかった */
  readonly skipped: boolean;
  /** 新規に define したタグ数 (登録済みタグは数えない) */
  readonly defined: number;
};

export function registerKfmCustomElements(
  definitions: readonly KfmCustomElementDefinition[] = KFM_CUSTOM_ELEMENTS,
): RegisterKfmCustomElementsResult {
  if (typeof customElements === 'undefined') {
    return { skipped: true, defined: 0 };
  }
  let defined = 0;
  for (const [tagName, factory] of definitions) {
    // 再呼び出し・HMR で define 二重登録例外を出さない
    if (customElements.get(tagName) === undefined) {
      customElements.define(tagName, factory());
      defined += 1;
    }
  }
  return { skipped: false, defined };
}
