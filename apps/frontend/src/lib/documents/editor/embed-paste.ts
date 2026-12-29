/**
 * 埋め込める URL（YouTube・X など）を貼ったとき、まずリンクとして入れ、横に
 * 「埋め込む / リンクのまま」を出す。↑↓ で選んで Enter で決める。Esc や他のキー、
 * 自分の他の編集、カーソルの移動ではリンクのまま閉じる。他の人の編集では閉じない。
 * メニューの表示は使い手（DocumentEditor）が `onChange` で受けて出す。
 */
import { Extension } from '@tiptap/core';
import { Plugin, PluginKey, TextSelection, type EditorState } from '@tiptap/pm/state';
import type { EditorView } from '@tiptap/pm/view';
import { ySyncPluginKey } from '@tiptap/y-tiptap';
import { parseEmbed } from '@/lib/remark-kfm-embed/_parse';

export const EMBED_CHOICES = ['embed', 'link'] as const;
export type EmbedChoice = (typeof EMBED_CHOICES)[number];

export type EmbedPasteState = {
  /** 貼ったリンクの範囲 */
  from: number;
  to: number;
  url: string;
  /** サービス名（YouTube など） */
  label: string;
  selected: number;
};

export const embedPasteKey = new PluginKey<EmbedPasteState | null>('embedPaste');

const close = (view: EditorView) => view.dispatch(view.state.tr.setMeta(embedPasteKey, null));

/** 選んだほうにする。埋め込みならリンクの文字を埋め込みのブロックに替える */
export function applyEmbedChoice(view: EditorView, choice: EmbedChoice): void {
  const current = embedPasteKey.getState(view.state);
  if (!current) return;
  const { state } = view;
  const { from, to, url } = current;
  // 貼った後に他の人が書き換えていたら、リンクのまま閉じる
  if (choice === 'link' || state.doc.textBetween(from, to) !== url) {
    close(view);
    return;
  }
  const node = state.schema.nodes.embed!.create({ url });
  const $from = state.doc.resolve(from);
  const tr = state.tr.setMeta(embedPasteKey, null);
  if ($from.parent.textContent === url) {
    // 段落が URL だけなら段落ごと替える
    tr.replaceWith($from.before(), $from.after(), node);
  } else {
    // 文の途中なら段落を分けて間に置く
    tr.replaceRangeWith(from, to, node);
  }
  const after = tr.mapping.map(to);
  tr.setSelection(TextSelection.near(tr.doc.resolve(after)));
  view.dispatch(tr.scrollIntoView());
}

function pasted(state: EditorState, text: string) {
  const { selection } = state;
  const { $from } = selection;
  if (!$from.parent.isTextblock || $from.parent.type.spec.code) return null;
  if (!state.schema.marks.link || !state.schema.nodes.embed) return null;
  const url = text.trim();
  if (!url || /\s/.test(url)) return null;
  const embed = parseEmbed(url);
  return embed ? { url, label: embed.label } : null;
}

export const EmbedPaste = Extension.create<{
  onChange: (state: EmbedPasteState | null, view: EditorView) => void;
}>({
  name: 'embedPaste',
  // リンクの貼り付け（Link 拡張。priority 1000）より先に受ける
  priority: 1001,
  addOptions: () => ({ onChange: () => undefined }),
  addProseMirrorPlugins() {
    const options = this.options;
    return [
      new Plugin<EmbedPasteState | null>({
        key: embedPasteKey,
        state: {
          init: () => null,
          apply(tr, value) {
            const meta = tr.getMeta(embedPasteKey) as EmbedPasteState | null | undefined;
            if (meta !== undefined) return meta;
            if (!value) return null;
            if (tr.docChanged) {
              // 他の人の編集では位置を合わせて残す。自分の編集では閉じる
              if (!tr.getMeta(ySyncPluginKey)?.isChangeOrigin) return null;
              return {
                ...value,
                from: tr.mapping.map(value.from, -1),
                to: tr.mapping.map(value.to, 1),
              };
            }
            // カーソルが貼ったリンクの後ろから動いたら閉じる
            if (tr.selectionSet && (!tr.selection.empty || tr.selection.from !== value.to))
              return null;
            return value;
          },
        },
        props: {
          handlePaste(view, event) {
            const text = event.clipboardData?.getData('text/plain') ?? '';
            const found = pasted(view.state, text);
            if (!found) return false;
            const { from, to } = view.state.selection;
            const end = from + found.url.length;
            const tr = view.state.tr
              .insertText(found.url, from, to)
              .addMark(from, end, view.state.schema.marks.link!.create({ href: found.url }))
              .removeStoredMark(view.state.schema.marks.link!)
              .setMeta(embedPasteKey, { from, to: end, ...found, selected: 0 });
            view.dispatch(tr.scrollIntoView());
            return true;
          },
          handleKeyDown(view, event) {
            const current = embedPasteKey.getState(view.state);
            if (!current) return false;
            // Shift を押した時点で閉じると、続く Tab を `@` などの候補が受け取る。次のキーで閉じる
            if (event.key === 'Shift') return false;
            if (!event.shiftKey && (event.key === 'ArrowDown' || event.key === 'ArrowUp')) {
              const step = event.key === 'ArrowDown' ? 1 : -1;
              const selected =
                (current.selected + step + EMBED_CHOICES.length) % EMBED_CHOICES.length;
              view.dispatch(view.state.tr.setMeta(embedPasteKey, { ...current, selected }));
              return true;
            }
            if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
              applyEmbedChoice(view, EMBED_CHOICES[current.selected]!);
              return true;
            }
            close(view);
            // Esc はメニューを閉じるだけ。他のキーはそのまま入力する
            return event.key === 'Escape';
          },
        },
        view: (view) => {
          let last: EmbedPasteState | null = null;
          return {
            update: () => {
              const next = embedPasteKey.getState(view.state) ?? null;
              if (next === last) return;
              last = next;
              options.onChange(next, view);
            },
            destroy: () => {
              if (last) options.onChange(null, view);
            },
          };
        },
      }),
    ];
  },
});
