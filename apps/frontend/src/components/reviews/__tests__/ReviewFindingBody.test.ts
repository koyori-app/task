import { describe, it, expect, vi, beforeAll, beforeEach, afterEach } from 'vitest';
import { mount } from '@vue/test-utils';
import ReviewFindingBody from '../ReviewFindingBody.vue';
import { stubRenderServer } from '@/composables/__tests__/render-server-stub';
import { resetRenderedComments } from '@/composables/useRenderedComment';

// KFM 一式の初回 import は重く、混んだ box では最初の試験の既定 5s を食い潰す。
// 先に温めて、どの試験が先頭に来ても刻切れせぬようにする
beforeAll(async () => {
  await import('@/lib/markup-renderer');
}, 30_000);

// 描画はサーバの口（本物のプラグイン）で答える
beforeEach(() => {
  resetRenderedComments();
  stubRenderServer();
});
afterEach(() => vi.unstubAllGlobals());

/*
 * 指摘の本文は書き手の入れた文字であり、KFM (markup-renderer) の既存経路で
 * 描く。ここで固定するのは三つ:
 *   1. 実際に出ていなかった印 (码・链) が出ること
 *   2. 危うい印が sanitize で無害化されること (陽性対照つき)
 *   3. 段落 (空行区切り) の見え方が保たれること
 * 試料は実物の指摘の流儀 (honden-review 投入仕様: 説明 + → 対処、`識別子`、
 * [file:line](URL) の链、空行で段落) に合わせている。
 */

async function mountAndRender(body: string) {
  const wrapper = mount(ReviewFindingBody, {
    props: { body, findingId: 'f-1', tenant: 'acme' },
  });
  // サーバでの描画の完了を待つ (完了までは素のテキスト表示)。
  // 初回は KFM 一式の初期化が挟まるため、既定 1s では足りないことがある
  await vi.waitFor(
    () => {
      expect(wrapper.find('div[data-review-finding-body]').exists()).toBe(true);
    },
    { timeout: 10_000 },
  );
  return wrapper;
}

describe('ReviewFindingBody', () => {
  it('backtick で囲んだ語が码として出る', async () => {
    const wrapper = await mountAndRender(
      '`revoke_all_personal_tokens` は `payload.confirm_tenant_id` を検めずに進む。',
    );
    const codes = wrapper.findAll('code').map((c) => c.text());
    expect(codes).toContain('revoke_all_personal_tokens');
    expect(codes).toContain('payload.confirm_tenant_id');
  });

  it('[題](url) が押せる链として出る', async () => {
    const wrapper = await mountAndRender(
      '→ [handlers/personal_tokens.rs:248](https://github.com/koyori-app/task/blob/main/apps/backend/crates/handler/src/handlers/personal_tokens.rs#L248) の判定を揃えること。',
    );
    const link = wrapper.find('a');
    expect(link.exists()).toBe(true);
    expect(link.attributes('href')).toBe(
      'https://github.com/koyori-app/task/blob/main/apps/backend/crates/handler/src/handlers/personal_tokens.rs#L248',
    );
    expect(link.text()).toBe('handlers/personal_tokens.rs:248');
  });

  it('危うい印は sanitize で消え、同じ本文の普通の印は出る (陽性対照)', async () => {
    const wrapper = await mountAndRender(
      [
        'この指摘は **重要** である。',
        '',
        '<script>alert(1)</script>',
        '',
        '<img src="x" onerror="alert(1)">',
        '',
        '[危うい链](javascript:alert(1)) と [安全な链](https://example.com/fix)',
      ].join('\n'),
    );
    const html = wrapper.find('div[data-review-finding-body]').element.innerHTML;
    // 危うい物は要素・属性・scheme として残らない（生の HTML は字として見える）
    expect(html).not.toContain('<script');
    // 生の <img> は残らない。出る img は安全なリンクの先頭に足した favicon だけ
    expect(wrapper.find('script').exists()).toBe(false);
    const images = wrapper.findAll('img');
    expect(images).toHaveLength(1);
    expect(images[0]?.classes()).toContain('kfm-link-favicon');
    expect(images[0]?.attributes('src')).toBe('/api/v1/favicons/example.com');
    expect(wrapper.find('[onerror]').exists()).toBe(false);
    expect(html).not.toContain('javascript:');
    expect(wrapper.text()).toContain('<script>alert(1)</script>');
    // 陽性対照: 同じ経路で普通の印は出る (無害化が効きすぎて空になっていない)
    expect(wrapper.find('strong').text()).toBe('重要');
    const hrefs = wrapper.findAll('a').map((a) => a.attributes('href'));
    expect(hrefs).toContain('https://example.com/fix');
  });

  it('空行を挟まぬ単一改行は行送り (<br>) として出る', async () => {
    // GitHub の comment 欄の流儀 (pre-wrap 時代の見え方と同じ)。profile 'comment' の
    // remarkBreaks がこれを担う —— 連結 (CommonMark 既定) へ倒す変更はこの試験が捕まえる
    const wrapper = await mountAndRender(
      ['一行目の説明である。', '二行目の根拠である。'].join('\n'),
    );
    const container = wrapper.find('div[data-review-finding-body]');
    expect(container.element.querySelectorAll('br').length).toBe(1);
    expect(container.element.querySelectorAll('p').length).toBe(1);
    expect(container.text()).toContain('一行目の説明である。');
    expect(container.text()).toContain('二行目の根拠である。');
  });

  it('空行で区切った段落が段落のまま出る', async () => {
    const wrapper = await mountAndRender(
      ['一段目の説明である。', '', '二段目の根拠である。', '', '→ 三段目の対処である。'].join('\n'),
    );
    const paragraphs = wrapper.findAll('div[data-review-finding-body] p').map((p) => p.text());
    expect(paragraphs).toEqual([
      '一段目の説明である。',
      '二段目の根拠である。',
      '→ 三段目の対処である。',
    ]);
  });

  it('外への链に既存の描画が付ける属性のまま出る (rel / target は足さない)', async () => {
    const wrapper = await mountAndRender('[出典](https://example.com/evidence)');
    const link = wrapper.find('a');
    expect(link.attributes('href')).toBe('https://example.com/evidence');
    // 既存の描画 (タスク説明と同じ経路) は target / rel を付けない。
    // 変えるなら markup-renderer 側で全消費側を揃えて変えるべきで、ここでは足さない。
    expect(link.attributes('target')).toBeUndefined();
  });

  it('KEY-N は渡したテナントのタスク詳細へのリンクになる', async () => {
    const wrapper = await mountAndRender('TASK-58 の続き。');
    const link = wrapper.find('a.kfm-task-ref');
    expect(link.attributes('href')).toBe('/acme/projects/TASK/tasks/TASK-58');
    expect(link.text()).toBe('TASK-58');
  });
});
