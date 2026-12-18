import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { computed, type Ref } from 'vue';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';

const {
  navigateSpy,
  logoutSpy,
  pageContextStub,
  projectsControl,
  tenantStoreStub,
  meControl,
  unreadControl,
} = vi.hoisted(() => ({
  navigateSpy: vi.fn(),
  unreadControl: { count: 0 },
  logoutSpy: vi.fn(),
  meControl: { isAdmin: false },
  pageContextStub: { routeParams: {} as Record<string, string>, urlPathname: '' },
  projectsControl: {
    data: [] as unknown[],
    isLoading: false,
    isError: false,
    tenantId: null as Ref<string | null> | null,
  },
  tenantStoreStub: {
    tenants: [] as unknown[],
    selectedTenantId: null as string | null,
    selectedTenant: null as unknown,
    isLoading: false,
    error: null as string | null,
    loadTenants: vi.fn(),
    selectTenant: vi.fn(),
  },
}));

vi.mock('vike/client/router', () => ({ navigate: navigateSpy }));

vi.mock('vike-vue/usePageContext', () => ({ usePageContext: () => pageContextStub }));

vi.mock('@/stores/tenant', () => ({ useTenantStore: () => tenantStoreStub }));

vi.mock('@/composables/useAuthSession', () => ({ useAuthSession: () => ({ logout: logoutSpy }) }));

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  return {
    ...actual,
    useMeQuery: () => ({ data: computed(() => ({ is_admin: meControl.isAdmin })) }),
    useUnreadNotificationCountQuery: () => ({ data: computed(() => unreadControl.count) }),
    useProjectsQuery: (tenantId: Ref<string | null>) => {
      projectsControl.tenantId = tenantId;
      return {
        data: computed(() => projectsControl.data),
        isLoading: computed(() => projectsControl.isLoading),
        isError: computed(() => projectsControl.isError),
        refetch: vi.fn(),
      };
    },
  };
});

import { persistedPinia, seedSettings } from '@/components/settings/__tests__/test-pinia';
import { useAuthStore } from '@/stores/auth';
import AppSidebar from '../AppSidebar.vue';

enableAutoUnmount(afterEach);

/**
 * AppSidebar を組み、狭い画面のサイドバー（Drawer）を閉じる指示 `close` を拾う。
 * 画面幅の判定と Drawer の開閉は +Layout が持つので、ここでは指示が出るかだけを見る。
 */
function mountSidebar(onClose: () => void) {
  return mount(AppSidebar, {
    props: { onClose },
    attachTo: document.body,
    global: {
      plugins: [persistedPinia()],
      stubs: { SidebarTenantHeader: true, SidebarUserPanel: true },
    },
  });
}

function findLink(href: string) {
  const nav = document.body.querySelector('nav[aria-label="ナビゲーション"]');
  if (!nav) throw new Error('navigation not found');
  const link = nav.querySelector<HTMLAnchorElement>(`a[href="${href}"]`);
  if (!link) throw new Error(`link "${href}" not found`);
  return link;
}

/** `aria-label` で名前を付けたアイコンだけのボタンか、文字で名前が出るボタンを探す */
function findButton(label: string, by: 'aria-label' | 'text') {
  const button = [...document.body.querySelectorAll('button')].find((el) =>
    by === 'aria-label'
      ? el.getAttribute('aria-label') === label
      : el.textContent?.trim() === label,
  );
  if (!button) throw new Error(`button "${label}" not found`);
  return button as HTMLButtonElement;
}

const ACME = {
  id: 'tenant-1',
  display_id: 'acme',
  name: 'Acme',
  membership: 'Owner',
  member_role: null,
};

const ALPHA_PROJECT = {
  id: 'project-1',
  key: 'ALPHA',
  name: 'Team Alpha',
  description: '',
  icon_emoji: null,
  icon_url: null,
  is_personal: false,
  personal_owner_id: null,
  tenant_id: 'tenant-1',
};

