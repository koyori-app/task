import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { config, enableAutoUnmount, mount } from '@vue/test-utils';
import { createPinia } from 'pinia';

import CommentBody from '../CommentBody.vue';
import type { MentionTable } from '@/lib/comment-mention';
import { stubRenderServer } from '@/composables/__tests__/render-server-stub';
import { resetRenderedComments } from '@/composables/useRenderedComment';

enableAutoUnmount(afterEach);

beforeAll(async () => {
  // 札のある本文は HoverCard を置く（プロフィールの取得に QueryClient、閲覧者のゲスト判定にテナントのストアを使う）
  config.global.plugins = [createPinia(), [VueQueryPlugin, { queryClient: new QueryClient() }]];
  // happy-dom に ResizeObserver が無い（HoverCard が位置の追従に使う）
  globalThis.ResizeObserver ??= class {
    observe() {}
    unobserve() {}
    disconnect() {}
  };
  await import('@/lib/markup-renderer');
}, 30_000);

// 描画はサーバと同じ描画で答える
beforeEach(() => {
  resetRenderedComments();
  stubRenderServer();
});
afterEach(() => vi.unstubAllGlobals());

async function waitForKfm(wrapper: ReturnType<typeof mount>) {
  await vi.waitFor(() => expect(wrapper.find('.kfm-content').exists()).toBe(true), {
    timeout: 10_000,
  });
}

const ME = '11111111-1111-4111-8111-111111111111';
const OTHER = '22222222-2222-4222-8222-222222222222';
const OUT = '33333333-3333-4333-8333-333333333333';
const GONE = '44444444-4444-4444-8444-444444444444';

const mentions: MentionTable = {
  [ME]: { status: 'member', name: '田中' },
  [OTHER]: { status: 'member', name: 'bob' },
  [OUT]: { status: 'outside', name: 'project-out' },
  [GONE]: { status: 'gone', name: '退会太郎' },
};

