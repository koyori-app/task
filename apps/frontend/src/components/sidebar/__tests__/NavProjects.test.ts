import { describe, it, expect, afterEach } from 'vitest';
import { mount, enableAutoUnmount } from '@vue/test-utils';
import type { components } from '@/generated/api';

type ProjectNavItem = components['schemas']['ProjectResponse'];
import NavProjects from '../NavProjects.vue';
import { createPinia, setActivePinia } from 'pinia';
import { idCopyMenu } from '@/composables/useIdCopyMenu';
import { useAuthStore } from '@/stores/auth';

enableAutoUnmount(afterEach);

const tenantSlug = 'acme';

const sampleProjects: ProjectNavItem[] = [
  {
    id: '00000000-0000-4000-8000-000000000010',
    tenant_id: '00000000-0000-4000-8000-000000000001',
    name: 'Team Alpha',
    description: 'Shared project',
    key: 'ALPHA',
    is_personal: false,
    inherit_tenant_members: true,
    auto_progress_on_done: false,
    icon_emoji: null,
    icon_url: null,
    personal_owner_id: null,
  },
  {
    id: '00000000-0000-4000-8000-000000000020',
    tenant_id: '00000000-0000-4000-8000-000000000001',
    name: 'Personal',
    description: 'Personal project',
    key: 'ME01',
    is_personal: true,
    inherit_tenant_members: true,
    auto_progress_on_done: false,
    icon_emoji: '📝',
    icon_url: null,
    personal_owner_id: '00000000-0000-4000-8000-000000000099',
  },
];

function mountNavProjects(props: {
  projects?: ProjectNavItem[];
  loading?: boolean;
  error?: boolean;
  tenantSlug?: string;
  currentPath?: string;
  showGantt?: boolean;
  canCreate?: boolean;
}) {
  return mount(
    {
      components: { NavProjects },
      template: `
        <NavProjects
          :tenant-slug="tenantSlug"
          :projects="projects"
          :current-path="currentPath"
          :loading="loading"
          :error="error"
          :show-gantt="showGantt"
          :can-create="canCreate"
          @retry="onRetry"
          @create="onCreate"
        />
      `,
      data() {
        return {
          tenantSlug: props.tenantSlug ?? tenantSlug,
          projects: props.projects ?? sampleProjects,
          currentPath: props.currentPath ?? '',
          loading: props.loading ?? false,
          error: props.error ?? false,
          showGantt: props.showGantt ?? false,
          canCreate: props.canCreate ?? false,
          retried: false,
          created: false,
        };
      },
      methods: {
        onRetry(this: { retried: boolean }) {
          this.retried = true;
        },
        onCreate(this: { created: boolean }) {
          this.created = true;
        },
      },
    },
    { attachTo: document.body },
  );
}

function findRowButton(wrapper: ReturnType<typeof mountNavProjects>, name: string) {
  return wrapper.findAll('button').find((b) => b.text().includes(name));
}

/** 畳んだ Accordion の子リンクは hidden の中に残るので、見えているものだけを数える */
function visibleHrefs(wrapper: ReturnType<typeof mountNavProjects>) {
  return wrapper
    .findAll('a')
    .filter((a) => a.isVisible())
    .map((a) => a.attributes('href'));
}

function findChildLink(wrapper: ReturnType<typeof mountNavProjects>, href: string) {
  return wrapper.findAll('a').find((a) => a.attributes('href') === href);
}

