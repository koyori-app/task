import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { persistedPinia, seedSettings } from '@/components/settings/__tests__/test-pinia';

const pageContext = { urlPathname: '/settings/preferences' };
vi.mock('vike-vue/usePageContext', () => ({ usePageContext: () => pageContext }));

import ExperimentsPage from '../experiments/+Page.vue';
import PreferencesPage from '../preferences/+Page.vue';

enableAutoUnmount(afterEach);
beforeEach(() => {
  localStorage.clear();
  // 開発者向けの欄が読む GET /me は返さない（取得前の表示のまま）
  vi.stubGlobal(
    'fetch',
    vi.fn(() => new Promise(() => {})),
  );
});
afterEach(() => vi.unstubAllGlobals());

async function mountPage(page: typeof PreferencesPage, path: string) {
  pageContext.urlPathname = path;
  const wrapper = mount(page, {
    global: { plugins: [persistedPinia(), [VueQueryPlugin, { queryClient: new QueryClient() }]] },
  });
  await flushPromises();
  return wrapper;
}

describe('/settings/preferences の画面', () => {
  it('アカウント設定の一覧と環境設定の節を出し、一覧の「環境設定」が現在の項目になる', async () => {
    const wrapper = await mountPage(PreferencesPage, '/settings/preferences');

    expect(wrapper.get('h1').text()).toBe('アカウント設定');
    expect(wrapper.get('h2').text()).toBe('環境設定');
    expect(wrapper.get('[data-preferences-section]').text()).toContain('実験的機能を表示する');
    expect(wrapper.get('a[aria-current="page"]').attributes('href')).toBe('/settings/preferences');
  });

  it('この端末のこのブラウザだけで効くことを、画面の上の方に書く', async () => {
    const wrapper = await mountPage(PreferencesPage, '/settings/preferences');

    expect(wrapper.text()).toContain('この端末のこのブラウザだけで効く設定です');
  });

  it('表示を有効にすると、同じ画面の一覧に「実験的機能」が出る', async () => {
    const wrapper = await mountPage(PreferencesPage, '/settings/preferences');
    expect(wrapper.find('a[href="/settings/experiments"]').exists()).toBe(false);

    await wrapper.get('[data-setting="showExperiments"] [role="switch"]').trigger('click');

    expect(wrapper.find('a[href="/settings/experiments"]').exists()).toBe(true);
  });

  it('レビューの欄を環境設定の後・開発者向けの前に置く', async () => {
    const wrapper = await mountPage(PreferencesPage, '/settings/preferences');

    expect(wrapper.find('[data-preferences-section]').exists()).toBe(true);
    expect(wrapper.find('[data-review-settings-section]').exists()).toBe(true);
    expect(wrapper.find('[data-developer-mode-section]').exists()).toBe(true);
    const review = wrapper.get('[data-review-settings-section]').element;
    const preferences = wrapper.get('[data-preferences-section]').element;
    const developer = wrapper.get('[data-developer-mode-section]').element;
    expect(
      preferences.compareDocumentPosition(review) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(
      review.compareDocumentPosition(developer) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  it('レビューの欄の保存中は、開発者向けの欄も送信できない', async () => {
    const user = {
      id: '00000000-0000-0000-0000-000000000001',
      username: 'tester',
      email: 'tester@example.com',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
      has_password: true,
      bio: null,
      avatar_url: null,
      developer_mode: false,
      review_auto_approve: true,
      review_auto_request_changes: true,
    };
    const bodies: unknown[] = [];
    let release = () => {};
    const gate = new Promise<void>((resolve) => (release = resolve));
    vi.stubGlobal(
      'fetch',
      vi.fn(async (req: Request) => {
        if (req.method === 'PATCH') {
          const body = await req.clone().json();
          bodies.push(body);
          await gate;
          return new Response(JSON.stringify({ ...user, ...body }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          });
        }
        return new Response(JSON.stringify(user), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }),
    );

    pageContext.urlPathname = '/settings/preferences';
    const wrapper = mount(PreferencesPage, {
      global: { plugins: [persistedPinia(), [VueQueryPlugin, { queryClient: new QueryClient() }]] },
    });
    await flushPromises();

    const reviewToggle = wrapper.get(
      '[data-review-settings-section] [data-setting="review_auto_approve"] [role="switch"]',
    );
    const developerToggle = wrapper.get(
      '[data-developer-mode-section] [data-setting="developerMode"] [role="switch"]',
    );
    expect(reviewToggle.attributes('disabled')).toBeUndefined();
    await reviewToggle.trigger('click');
    await flushPromises();
    expect(developerToggle.attributes('disabled')).toBeDefined();
    await developerToggle.trigger('click');
    await flushPromises();
    expect(bodies).toEqual([{ review_auto_approve: false }]);

    release();
    await flushPromises();
    expect(bodies).toEqual([{ review_auto_approve: false }]);
  });
});

describe('/settings/experiments の画面', () => {
  it('表示が有効なら、フラグの一覧を出し、一覧の「実験的機能」が現在の項目になる', async () => {
    seedSettings({ preferences: { showExperiments: true } });
    const wrapper = await mountPage(ExperimentsPage, '/settings/experiments');

    expect(wrapper.get('h2').text()).toBe('実験的機能');
    expect(wrapper.find('[data-setting="koyoriArcIntegration"]').exists()).toBe(true);
    expect(wrapper.get('a[aria-current="page"]').attributes('href')).toBe('/settings/experiments');
    expect(wrapper.text()).toContain(
      'この端末のこのブラウザだけで有効です。不安定な機能を含みます。',
    );
  });

  it('表示が無効のまま直に開くと、案内を出し、一覧に「実験的機能」は無い', async () => {
    const wrapper = await mountPage(ExperimentsPage, '/settings/experiments');

    expect(wrapper.find('[data-experiments-disabled]').exists()).toBe(true);
    expect(wrapper.find('[data-setting]').exists()).toBe(false);
    expect(wrapper.find('nav a[href="/settings/experiments"]').exists()).toBe(false);
  });
});
