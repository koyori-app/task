/**
 * 共同編集の Y の文書と Markdown の変換。セッション（useDocumentCollab）はこれを
 * エディタのチャンクから読み、変換の中身を知らない。
 */
import { prosemirrorJSONToYDoc, yXmlFragmentToProsemirrorJSON } from '@tiptap/y-tiptap';
import * as Y from 'yjs';

import { docToMarkdown, documentSchema, markdownToDoc } from './markdown';

/** y-tiptap（`@tiptap/extension-collaboration`）の既定の欄の名前 */
export const COLLAB_FIELD = 'default';

/** Markdown から、最初の状態（Yjs の更新）を作る */
export function toInitialState(markdown: string): Uint8Array {
  const doc = prosemirrorJSONToYDoc(documentSchema(), markdownToDoc(markdown), COLLAB_FIELD);
  const state = Y.encodeStateAsUpdate(doc);
  doc.destroy();
  return state;
}

/** Y の文書の今の内容を Markdown にする */
export function toMarkdown(doc: Y.Doc): string {
  return docToMarkdown(yXmlFragmentToProsemirrorJSON(doc.getXmlFragment(COLLAB_FIELD)));
}