describe('NavProjects', () => {
  it('プロジェクト行はトグルボタンで、リンクは持たない', () => {
    const wrapper = mountNavProjects({});
    expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('false');
    expect(findRowButton(wrapper, 'Personal')!.attributes('aria-expanded')).toBe('false');
    // 展開前は子リンクが見えない
    expect(visibleHrefs(wrapper)).toEqual([]);
  });

  it('行クリックで展開し、タスク/レビュー/設定の子リンクを出す', async () => {
    const wrapper = mountNavProjects({});
    await findRowButton(wrapper, 'Team Alpha')!.trigger('click');

    const hrefs = visibleHrefs(wrapper);
    expect(hrefs).toContain('/acme/projects/ALPHA/tasks');
    expect(hrefs).not.toContain('/acme/projects/ALPHA/labels');
    expect(hrefs).toContain('/acme/projects/ALPHA/reviews');
    expect(hrefs).toContain('/acme/projects/ALPHA/settings');
    expect(wrapper.text()).toContain('タスク');
    expect(wrapper.text()).not.toContain('ラベル');
    expect(wrapper.text()).toContain('レビュー');
    expect(wrapper.text()).toContain('設定');
  });

  // 個人プロジェクトは設定に入れない = GitHub 連携を張れないので、レビューも出さない
  it('個人プロジェクトには設定とレビューの子リンクを出さない', async () => {
    const wrapper = mountNavProjects({});
    await findRowButton(wrapper, 'Personal')!.trigger('click');

    const hrefs = wrapper.findAll('a').map((a) => a.attributes('href'));
    expect(hrefs).toContain('/acme/projects/ME01/tasks');
    expect(hrefs).not.toContain('/acme/projects/ME01/labels');
    expect(hrefs).not.toContain('/acme/projects/ME01/settings');
    expect(hrefs).not.toContain('/acme/projects/ME01/reviews');
  });

  it('現在のパスのプロジェクトは初期展開され、子が現在地になる', () => {
    const wrapper = mountNavProjects({ currentPath: '/acme/projects/ALPHA/tasks' });
    const activeChild = findChildLink(wrapper, '/acme/projects/ALPHA/tasks');
    expect(activeChild!.isVisible()).toBe(true);
    expect(activeChild!.attributes('aria-current')).toBe('page');
    expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('true');
    // 非カレントプロジェクトは初期折りたたみ（子リンクが見えない）
    expect(findRowButton(wrapper, 'Personal')!.attributes('aria-expanded')).toBe('false');
    expect(visibleHrefs(wrapper)).not.toContain('/acme/projects/ME01/tasks');
  });

  describe('現在の URL に追従して開く（TASK-474）', () => {
    it('後からそのプロジェクトへ移ると開き、手で開いた他のプロジェクトは閉じない', async () => {
      const wrapper = mountNavProjects({ currentPath: '/acme' });
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('false');
      await findRowButton(wrapper, 'Personal')!.trigger('click');
      expect(findRowButton(wrapper, 'Personal')!.attributes('aria-expanded')).toBe('true');

      await wrapper.setData({ currentPath: '/acme/projects/ALPHA/tasks' });
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('true');
      expect(findChildLink(wrapper, '/acme/projects/ALPHA/tasks')!.isVisible()).toBe(true);
      expect(findRowButton(wrapper, 'Personal')!.attributes('aria-expanded')).toBe('true');
    });

    it('手で畳んだ後は、同じプロジェクトの中で移っても畳んだまま', async () => {
      const wrapper = mountNavProjects({ currentPath: '/acme/projects/ALPHA/tasks' });
      await findRowButton(wrapper, 'Team Alpha')!.trigger('click');
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('false');

      await wrapper.setData({ currentPath: '/acme/projects/ALPHA/docs' });
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('false');

      // 見出しを押せば開き直せる
      await findRowButton(wrapper, 'Team Alpha')!.trigger('click');
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('true');
    });

    it('プロジェクト一覧が後から届いても、現在のプロジェクトを開く', async () => {
      const wrapper = mountNavProjects({
        currentPath: '/acme/projects/ALPHA/tasks',
        projects: [],
        loading: true,
      });
      await wrapper.setData({ projects: sampleProjects, loading: false });
      expect(findRowButton(wrapper, 'Team Alpha')!.attributes('aria-expanded')).toBe('true');
    });
  });

  it('子の active は境界付き前方一致（接頭辞違いの誤マッチなし・配下ページはマッチ）', () => {
    // 配下ページ（タスク詳細）でも「タスク」が active
    const detail = mountNavProjects({ currentPath: '/acme/projects/ALPHA/tasks/ALPHA-1' });
    const tasksChild = findChildLink(detail, '/acme/projects/ALPHA/tasks');
    expect(tasksChild!.attributes('aria-current')).toBe('page');
    // 接頭辞だけ一致する別パスは active にならない
    const prefix = mountNavProjects({ currentPath: '/acme/projects/ALPHA/tasks-archive' });
    const notActive = findChildLink(prefix, '/acme/projects/ALPHA/tasks');
    expect(notActive!.attributes('aria-current')).toBeUndefined();
  });

  it('アイコンの無いプロジェクトは見出しに頭文字を出す', () => {
    const wrapper = mountNavProjects({});
    // 見出しの最初の aria-hidden がアイコンの枠
    const iconOf = (name: string) => findRowButton(wrapper, name)!.find('[aria-hidden="true"]');
    expect(iconOf('Team Alpha').text()).toBe('T');
    expect(iconOf('Personal').text()).toBe('📝');
  });

  it('lists personal projects before shared projects', () => {
    const wrapper = mountNavProjects({});
    const text = wrapper.text();
    expect(text.indexOf('Personal')).toBeLessThan(text.indexOf('Team Alpha'));
  });

  it('shows loading state', () => {
    const wrapper = mountNavProjects({ projects: [], loading: true });
    expect(wrapper.text()).toContain('プロジェクトを読み込み中');
  });

  it('空状態は破線カードで、作成ボタンが create を emit する', async () => {
    const wrapper = mountNavProjects({ projects: [], canCreate: true });
    expect(wrapper.text()).toContain('プロジェクトはまだありません');
    // 見出し横の作成ボタンはアイコンだけ（aria-label）なので、文字を持つのはカードのボタン
    const createButton = wrapper
      .findAll('button')
      .find((b) => b.text().includes('プロジェクトを作成'));
    expect(createButton).toBeTruthy();
    await createButton!.trigger('click');
    expect(wrapper.vm.created).toBe(true);
  });

  it('shows error state and emits retry', async () => {
    const wrapper = mountNavProjects({ projects: [], error: true });
    expect(wrapper.text()).toContain('プロジェクト一覧を取得できませんでした');
    const retryButton = wrapper.findAll('button').find((b) => b.text() === '再試行');
    await retryButton!.trigger('click');
    expect(wrapper.vm.retried).toBe(true);
  });

  it('emits create when the heading button is clicked', async () => {
    const wrapper = mountNavProjects({ canCreate: true });
    const createButton = wrapper.find('button[aria-label="プロジェクトを作成"]');
    expect(createButton.exists()).toBe(true);
    await createButton.trigger('click');
    expect(wrapper.vm.created).toBe(true);
  });

  it('hides the create action when tenant slug is empty', () => {
    const wrapper = mountNavProjects({ tenantSlug: '', canCreate: true });
    expect(wrapper.find('button[aria-label="プロジェクトを作成"]').exists()).toBe(false);
  });

  it('プロジェクトを作れない人には、見出し横の作成ボタンを出さない', () => {
    const wrapper = mountNavProjects({ canCreate: false });
    expect(wrapper.find('button[aria-label="プロジェクトを作成"]').exists()).toBe(false);
    // 対照: 作れる人には出る
    const allowed = mountNavProjects({ canCreate: true });
    expect(allowed.find('button[aria-label="プロジェクトを作成"]').exists()).toBe(true);
  });

  it('プロジェクトを作れない人の空状態は、文言だけを出してボタンを出さない', () => {
    const wrapper = mountNavProjects({ projects: [], canCreate: false });
    expect(wrapper.text()).toContain('プロジェクトはまだありません');
    expect(findRowButton(wrapper, 'プロジェクトを作成')).toBeUndefined();
    expect(wrapper.find('button[aria-label="プロジェクトを作成"]').exists()).toBe(false);
  });

  it('ガントの口は、出す指定がある時だけタスクの次に出す', () => {
    const hidden = mountNavProjects({ currentPath: '/acme/projects/ALPHA/tasks' });
    expect(findChildLink(hidden, '/acme/projects/ALPHA/gantt')).toBeUndefined();
    hidden.unmount();

    const wrapper = mountNavProjects({
      currentPath: '/acme/projects/ALPHA/tasks',
      showGantt: true,
    });
    const hrefs = visibleHrefs(wrapper);
    expect(hrefs.indexOf('/acme/projects/ALPHA/gantt')).toBe(
      hrefs.indexOf('/acme/projects/ALPHA/tasks') + 1,
    );
    expect(findChildLink(wrapper, '/acme/projects/ALPHA/gantt')!.text()).toBe('ガントチャート');
  });

  it('予定の API が返さない個人プロジェクトには、ガントの口を出さない', () => {
    const wrapper = mountNavProjects({ currentPath: '/acme/projects/ME01/tasks', showGantt: true });
    expect(findChildLink(wrapper, '/acme/projects/ME01/tasks')).toBeDefined();
    expect(findChildLink(wrapper, '/acme/projects/ME01/gantt')).toBeUndefined();
  });

  it('ガントの頁にいる間は、ガントの口が現在地になりタスクはならない', () => {
    const wrapper = mountNavProjects({
      currentPath: '/acme/projects/ALPHA/gantt',
      showGantt: true,
    });
    const gantt = findChildLink(wrapper, '/acme/projects/ALPHA/gantt')!;
    expect(gantt.attributes('aria-current')).toBe('page');
    const tasks = findChildLink(wrapper, '/acme/projects/ALPHA/tasks')!;
    expect(tasks.attributes('aria-current')).toBeUndefined();
  });
});

