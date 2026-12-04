/**
 * remark-kfm-embed — KFM 拡張: 埋め込める URL（YouTube・X など。_parse.ts）だけの段落を
 * `<kfm-embed>` で包む。
 *
 * 対象は「段落がその URL だけ」のとき（素の URL と `<URL>` の autolink）。`[文字](URL)`
 * （文字が URL と同じ `[URL](URL)` も含む）と文中の URL はリンクのまま残す。リストの項目の先頭の段落も
 * リンクのまま（エディタはリストの項目の先頭に埋め込みのブロックを置けない）。
 *
 * サーバは iframe を出さない。出力は `<kfm-embed><a href="URL">URL</a></kfm-embed>` で、
 * client の custom element（element.ts）が中のリンクの href を同じ parseEmbed で読み、
 * iframe を組む。sanitize は iframe を許さないままにできる。JS 無効ならリンクが見える。
 */
import type { Properties } from 'hast';
import type { Root } from 'mdast';
import { visit } from 'unist-util-visit';
import type { SanitizeSchema } from '../markup-renderer/_sanitize';
import { parseEmbed } from './_parse';
import { KFM_EMBED_TAG } from './_tag';

export { KFM_EMBED_TAG } from './_tag';
export { parseEmbed, type Embed } from './_parse';

declare module 'mdast' {
  interface Data {
    hName?: string | undefined;
    hProperties?: Properties | undefined;
  }
}

export function remarkKfmEmbed() {
  return (tree: Root, file: { value: unknown }): void => {
    const source = String(file.value);
    visit(tree, 'paragraph', (node, index, parent) => {
      if (parent?.type === 'listItem' && index === 0) return;
      const [link] = node.children;
      if (node.children.length !== 1 || link?.type !== 'link') return;
      const [text] = link.children;
      // `[文字](URL)` も子 1 個の link になる。文字が URL そのもの（autolink）のときだけ埋め込む
      if (link.children.length !== 1 || text?.type !== 'text' || text.value !== link.url) return;
      // `[URL](URL)` は文字が URL と同じでも書き手が選んだリンク。「リンクのまま」の書き方にする
      const start = link.position?.start.offset;
      if (start !== undefined && source[start] === '[') return;
      if (parseEmbed(link.url) === null) return;
      node.data = { ...node.data, hName: KFM_EMBED_TAG };
    });
  };
}

/** 本プラグインが emit するタグの許可宣言。属性は許さない（状態は client が立てる） */
export const kfmEmbedSanitizeSchema = {
  tags: [KFM_EMBED_TAG],
} as const satisfies SanitizeSchema;