beforeEach(() => {
  localStorage.clear();
  navigateSpy.mockReset();
  tenantStoreStub.loadTenants.mockReset();
  pageContextStub.routeParams = { tenant: 'acme' };
  pageContextStub.urlPathname = '/acme/my-tasks';
  projectsControl.data = [];
  projectsControl.isLoading = false;
  projectsControl.isError = false;
  projectsControl.tenantId = null;
  meControl.isAdmin = false;
  unreadControl.count = 0;
  tenantStoreStub.tenants = [ACME];
  tenantStoreStub.selectedTenant = ACME;
});

/**
 * アカウント設定（/settings/...）はテナントの外に置いたページで、URL からテナントが
 * 決まらない。そこでもレールで選んでいるテナントのナビを出し、
 * プロジェクトへ直接移れるようにする。
 */
describe('AppSidebar のテナント外のページ', () => {
  beforeEach(() => {
    pageContextStub.routeParams = {};
    pageContextStub.urlPathname = '/settings/profile';
  });

  it('選択中のテナントのナビとプロジェクト一覧を出す', () => {
    projectsControl.data = [ALPHA_PROJECT];
    mountSidebar(vi.fn());

    expect(findLink('/acme').getAttribute('aria-current')).toBeNull();
    findLink('/acme/my-tasks');
    findLink('/acme/calendar');
    expect(projectsControl.tenantId?.value).toBe('tenant-1');
    expect(document.body.querySelector('nav')?.textContent).toContain('Team Alpha');
  });

  it('テナント一覧の読み込みは URL のテナントで行い、選択中のテナントで上書きしない', () => {
    mountSidebar(vi.fn());

    expect(tenantStoreStub.loadTenants).toHaveBeenCalledExactlyOnceWith(undefined);
  });

  it('テナントが決まらないうちは、テナント依存のナビを出さない', () => {
    tenantStoreStub.selectedTenant = null;
    mountSidebar(vi.fn());

    expect(document.body.querySelector('nav[aria-label="ナビゲーション"] a')).toBeNull();
  });
});

/**
 * ナビのリンクは Sidebar の根に置いたイベント委譲で拾う。効かなくなる現実的な
 * 壊れ方は `@click` の行が消えることではなく、ナビが Sidebar の外へ移ったり
 * 別のコンポーネントで包まれたりして委譲の下から抜けることなので、純粋関数ではなく
 * 実際のマークアップから辿って確認する。
 */
describe('AppSidebar のナビリンク', () => {
  it('ナビのリンクを押したら、サイドバーを閉じる指示を出す', () => {
    const onClose = vi.fn();
    mountSidebar(onClose);

    findLink('/acme/my-tasks').click();

    expect(onClose).toHaveBeenCalledOnce();
  });

  it('現在地のリンクを強調する', () => {
    mountSidebar(vi.fn());

    expect(findLink('/acme/my-tasks').getAttribute('aria-current')).toBe('page');
    expect(findLink('/acme').getAttribute('aria-current')).toBeNull();
  });
});

describe('AppSidebar の通知', () => {
  it('通知の一覧へのリンクに未読数を出す', () => {
    unreadControl.count = 3;
    mountSidebar(vi.fn());

    expect(findLink('/notifications').textContent?.replace(/\s/g, '')).toBe('通知3');
  });

  it('未読が 0 件ならバッジを出さない', () => {
    mountSidebar(vi.fn());

    expect(findLink('/notifications').textContent?.trim()).toBe('通知');
  });

  it('通知の頁にいる間は現在地として強調する', () => {
    pageContextStub.urlPathname = '/notifications';
    pageContextStub.routeParams = {};
    mountSidebar(vi.fn());

    expect(findLink('/notifications').getAttribute('aria-current')).toBe('page');
  });
});

/**
 * 「プロジェクトを作成」は <button> から navigate を呼ぶ。リンクを踏まないので
 * 本文のイベント委譲（closest('a')）では拾えず、遷移しても作成画面が
 * 狭い画面のサイドバーに覆われたままになっていた。導線は 2 か所ある。
 */