describe('NavProjects の開発者モード', () => {
  function signIn(developer_mode: boolean) {
    setActivePinia(createPinia());
    useAuthStore().setUser({
      id: 'me',
      email: 'me@example.com',
      username: 'me',
      email_verified: true,
      is_admin: false,
      is_suspended: false,
      totp_enabled: false,
      developer_mode,
    });
  }

  function rightClick(element: Element) {
    const event = new MouseEvent('contextmenu', { bubbles: true, cancelable: true });
    element.dispatchEvent(event);
    return event;
  }

  afterEach(() => {
    idCopyMenu.value = null;
  });

  it('有効なら見出しの右クリックでプロジェクト ID のメニューを開く', () => {
    signIn(true);
    const wrapper = mountNavProjects({});
    const event = rightClick(findRowButton(wrapper, 'Team Alpha')!.element);

    expect(event.defaultPrevented).toBe(true);
    expect(idCopyMenu.value).toMatchObject({
      kind: 'project',
      id: '00000000-0000-4000-8000-000000000010',
      name: 'Team Alpha',
    });
  });

  it('子のリンクでは標準のメニューを残す', async () => {
    signIn(true);
    const wrapper = mountNavProjects({});
    await findRowButton(wrapper, 'Team Alpha')!.trigger('click');
    const event = rightClick(findChildLink(wrapper, '/acme/projects/ALPHA/tasks')!.element);

    expect(event.defaultPrevented).toBe(false);
    expect(idCopyMenu.value).toBeNull();
  });

  it('無効なら見出しでも標準のメニューを残す', () => {
    signIn(false);
    const wrapper = mountNavProjects({});
    const event = rightClick(findRowButton(wrapper, 'Team Alpha')!.element);

    expect(event.defaultPrevented).toBe(false);
    expect(idCopyMenu.value).toBeNull();
  });
});
