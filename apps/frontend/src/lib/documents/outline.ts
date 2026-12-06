/**
 * ドキュメントの目次。エディタは文書の見出しのノードから、閲覧は描画した `h1`〜`h6` から作る。
 * Tiptap の目次の拡張は使わない（見出しに ID の属性を足し、Y の文書とスキーマが変わるため）。
 */
import type { Node as PMNode } from '@tiptap/pm/model';

export type OutlineItem = {
  level: number;
  text: string;
  /** エディタでの見出しの位置。閲覧では要素の添字 */
  pos: number;
};

export function outlineFromDoc(doc: PMNode): OutlineItem[] {
  const items: OutlineItem[] = [];
  doc.descendants((node, pos) => {
    if (node.type.name === 'heading') {
      const text = node.textContent.trim();
      if (text) items.push({ level: Number(node.attrs.level), text, pos });
      return false;
    }
    // 見出しは最上位と、引用・アラートの中にしか無い
    return node.isBlock && !node.isTextblock;
  });
  return items;
}

export function outlineFromElement(root: Element): OutlineItem[] {
  return Array.from(root.querySelectorAll('h1, h2, h3, h4, h5, h6')).flatMap((heading, pos) => {
    const text = heading.textContent?.trim() ?? '';
    return text ? [{ level: Number(heading.tagName.slice(1)), text, pos }] : [];
  });
}