describe('AppSidebar のプロジェクト作成導線', () => {
  it.each([
    ['テナントの Member', { membership: 'Member', member_role: 'Member' }],
    ['テナントの Viewer', { membership: 'Member', member_role: 'Viewer' }],
    ['ゲスト', { membership: 'Guest', member_role: null }],
  ])('%s には作成ボタンを出さない（空状態も一覧ありも）', (_label, view) => {
    tenantStoreStub.tenants = [{ ...ACME, ...view }];
    mountSidebar(vi.fn());
    expect(() => findButton('プロジェクトを作成', 'text')).toThrow();
    expect(() => findButton('プロジェクトを作成', 'aria-label')).toThrow();
    expect(document.body.querySelector('nav')?.textContent).toContain(
      'プロジェクトはまだありません',
    );

    document.body.innerHTML = '';
    projectsControl.data = [ALPHA_PROJECT];
    mountSidebar(vi.fn());
    expect(() => findButton('プロジェクトを作成', 'aria-label')).toThrow();
  });

  it('テナントの Admin には作成ボタンを出す', () => {
    tenantStoreStub.tenants = [{ ...ACME, membership: 'Member', member_role: 'Admin' }];
    mountSidebar(vi.fn());
    findButton('プロジェクトを作成', 'aria-label');
    findButton('プロジェクトを作成', 'text');
  });

  it('空状態の作成ボタンで、遷移してサイドバーを閉じる', async () => {
    const onClose = vi.fn();
    mountSidebar(onClose);

    findButton('プロジェクトを作成', 'text').click();
    await Promise.resolve();

    expect(navigateSpy).toHaveBeenCalledWith('/acme/projects/new');
    expect(onClose).toHaveBeenCalledOnce();
  });

  it('プロジェクトがある状態の見出し横の作成ボタンでも、遷移してサイドバーを閉じる', async () => {
    projectsControl.data = [ALPHA_PROJECT];
    const onClose = vi.fn();
    mountSidebar(onClose);

    // 空状態のカードは出ないので、拾えるのは見出し横のボタンだけ
    findButton('プロジェクトを作成', 'aria-label').click();
    await Promise.resolve();

    expect(navigateSpy).toHaveBeenCalledWith('/acme/projects/new');
    expect(onClose).toHaveBeenCalledOnce();
  });
});

/**
 * ガントは arc が alpha なので、実験的機能の「ガントチャート」を有効にした人にだけ出す。
 * 環境設定の「実験的機能を表示する」はナビに実験的機能の頁を出すだけで、ガントは出さない。
 * 全員に出すと、横の導きが写る頁の数だけ VRT の基準が動く。
 */
describe('AppSidebar のガントの導き', () => {
  it('既定（フラグが無効）では出さない', async () => {
    mountSidebar(vi.fn());
    await flushPromises();

    const nav = document.body.querySelector('nav[aria-label="ナビゲーション"]')!;
    expect(nav.querySelector('a[href="/acme/gantt"]')).toBeNull();
    expect(nav.textContent).not.toContain('ガント');
  });

  it('実験的機能を表示するだけでは出さない', async () => {
    seedSettings({ preferences: { showExperiments: true } });
    mountSidebar(vi.fn());
    await flushPromises();

    const nav = document.body.querySelector('nav[aria-label="ナビゲーション"]')!;
    expect(nav.querySelector('a[href="/acme/gantt"]')).toBeNull();
    expect(nav.textContent).not.toContain('ガント');
  });

  it('表示を無効に戻しても、有効にしたフラグがあれば出す', async () => {
    seedSettings({
      preferences: { showExperiments: false },
      experiments: { koyoriArcIntegration: true },
    });
    mountSidebar(vi.fn());
    await flushPromises();

    expect(findLink('/acme/gantt').textContent?.trim()).toBe('ガント');
  });

  it('ガントチャートを有効にすると、カレンダーのすぐ下に出す', async () => {
    seedSettings({
      preferences: { showExperiments: true },
      experiments: { koyoriArcIntegration: true },
    });
    mountSidebar(vi.fn());
    await flushPromises();

    expect(findLink('/acme/gantt').textContent?.trim()).toBe('ガント');
    const nav = document.body.querySelector('nav[aria-label="ナビゲーション"]')!;
    const hrefs = [...nav.querySelectorAll('a')].map((a) => a.getAttribute('href'));
    expect(hrefs.indexOf('/acme/gantt')).toBe(hrefs.indexOf('/acme/calendar') + 1);
  });

  it('ガントの頁にいる間は現在地として強調する', async () => {
    seedSettings({ experiments: { koyoriArcIntegration: true } });
    pageContextStub.urlPathname = '/acme/gantt';
    mountSidebar(vi.fn());
    await flushPromises();

    expect(findLink('/acme/gantt').getAttribute('aria-current')).toBe('page');
    expect(findLink('/acme/calendar').getAttribute('aria-current')).toBeNull();
  });
});

