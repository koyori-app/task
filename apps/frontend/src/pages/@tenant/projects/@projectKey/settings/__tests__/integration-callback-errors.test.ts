import { afterEach, describe, expect, it, vi } from 'vitest';
import { reactive } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';

const { context } = vi.hoisted(() => ({
  context: { value: null as unknown as { routeParams: { tenant: string; projectKey: string } } },
}));
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));
vi.mock('vike-vue/usePageContext', () => ({ usePageContext: () => context.value }));

import Page from '../+Page.vue';

const TENANT = { id: '11111111-1111-1111-1111-111111111111', display_id: 'acme', name: 'Acme' };
const PROJECT = {
  id: '00000000-0000-4000-8000-000000000010',
  tenant_id: TENANT.id,
  name: 'Engineering',
  description: '',
  key: 'ENG',
  is_personal: false,
  inherit_tenant_members: true,
  icon_emoji: null,
  icon_url: null,
  personal_owner_id: null,
};

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

enableAutoUnmount(afterEach);
afterEach(() => {
  vi.unstubAllGlobals();
  window.history.replaceState(null, '', '/');
});

async function openSettings(
  query: string,
  api: { tenants?: unknown[]; projects?: () => Response } = {},
) {
  context.value = reactive({
    routeParams: { tenant: 'acme', projectKey: 'ENG' },
    urlParsed: { search: { section: 'integrations' } },
  });
  vi.stubGlobal(
    'fetch',
    vi.fn(async (req: Request | string) => {
      const { pathname } = new URL(typeof req === 'string' ? req : req.url, 'http://localhost');
      if (pathname.endsWith('/v1/tenants')) return json(api.tenants ?? [TENANT]);
      if (pathname.endsWith('/projects')) return api.projects?.() ?? json([PROJECT]);
      // GitHub・Forgejo・GitLab のどれも設定していない環境（カードはどれも出ない）
      if (pathname.endsWith('/github/integration'))
        return json({ message: 'feature-disabled' }, 503);
      return json({ message: 'not-found' }, 404);
    }),
  );
  window.history.replaceState(null, '', `/acme/projects/ENG/settings?section=integrations${query}`);
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const wrapper = mount(Page, {
    global: { plugins: [createPinia(), [VueQueryPlugin, { queryClient }]] },
  });
  await flushPromises();
  return wrapper;
}

const alerts = (wrapper: Awaited<ReturnType<typeof openSettings>>) =>
  wrapper.findAll('[role="alert"]').map((alert) => alert.text());

describe('プロジェクト設定に戻った連携の callback の理由', () => {
  it('プロジェクト一覧が 403 でページを読み込めなくても理由を出す', async () => {
    const wrapper = await openSettings('&gitlab_error=forbidden', {
      projects: () => json({ message: 'two-factor-required' }, 403),
    });
    await vi.waitFor(() => expect(wrapper.text()).toContain('ページの読み込みに失敗しました'));
    expect(alerts(wrapper)).toEqual([
      'この操作を行う権限がありません。プロジェクトの管理者に確認してください。',
    ]);
    expect(window.location.search).toBe('?section=integrations');
  });

  it('テナントから外れてプロジェクトが見つからなくても理由を出す', async () => {
    const wrapper = await openSettings('&gitlab_error=forbidden', { tenants: [] });
    expect(wrapper.text()).toContain('プロジェクトが見つかりません');
    expect(alerts(wrapper)[0]).toContain('この操作を行う権限がありません');
  });

  it.each([
    ['github_error', 'no_repositories', 'リポジトリが 1 件も含まれていません'],
    ['github_error', 'installation_gone', 'GitHub 側で削除されています'],
    ['github_error', 'installation_forbidden', 'あなたのアカウントからは操作できません'],
    ['github_error', 'installation_authorization_required', '管理者に設定の確認を依頼してください'],
    ['github_error', 'authorization_denied', 'GitHub での確認を完了できませんでした'],
    ['github_error', 'no_installations', '使えるインストールがありません'],
    ['github_error', 'integration_already_connected', 'このプロジェクトはすでに連携しています'],
    ['github_error', 'installation_missing', 'インストールの情報が届きませんでした'],
    ['github_error', 'internal_error', '連携の処理中にエラーが発生しました'],
    ['forgejo_error', 'internal_error', '連携の処理中にエラーが発生しました'],
    ['gitlab_error', 'gitlab_unavailable', 'GitLab と通信できませんでした'],
    ['gitlab_error', 'webhook_not_removed', 'GitLab の Webhook を消せませんでした'],
    ['gitlab_error', 'internal_error', '連携の処理中にエラーが発生しました'],
  ])(
    '機能が無効でカードが出なくても %s=%s の理由を出し、URL から落とす',
    async (key, reason, message) => {
      const wrapper = await openSettings(`&${key}=${reason}`);
      expect(wrapper.find('h2').text()).toBe('連携');
      expect(alerts(wrapper)).toHaveLength(1);
      expect(alerts(wrapper)[0]).toContain(message);
      expect(window.location.search).toBe('?section=integrations');
    },
  );

  it('別のプロジェクトへ切り替えたら前の理由を消す', async () => {
    const wrapper = await openSettings('&github_error=internal_error');
    expect(alerts(wrapper)).toHaveLength(1);
    context.value.routeParams = { tenant: 'acme', projectKey: 'OPS' };
    await flushPromises();
    expect(alerts(wrapper)).toHaveLength(0);
  });

  it('知らない理由は表示せず、URL からは落とす', async () => {
    const wrapper = await openSettings('&github_error=unknown');
    expect(alerts(wrapper)).toHaveLength(0);
    expect(window.location.search).toBe('?section=integrations');
  });

  it.each([
    ['github_error', 'toString'],
    ['gitlab_error', 'constructor'],
    ['forgejo_error', '__proto__'],
  ])('%s=%s のような prototype の上の名前も知らない理由として出さない', async (key, reason) => {
    const wrapper = await openSettings(`&${key}=${reason}`);
    expect(alerts(wrapper)).toHaveLength(0);
    expect(window.location.search).toBe('?section=integrations');
  });
});