describe('CommentBody', () => {
  it('見出し・箇条書き・code・link を comment profile の KFM で描く', async () => {
    const wrapper = mount(CommentBody, {
      props: {
        body: '# 見出し\n- 箇条書き\n- `const ok = true`\n\n[安全なリンク](https://example.com)',
        commentId: 'comment-1',
      },
    });
    await waitForKfm(wrapper);

    expect(wrapper.get('h1').text()).toBe('見出し');
    expect(wrapper.findAll('li')).toHaveLength(2);
    expect(wrapper.get('code').text()).toBe('const ok = true');
    expect(wrapper.get('a').attributes('href')).toBe('https://example.com');
  }, 30_000);

  it('メンション・己への強調・名前つきの対象外と退会を同じ KFM の札にする', async () => {
    const wrapper = mount(CommentBody, {
      props: {
        body: `<@${ME}> <@${OTHER}> <@${OUT}> <@${GONE}>`,
        commentId: 'comment-2',
        mentions,
        currentUserId: ME,
      },
    });
    await waitForKfm(wrapper);

    const chips = wrapper.findAll('.koyori-mention');
    expect(chips.map((c) => c.text())).toEqual(['@田中', '@bob', '@project-out', '@退会太郎']);
    expect(chips[0].classes()).toContain('koyori-mention-self');
    expect(chips[1].classes()).not.toContain('koyori-mention-self');
    expect(chips[2].classes()).toContain('koyori-mention-outside');
    expect(chips[3].classes()).toContain('koyori-mention-gone');
    // id は札の字に出ず、カードを開く札の data-user-id にだけ出る
    expect(wrapper.html().replace(/data-user-id="[0-9a-f-]{36}"/g, '')).not.toMatch(
      /[0-9a-f]{8}-[0-9a-f]{4}-/,
    );
  }, 30_000);

  it('生 HTML と危険な URL を同じ sanitizer で落とし、素の @username は札にしない', async () => {
    const wrapper = mount(CommentBody, {
      props: {
        body: '@alice へ\n<script>alert(1)</script>\n[危険](javascript:alert(2))',
        commentId: 'comment-3',
        mentions,
      },
    });
    await waitForKfm(wrapper);

    expect(wrapper.find('.koyori-mention').exists()).toBe(false);
    expect(wrapper.text()).toContain('@alice へ');
    // 生 HTML は要素にならず、字として見える
    expect(wrapper.find('script').exists()).toBe(false);
    expect(wrapper.html()).not.toContain('<script');
    expect(wrapper.text()).toContain('<script>alert(1)</script>');
    expect(wrapper.get('a').attributes('href')).toBeUndefined();
    expect(wrapper.html()).not.toContain('javascript:');
  }, 30_000);

  it('編集後に body prop が替わると同じ境界で描き直す', async () => {
    const wrapper = mount(CommentBody, {
      props: { body: '編集前', commentId: 'comment-4', mentions },
    });
    await waitForKfm(wrapper);
    expect(wrapper.text()).toBe('編集前');

    await wrapper.setProps({ body: '## 編集後\n- 再描画' });
    await vi.waitFor(() => expect(wrapper.find('h2').text()).toBe('編集後'), {
      timeout: 10_000,
    });
    expect(wrapper.get('li').text()).toBe('再描画');
  }, 30_000);

  it('描画の上限（65536 文字）を超える本文は描かず、素の文字で出す', async () => {
    const body = `# 長い\n${'あ'.repeat(65_536)}`;
    const wrapper = mount(CommentBody, { props: { body, commentId: 'comment-5' } });
    await new Promise((resolve) => setTimeout(resolve, 50));

    expect(wrapper.find('.kfm-content').exists()).toBe(false);
    expect(wrapper.find('h1').exists()).toBe(false);
    expect(wrapper.get('[data-comment-body]').text().startsWith('# 長い')).toBe(true);
  });

  it('UTF-16 では 65536 を超えても、65536 文字以内の絵文字の本文は描く', async () => {
    const body = `**${'😀'.repeat(32_768)}**`;
    const wrapper = mount(CommentBody, { props: { body, commentId: 'comment-7' } });
    await waitForKfm(wrapper);

    expect(wrapper.find('strong').exists()).toBe(true);
  }, 30_000);

  it('札にアバターを置かず、字は label の span に入る', async () => {
    const wrapper = mount(CommentBody, {
      props: {
        body: `<@${ME}> <@${OTHER}>`,
        commentId: 'comment-6',
        mentions: {
          [ME]: { status: 'member', name: '田中', avatar_url: 'https://cdn.example.com/me.png' },
          [OTHER]: { status: 'member', name: 'bob', avatar_url: null },
        },
        currentUserId: ME,
      },
    });
    await waitForKfm(wrapper);
    const chips = wrapper.findAll('.koyori-mention');
    expect(chips[0].classes()).toEqual(
      expect.arrayContaining(['koyori-mention', 'koyori-mention-member', 'koyori-mention-self']),
    );
    for (const chip of chips) {
      expect(chip.find('img').exists()).toBe(false);
      expect(chip.find('[data-initials]').exists()).toBe(false);
      expect(chip.element.children).toHaveLength(1);
      expect(chip.element.children[0].classList.contains('koyori-mention-label')).toBe(true);
    }
    expect(chips.map((c) => c.text())).toEqual(['@田中', '@bob']);
  }, 30_000);

  it('mentionTenant を渡すと、いま入れる者の札だけをプロフィールへの link にする', async () => {
    const wrapper = mount(CommentBody, {
      props: {
        body: `<@${ME}> <@${OTHER}> <@${OUT}>`,
        commentId: 'comment-9',
        mentions: {
          [ME]: { status: 'member', name: '田中' },
          [OTHER]: { status: 'member', name: 'bob' },
          [OUT]: { status: 'outside', name: 'project-out' },
        },
        currentUserId: ME,
        mentionTenant: 'acme',
      },
    });
    await waitForKfm(wrapper);
    const links = wrapper.findAll('a.koyori-mention');
    expect(links.map((a) => a.attributes('href'))).toEqual([
      `/acme/users/${ME}`,
      `/acme/users/${OTHER}`,
    ]);
    expect(links[0].classes()).toContain('koyori-mention-self');
    // 外れた者の札は link にせぬ
    expect(wrapper.get('span.koyori-mention-outside').text()).toBe('@project-out');
  }, 30_000);

  it('mentionTenant を渡さぬコメントの札は link にならない', async () => {
    const wrapper = mount(CommentBody, {
      props: { body: `<@${OTHER}>`, commentId: 'comment-10', mentions },
    });
    await waitForKfm(wrapper);
    expect(wrapper.find('a').exists()).toBe(false);
    expect(wrapper.get('span.koyori-mention').text()).toBe('@bob');
  }, 30_000);

  it('札のある本文には HoverCard を 1 つ置き、札の無い本文には置かぬ', async () => {
    const withChips = mount(CommentBody, {
      props: { body: `<@${ME}> <@${GONE}>`, commentId: 'comment-7', mentions },
      attachTo: document.body,
    });
    await waitForKfm(withChips);
    await vi.waitFor(() => expect(withChips.findAll('[role="dialog"]')).toHaveLength(1));
    // 容れ物の後ろ（兄弟）に置く
    expect(withChips.get('[data-comment-body]').element.nextElementSibling).not.toBeNull();

    const plain = mount(CommentBody, {
      props: { body: '札の無い本文', commentId: 'comment-8', mentions },
      attachTo: document.body,
    });
    await waitForKfm(plain);
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(plain.find('[role="dialog"]').exists()).toBe(false);
  }, 30_000);
});

describe('CommentBody のタスク参照カード', () => {
  it('コメントの KEY-N をリンクにする', async () => {
    const wrapper = mount(CommentBody, {
      props: { body: 'TASK-58 を見て', commentId: 'task-ref', mentionTenant: 'acme' },
    });
    await waitForKfm(wrapper);
    expect(wrapper.get('a.kfm-task-ref').attributes('href')).toBe(
      '/acme/projects/TASK/tasks/TASK-58',
    );
  });
  it.each([
    ['TASK-58', undefined, undefined, 0, 0],
    ['`TASK-58`', 'acme', ME, 0, 0],
    ['TASK-58', 'acme', ME, 1, 1],
    ['TASK-58', 'acme', undefined, 1, 0],
    [`TASK-58 <@${ME}>`, 'acme', ME, 1, 2],
  ] as const)('本文 %s のリンクとカード', async (body, mentionTenant, tenantId, links, cards) => {
    // 描画の口のほかには問い合わせない（カードは開くまで取りに行かない）
    const other = vi.fn(async () => new Response(null, { status: 500 }));
    stubRenderServer(other);
    const wrapper = mount(CommentBody, {
      props: { body, commentId: 'boundary', mentionTenant, tenantId, mentions },
      attachTo: document.body,
    });
    await waitForKfm(wrapper);
    await vi.waitFor(() => expect(wrapper.findAll('a.kfm-task-ref')).toHaveLength(links));
    await vi.waitFor(() => expect(wrapper.findAll('[role="dialog"]')).toHaveLength(cards));
    expect(other).not.toHaveBeenCalled();
  });
});