describe('AppSidebar の管理ナビ', () => {
  it('管理者にだけ管理画面へのリンクを出す', () => {
    mountSidebar(vi.fn());
    expect(document.body.querySelector('a[href="/admin/users"]')).toBeNull();
  });

  it('管理者には管理画面へのリンクを出す', () => {
    meControl.isAdmin = true;
    mountSidebar(vi.fn());
    expect(findLink('/admin/users')).toBeTruthy();
    expect(findLink('/admin/settings')).toBeTruthy();
  });
});

/**
 * プロジェクトのガントも、テナントのガントと同じフラグで出す（arc が alpha であるのは同じ）。
 */
describe('AppSidebar のプロジェクトのガントの導き', () => {
  beforeEach(() => {
    projectsControl.data = [ALPHA_PROJECT];
  });

  it('既定（フラグが無効）では、プロジェクトの並びにも出さない', async () => {
    pageContextStub.urlPathname = '/acme/projects/ALPHA/tasks';
    mountSidebar(vi.fn());
    await flushPromises();

    expect(document.body.querySelector('a[href="/acme/projects/ALPHA/gantt"]')).toBeNull();
  });

  it('実験的機能を表示するだけでは、プロジェクトの並びにも出さない', async () => {
    seedSettings({ preferences: { showExperiments: true } });
    pageContextStub.urlPathname = '/acme/projects/ALPHA/tasks';
    mountSidebar(vi.fn());
    await flushPromises();

    expect(document.body.querySelector('a[href="/acme/projects/ALPHA/gantt"]')).toBeNull();
  });

  it('ガントチャートを有効にすると出し、その頁にいる間は現在地として強調する', async () => {
    seedSettings({
      preferences: { showExperiments: true },
      experiments: { koyoriArcIntegration: true },
    });
    pageContextStub.urlPathname = '/acme/projects/ALPHA/gantt';
    mountSidebar(vi.fn());
    await flushPromises();

    const link = findLink('/acme/projects/ALPHA/gantt');
    expect(link.textContent?.trim()).toBe('ガントチャート');
    expect(link.getAttribute('aria-current')).toBe('page');
    expect(findLink('/acme/projects/ALPHA/tasks').getAttribute('aria-current')).toBeNull();
    // テナントのガントとは別の口なので、テナントのガントは現在地にしない
    expect(findLink('/acme/gantt').getAttribute('aria-current')).toBeNull();
  });
});

describe('AppSidebar の上端', () => {
  it('今のテナントの名前を見出しとして出す', () => {
    const wrapper = mountSidebar(vi.fn());

    const header = wrapper.findComponent({ name: 'SidebarTenantHeader' });
    expect(header.exists()).toBe(true);
    expect(header.props()).toMatchObject({ tenant: ACME, label: 'Acme' });
  });

  it('見出しのメニューで項目を選ぶと、狭い画面のサイドバーを閉じる', () => {
    const onClose = vi.fn();
    const wrapper = mountSidebar(onClose);

    wrapper.findComponent({ name: 'SidebarTenantHeader' }).vm.$emit('close');

    expect(onClose).toHaveBeenCalledTimes(1);
  });
});

describe('AppSidebar の下端', () => {
  it('ログイン中のユーザーのパネルを出し、ログアウトを渡す', async () => {
    const wrapper = mountSidebar(vi.fn());
    useAuthStore().setUser({
      id: 'user-1',
      email: 'alice@example.test',
      username: 'alice',
      avatar_url: 'https://example.test/a.png',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
    });
    await flushPromises();

    const panel = wrapper.findComponent({ name: 'SidebarUserPanel' });
    expect(panel.exists()).toBe(true);
    expect(panel.props()).toMatchObject({
      user: { name: 'alice', email: 'alice@example.test', avatar: 'https://example.test/a.png' },
      onLogout: logoutSpy,
      rail: false,
    });
  });
});
