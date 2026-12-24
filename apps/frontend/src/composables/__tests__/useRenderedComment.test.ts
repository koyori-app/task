import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { flushPromises, mount } from '@vue/test-utils';
import { defineComponent, h, nextTick, ref } from 'vue';

import {
  mentionsUsedIn,
  renderComment,
  resetRenderedComments,
  useRenderedComment,
  type RenderItem,
} from '../useRenderedComment';

type Call = { items: RenderItem[]; reply: (status: number, htmls?: (string | null)[]) => void };
let calls: Call[];

/** 描画の口の応答を手で返す */
function stubServer() {
  vi.stubGlobal(
    'fetch',
    (_url: string, init: RequestInit) =>
      new Promise<Response>((resolve) => {
        const { items } = JSON.parse(init.body as string) as { items: RenderItem[] };
        calls.push({
          items,
          reply: (status, htmls) =>
            resolve(
              status === 200
                ? Response.json({
                    items: (htmls ?? items.map((i) => `<p>${i.description}</p>`)).map((html) => ({
                      html,
                    })),
                  })
                : new Response(null, { status }),
            ),
        });
      }),
  );
}

const item = (n: number, description = `本文 ${n}`): RenderItem => ({
  description,
  scope: `comment-${n}`,
  profile: 'comment',
});

const Body = defineComponent({
  props: { item: { type: Object as () => RenderItem | null, default: null } },
  setup(props) {
    const html = useRenderedComment(() => props.item);
    return () => h('div', { innerHTML: html.value ?? 'plain' });
  },
});

describe('useRenderedComment', () => {
  beforeEach(() => {
    calls = [];
    resetRenderedComments();
    stubServer();
  });
  afterEach(() => vi.unstubAllGlobals());

  it('同じ tick に mount した本文を 1 回の POST にまとめ、入力の順に受け取る', async () => {
    const List = defineComponent({
      setup: () => () => [1, 2, 3].map((n) => h(Body, { item: item(n) })),
    });
    const wrapper = mount(List);
    await flushPromises();

    expect(calls).toHaveLength(1);
    expect(calls[0].items.map((i) => i.scope)).toEqual(['comment-1', 'comment-2', 'comment-3']);
    calls[0].reply(200, ['<p>a</p>', '<p>b</p>', '<p>c</p>']);
    await flushPromises();
    expect(wrapper.findAll('div').map((d) => d.text())).toEqual(['a', 'b', 'c']);
  });

  it('33 件は 32 件と 1 件に分けて送る', async () => {
    for (let n = 0; n < 33; n += 1) void renderComment(item(n));
    await flushPromises();

    expect(calls.map((c) => c.items.length)).toEqual([32, 1]);
  });

  it('本文の合計が 65536 文字を超える所で分ける', async () => {
    void renderComment(item(1, 'a'.repeat(40_000)));
    void renderComment(item(2, 'b'.repeat(25_536)));
    void renderComment(item(3, 'c'));
    await flushPromises();

    expect(calls.map((c) => c.items.map((i) => i.scope))).toEqual([
      ['comment-1', 'comment-2'],
      ['comment-3'],
    ]);
  });

  it('文字数は code point で数える（絵文字だけの 65536 文字は 1 回で送り、65537 文字は送らない）', async () => {
    void renderComment(item(1, '😀'.repeat(40_000)));
    void renderComment(item(2, '😀'.repeat(25_536)));
    const over = renderComment(item(3, '😀'.repeat(65_537)));
    await flushPromises();

    expect(calls.map((c) => c.items.map((i) => i.scope))).toEqual([['comment-1', 'comment-2']]);
    expect(await over).toBeNull();
  });

  it('1 件で上限を超える本文は送らずに素の文字にし、他の本文は描く', async () => {
    const big = renderComment(item(1, 'a'.repeat(65_537)));
    // 文字数は上限内でも、札の表と合わせて JSON がバイト数の上限（524288）を超える本文
    const avatars = Object.fromEntries(
      Array.from({ length: 200 }, (_, n) => [
        `00000000-0000-4000-8000-${String(n).padStart(12, '0')}`,
        { status: 'member' as const, name: 'x', avatar_url: 'x'.repeat(2_000) },
      ]),
    );
    const wide = renderComment({ ...item(2, '\u0001'.repeat(30_000)), mentions: avatars });
    const small = renderComment(item(3));
    await flushPromises();

    expect(await big).toBeNull();
    expect(await wide).toBeNull();
    expect(calls).toHaveLength(1);
    expect(calls[0].items.map((i) => i.scope)).toEqual(['comment-3']);
    calls[0].reply(200);
    expect(await small).toBe('<p>本文 3</p>');
  });

  it('失敗は素の文字にし、覚えずに次の mount で描き直す', async () => {
    const failed = renderComment(item(1));
    await flushPromises();
    calls[0].reply(503);
    expect(await failed).toBeNull();

    const retried = renderComment(item(1));
    await flushPromises();
    expect(calls).toHaveLength(2);
    calls[1].reply(200);
    expect(await retried).toBe('<p>本文 1</p>');
  });

  it('描いた本文は覚え、開き直したら送らずにすぐ出す', async () => {
    const first = mount(Body, { props: { item: item(1) } });
    await flushPromises();
    calls[0].reply(200);
    await flushPromises();
    first.unmount();

    const again = mount(Body, { props: { item: item(1) } });
    expect(again.text()).toBe('本文 1');
    await flushPromises();
    expect(calls).toHaveLength(1);
  });

  it('本文が変わったら前の結果を出したまま描き直し、古い応答は捨てる', async () => {
    const source = ref(item(1));
    const wrapper = mount(defineComponent({ setup: () => () => h(Body, { item: source.value }) }));
    await flushPromises();
    calls[0].reply(200);
    await flushPromises();

    source.value = item(1, '二つ目');
    await nextTick();
    await flushPromises();
    source.value = item(1, '三つ目');
    await nextTick();
    await flushPromises();
    expect(wrapper.text()).toBe('本文 1');

    calls[2].reply(200);
    await flushPromises();
    calls[1].reply(200);
    await flushPromises();
    expect(wrapper.text()).toBe('三つ目');
  });

  it('入力が null なら送らずに素の文字', async () => {
    const wrapper = mount(Body, { props: { item: null } });
    await flushPromises();

    expect(calls).toHaveLength(0);
    expect(wrapper.text()).toBe('plain');
  });

  it('札の表は本文が使う印の分だけにする', () => {
    const a = '11111111-1111-4111-8111-111111111111';
    const b = '22222222-2222-4222-8222-222222222222';
    const c = '33333333-3333-4333-8333-333333333333';
    const table = {
      [a]: { status: 'member' as const, name: 'a' },
      [b]: { status: 'member' as const, name: 'b' },
    };

    expect(mentionsUsedIn(`<@${a}> と <@${c}>`, table)).toEqual({ [a]: table[a] });
    expect(mentionsUsedIn('印なし', table)).toEqual({});
  });
});
