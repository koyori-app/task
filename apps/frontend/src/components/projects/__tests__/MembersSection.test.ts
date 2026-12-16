import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import MembersSection from '../MembersSection.vue';
import { pickerOption, pickerTrigger } from '@/components/__tests__/picker';
import type { components } from '@/generated/api';

const TENANT_ID = '11111111-1111-1111-1111-111111111111';
const PROJECT_ID = '00000000-0000-4000-8000-000000000010';
const ALICE_ID = '00000000-0000-0000-0000-00000000000a';
const BOB_ID = '00000000-0000-0000-0000-00000000000b';

function user(id: string, username: string): components['schemas']['UserSummary'] {
  return { id, username, avatar_url: null };
}

function projectMember(
  userId: string,
  username: string,
  role: components['schemas']['ProjectRole'],
): components['schemas']['ProjectMemberResponse'] {
  return {
    id: `pm-${userId}`,
    project_id: PROJECT_ID,
    user_id: userId,
    role,
    user: user(userId, username),
  };
}

function tenantMember(
  userId: string,
  username: string,
  role: components['schemas']['TenantRole'] = 'Member',
): components['schemas']['TenantMemberResponse'] {
  return {
    id: `tm-${userId}`,
    tenant_id: TENANT_ID,
    user_id: userId,
    role,
    user: user(userId, username),
    department: null,
    position: null,
    team: null,
  };
}

type MockState = {
  members: components['schemas']['ProjectMemberResponse'][];
  tenantMembers: components['schemas']['TenantMemberResponse'][];
  /** 400 以上を設定すると GET members が失敗する */
  listStatus?: number;
  /** 400 以上を設定すると GET tenant members（追加候補）が失敗する */
  tenantListStatus?: number;
  /** ログイン中の利用者。自分を外すときの警告に使う */
  viewerId?: string;
  addStatus?: number;
  updateStatus?: number;
  deleteStatus?: number;
  /** プロジェクトがテナントのメンバーを継承するか（既定は継承する） */
  inherit?: boolean;
  /** 個人プロジェクト（Inbox）にする */
  personal?: boolean;
  /** 400 以上を設定すると、継承の切り替え（PUT project）が失敗する */
  projectPutStatus?: number;
};

const jsonResponse = (data: unknown, status = 200) =>
  new Response(JSON.stringify(data), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });

function stubFetch(state: MockState) {
  const addBodies: unknown[] = [];
  const putRequests: { path: string; body: unknown }[] = [];
  const deletedPaths: string[] = [];
  const projectPuts: unknown[] = [];
  const project = () => ({
    id: PROJECT_ID,
    tenant_id: TENANT_ID,
    name: 'Alpha',
    description: '',
    key: 'ALPHA',
    icon_emoji: null,
    icon_url: null,
    is_personal: state.personal ?? false,
    personal_owner_id: null,
    inherit_tenant_members: state.inherit ?? true,
  });
  const fetchMock = vi.fn(async (req: Request) => {
    const pathname = new URL(req.url, 'http://localhost').pathname;
    const memberItemMatch = pathname.match(/\/projects\/[^/]+\/members\/([^/]+)$/);

    if (req.method === 'GET' && pathname.endsWith('/v1/auth/me')) {
      return jsonResponse({
        id: state.viewerId ?? ALICE_ID,
        username: 'alice',
        email: 'alice@example.com',
        avatar_url: null,
      });
    }
    if (req.method === 'GET' && pathname.endsWith(`/v1/tenants/${TENANT_ID}/members`)) {
      if (state.tenantListStatus) {
        return jsonResponse({ message: 'error' }, state.tenantListStatus);
      }
      return jsonResponse(state.tenantMembers);
    }
    if (req.method === 'GET' && pathname.endsWith(`/projects/${PROJECT_ID}/members`)) {
      if (state.listStatus) return jsonResponse({ message: 'error' }, state.listStatus);
      return jsonResponse(state.members);
    }
    if (req.method === 'POST' && pathname.endsWith(`/projects/${PROJECT_ID}/members`)) {
      const body = (await req.clone().json()) as { user_id: string; role: string };
      addBodies.push(body);
      if (state.addStatus) return jsonResponse({ message: 'error' }, state.addStatus);
      const tm = state.tenantMembers.find((m) => m.user_id === body.user_id);
      const created = projectMember(
        body.user_id,
        tm?.user.username ?? 'unknown',
        body.role as components['schemas']['ProjectRole'],
      );
      state.members = [...state.members, created];
      return jsonResponse(created, 201);
    }
    if (req.method === 'PUT' && memberItemMatch) {
      putRequests.push({ path: pathname, body: await req.clone().json() });
      if (state.updateStatus) return jsonResponse({ message: 'error' }, state.updateStatus);
      const userId = memberItemMatch[1];
      state.members = state.members.map((m) =>
        m.user_id === userId
          ? { ...m, role: (putRequests.at(-1)!.body as { role: never }).role }
          : m,
      );
      return jsonResponse(state.members.find((m) => m.user_id === userId));
    }
    if (req.method === 'DELETE' && memberItemMatch) {
      deletedPaths.push(pathname);
      if (state.deleteStatus) return jsonResponse({ message: 'error' }, state.deleteStatus);
      state.members = state.members.filter((m) => m.user_id !== memberItemMatch[1]);
      return new Response(null, { status: 204 });
    }
    if (pathname.endsWith(`/v1/tenants/${TENANT_ID}/projects/${PROJECT_ID}`)) {
      if (req.method === 'GET') return jsonResponse(project());
      if (req.method === 'PUT') {
        const body = (await req.clone().json()) as { inherit_tenant_members?: boolean };
        projectPuts.push(body);
        if (state.projectPutStatus) {
          return jsonResponse({ message: 'error' }, state.projectPutStatus);
        }
        state.inherit = body.inherit_tenant_members ?? state.inherit;
        return jsonResponse(project());
      }
    }
    return jsonResponse({ message: 'not-found' }, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
  return { addBodies, putRequests, deletedPaths, projectPuts };
}

function mountSection() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return mount(MembersSection, {
    props: { tenantId: TENANT_ID, projectId: PROJECT_ID },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
}

function bodyButton(label: string) {
  return [...document.body.querySelectorAll('button')].find((b) => b.textContent?.trim() === label);
}

function clickBodyButton(label: string) {
  const button = bodyButton(label);
  if (!button) throw new Error(`button "${label}" not found`);
  button.click();
}

enableAutoUnmount(afterEach);

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('MembersSection', () => {
  it('メンバーの名前とロールを一覧に表示する', async () => {
    stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Member')],
      tenantMembers: [tenantMember(ALICE_ID, 'alice'), tenantMember(BOB_ID, 'bob')],
    });
    const wrapper = mountSection();
    await flushPromises();

    const list = wrapper.get('[data-testid="member-list"]');
    expect(list.text()).toContain('alice');
    expect(list.text()).toContain('bob');
    expect(pickerTrigger(list.element, 'alice のロール').getAttribute('aria-label')).toBe(
      'alice のロール: 管理者',
    );
    expect(pickerTrigger(list.element, 'bob のロール').getAttribute('aria-label')).toBe(
      'bob のロール: メンバー',
    );
  });

  it('403 のときは管理者専用であることを表示し、追加フォームを出さない', async () => {
    stubFetch({ members: [], tenantMembers: [], listStatus: 403 });
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain(
      'メンバーを管理できるのは、テナントオーナー・テナント管理者とこのプロジェクトの管理者だけです。',
    );
    expect(wrapper.find('#member-candidate').exists()).toBe(false);
  });

  it('候補を選んで追加すると POST を送り、一覧に反映される', async () => {
    const { addBodies } = stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin')],
      tenantMembers: [tenantMember(ALICE_ID, 'alice'), tenantMember(BOB_ID, 'bob')],
    });
    const wrapper = mountSection();
    await flushPromises();

    pickerOption(wrapper.get('#member-candidate').element, 'bob').click();
    await flushPromises();

    clickBodyButton('追加');
    await flushPromises();

    expect(addBodies).toEqual([{ user_id: BOB_ID, role: 'Member' }]);
    expect(wrapper.get('[data-testid="member-list"]').text()).toContain('bob');
  });

  it('全テナントメンバーが参加済みなら追加候補が無いことを表示する', async () => {
    stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin')],
      tenantMembers: [tenantMember(ALICE_ID, 'alice')],
    });
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain('追加できるテナントメンバーがいません。');
    expect(bodyButton('追加')?.disabled).toBe(true);
  });

  it('追加候補の取得に失敗したら「いません」ではなく失敗として伝える', async () => {
    stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin')],
      // テナントには人が居るが、取得に失敗する
      tenantMembers: [tenantMember(BOB_ID, 'bob')],
      tenantListStatus: 500,
    });
    const wrapper = mountSection();
    await flushPromises();

    expect(wrapper.text()).toContain('追加候補を読み込めませんでした');
    // 「テナントに人が居ない」という別の事実にすり替えない
    expect(wrapper.text()).not.toContain('追加できるテナントメンバーがいません。');
    // メンバー一覧は読めているので出したまま
    expect(wrapper.get('[data-testid="member-list"]').text()).toContain('alice');
  });

  it('自分を外すときは、以後この画面を開けなくなることを伝える', async () => {
    stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Admin')],
      tenantMembers: [],
      viewerId: ALICE_ID,
    });
    mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「alice」を削除"]')
      ?.click();
    await flushPromises();
    // 警告は説明（aria-describedby が指す要素）に入れる。本文に並べると開いたときに読み上げられない
    const dialog = document.body.querySelector('dialog[open]')!;
    const description = document.getElementById(dialog.getAttribute('aria-describedby') ?? '');
    expect(description?.textContent).toContain('以後この設定画面は開けなくなります');

    // 他人を外すときは出さない
    clickBodyButton('キャンセル');
    await flushPromises();
    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「bob」を削除"]')
      ?.click();
    await flushPromises();
    expect(document.body.textContent).not.toContain('以後この設定画面は開けなくなります');
  });

  it.each([
    ['オーナー', 'Owner', false, false],
    ['共有プロジェクトの Admin', 'Admin', false, false],
    ['個人プロジェクトの Admin', 'Admin', true, true],
    ['Member', 'Member', false, true],
  ] as const)(
    '%sが自分を外すとき、画面を開けなくなると伝えるかは外した後の権限に合わせる',
    async (_label, role, personal, warns) => {
      stubFetch({
        members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Admin')],
        tenantMembers: [tenantMember(ALICE_ID, 'alice', role)],
        viewerId: ALICE_ID,
        personal,
      });
      mountSection();
      await flushPromises();
      document.body
        .querySelector<HTMLButtonElement>('button[aria-label="メンバー「alice」を削除"]')
        ?.click();
      await flushPromises();
      const text = document.body.querySelector('dialog[open]')?.textContent;
      expect(text).toContain('自分をこのプロジェクトから外します。');
      expect(text?.includes('以後この設定画面は開けなくなります')).toBe(warns);
    },
  );

  it('継承しないプロジェクトの最後の 1 人を外すときは、誰も入れなくなることを伝える', async () => {
    stubFetch({
      members: [projectMember(BOB_ID, 'bob', 'Admin')],
      tenantMembers: [],
      viewerId: ALICE_ID,
      inherit: false,
    });
    mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「bob」を削除"]')
      ?.click();
    await flushPromises();

    expect(document.body.textContent).toContain(
      'テナントのオーナーと Admin のほかは誰もこのプロジェクトに入れなくなるので、外せません',
    );
  });

  it('継承しないプロジェクトの最後の 1 人の削除が 409 なら、外せない訳を伝える', async () => {
    stubFetch({
      members: [projectMember(BOB_ID, 'bob', 'Viewer')],
      tenantMembers: [],
      viewerId: ALICE_ID,
      inherit: false,
      deleteStatus: 409,
    });
    mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「bob」を削除"]')
      ?.click();
    await flushPromises();
    clickBodyButton('削除する');
    await flushPromises();

    expect(document.body.textContent).toContain(
      '継承しないプロジェクトの最後のメンバーは外せません。',
    );
  });

  it('継承するプロジェクトでは、最後の 1 人を外しても入れる人は変わらないので警告しない', async () => {
    stubFetch({
      members: [projectMember(BOB_ID, 'bob', 'Admin')],
      tenantMembers: [],
      viewerId: ALICE_ID,
    });
    mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「bob」を削除"]')
      ?.click();
    await flushPromises();

    expect(document.body.textContent).toContain('「bob」をこのプロジェクトから外します');
    expect(document.body.textContent).not.toContain('最後のメンバーです');
  });

  it('ロール変更の 409 は最後の管理者であることを伝える', async () => {
    const { putRequests } = stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin')],
      tenantMembers: [tenantMember(ALICE_ID, 'alice')],
      updateStatus: 409,
    });
    const wrapper = mountSection();
    await flushPromises();

    pickerOption(pickerTrigger(wrapper.element, 'alice のロール'), 'メンバー').click();
    await flushPromises();

    expect(putRequests).toHaveLength(1);
    expect(putRequests[0].body).toEqual({ role: 'Member' });
    expect(wrapper.text()).toContain('最後の管理者「alice」は降格できません。');

    // 行の表示は元のロールへ戻る（サーバーが拒否したのに画面だけ「メンバー」に
    // 見えると、実際の権限と食い違う）。Picker をローカル state へ書き換えると
    // ここで落ちる
    expect(pickerTrigger(wrapper.element, 'alice のロール').getAttribute('aria-label')).toBe(
      'alice のロール: 管理者',
    );
  });

  it('ロール変更に成功すると PUT を送り、表示が新しいロールになる', async () => {
    const { putRequests } = stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Viewer')],
      tenantMembers: [],
    });
    const wrapper = mountSection();
    await flushPromises();

    pickerOption(pickerTrigger(wrapper.element, 'bob のロール'), 'メンバー').click();
    await flushPromises();

    expect(putRequests).toHaveLength(1);
    expect(putRequests[0].path.endsWith(`/members/${BOB_ID}`)).toBe(true);
    expect(pickerTrigger(wrapper.element, 'bob のロール').getAttribute('aria-label')).toBe(
      'bob のロール: メンバー',
    );
  });

  it('削除は確認ダイアログを経て DELETE を送り、一覧から消す', async () => {
    const { deletedPaths } = stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Member')],
      tenantMembers: [],
    });
    const wrapper = mountSection();
    await flushPromises();

    const removeButton = document.body.querySelector<HTMLButtonElement>(
      'button[aria-label="メンバー「bob」を削除"]',
    );
    if (!removeButton) throw new Error('remove button not found');
    removeButton.click();
    await flushPromises();

    expect(document.body.textContent).toContain('メンバーを削除しますか？');

    clickBodyButton('削除する');
    await flushPromises();

    expect(deletedPaths).toHaveLength(1);
    expect(deletedPaths[0].endsWith(`/members/${BOB_ID}`)).toBe(true);
    expect(wrapper.get('[data-testid="member-list"]').text()).not.toContain('bob');
  });

  it('確認ダイアログでキャンセルすると DELETE を送らない', async () => {
    const { deletedPaths } = stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin')],
      tenantMembers: [],
    });
    const wrapper = mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「alice」を削除"]')
      ?.click();
    await flushPromises();
    clickBodyButton('キャンセル');
    await flushPromises();

    expect(deletedPaths).toHaveLength(0);
    expect(wrapper.get('[data-testid="member-list"]').text()).toContain('alice');
  });

  it('削除の 409 は最後の管理者であることを伝え、一覧は残る', async () => {
    // 単独メンバーは外せる（継承へ戻る）ので、409 になるのは他のメンバーが残るとき
    stubFetch({
      members: [projectMember(ALICE_ID, 'alice', 'Admin'), projectMember(BOB_ID, 'bob', 'Viewer')],
      tenantMembers: [],
      deleteStatus: 409,
    });
    const wrapper = mountSection();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="メンバー「alice」を削除"]')
      ?.click();
    await flushPromises();
    clickBodyButton('削除する');
    await flushPromises();

    expect(document.body.textContent).toContain('最後の管理者は削除できません。');
    expect(wrapper.get('[data-testid="member-list"]').text()).toContain('alice');
  });

  /**
   * projectId が変わったら一覧も追従する。
   *
   * vike-vue はサイドバーからのプロジェクト切り替えでこのコンポーネントを
   * 作り直さないので、setup 時の props でクエリを組むと一覧だけが前の
   * プロジェクトのまま残り、削除・ロール変更は今のプロジェクトへ飛ぶ。
   * 相手は利用者 ID なので、表示されていない側から実際に人が外れる。
   */
  it('projectId が変わったら一覧を取り直す', async () => {
    const OTHER_PROJECT_ID = '00000000-0000-4000-8000-000000000020';
    const membersByProject: Record<string, string> = {
      [PROJECT_ID]: 'alice',
      [OTHER_PROJECT_ID]: 'bob',
    };
    const requestedProjects: string[] = [];

    vi.stubGlobal(
      'fetch',
      vi.fn(async (req: Request) => {
        const pathname = new URL(req.url, 'http://localhost').pathname;
        if (pathname.endsWith('/v1/auth/me')) {
          return jsonResponse({
            id: ALICE_ID,
            username: 'alice',
            email: 'alice@example.com',
            avatar_url: null,
          });
        }
        if (pathname.endsWith(`/v1/tenants/${TENANT_ID}/members`)) return jsonResponse([]);
        const match = pathname.match(/\/projects\/([^/]+)\/members$/);
        if (req.method === 'GET' && match) {
          const projectId = match[1];
          requestedProjects.push(projectId);
          const username = membersByProject[projectId];
          return jsonResponse(
            username
              ? [
                  {
                    id: `pm-${username}`,
                    project_id: projectId,
                    user_id: username === 'alice' ? ALICE_ID : BOB_ID,
                    role: 'Admin',
                    user: user(username === 'alice' ? ALICE_ID : BOB_ID, username),
                  },
                ]
              : [],
          );
        }
        return jsonResponse({ message: 'not-found' }, 404);
      }),
    );

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
    });
    const wrapper = mount(MembersSection, {
      props: { tenantId: TENANT_ID, projectId: PROJECT_ID },
      global: { plugins: [[VueQueryPlugin, { queryClient }]] },
      attachTo: document.body,
    });
    await flushPromises();
    expect(wrapper.get('[data-testid="member-list"]').text()).toContain('alice');

    await wrapper.setProps({ projectId: OTHER_PROJECT_ID });
    await flushPromises();

    expect(requestedProjects).toContain(OTHER_PROJECT_ID);
    const list = wrapper.get('[data-testid="member-list"]').text();
    expect(list).toContain('bob');
    expect(list).not.toContain('alice');
  });

  describe('テナントのメンバーの継承', () => {
    // koyori の Dialog は閉じても DOM に残るので、開いている物の字だけを見る
    const openDialogText = () =>
      [...document.body.querySelectorAll('dialog[open]')].map((d) => d.textContent).join('');
    /** 閉じた dialog のボタンも DOM に残るので、開いている dialog の中のボタンを押す */
    const clickOpenDialogButton = (label: string) => {
      const button = [...document.body.querySelectorAll('dialog[open] button')].find(
        (b) => b.textContent?.trim() === label,
      );
      if (!button) throw new Error(`open dialog button "${label}" not found`);
      (button as HTMLButtonElement).click();
    };

    it('継承する時は、テナントのメンバーが全員入れることと、載せた人の役が変わることを説明する', async () => {
      stubFetch({ members: [projectMember(ALICE_ID, 'alice', 'Admin')], tenantMembers: [] });
      const wrapper = mountSection();
      await flushPromises();

      expect(wrapper.get('[data-testid="members-rule"]').text()).toBe(
        'テナントのメンバーは全員、メンバーの役でこのプロジェクトに入れます。ここに載せた人は、選んだ役になります。',
      );
      const toggle = wrapper.get('#member-inherit');
      expect(toggle.attributes('aria-checked')).toBe('true');
    });

    it('継承しない時は、載っている人だけが入れることを説明する', async () => {
      stubFetch({ members: [], tenantMembers: [], inherit: false });
      const wrapper = mountSection();
      await flushPromises();

      expect(wrapper.get('[data-testid="members-rule"]').text()).toBe(
        'ここに載っている人だけが、このプロジェクトに入れます。テナントのオーナーと Admin には、載っていなくても引き続き見えます。',
      );
      expect(wrapper.get('#member-inherit').attributes('aria-checked')).toBe('false');
      expect(wrapper.get('#member-inherit-description').text()).toContain(
        'テナントのオーナーと Admin には引き続き見えます。',
      );
    });

    it('切る時は確かめの dialog を出し、確かめた時だけ PUT を送る', async () => {
      const { projectPuts } = stubFetch({
        members: [projectMember(ALICE_ID, 'alice', 'Admin')],
        tenantMembers: [],
      });
      const wrapper = mountSection();
      await flushPromises();

      await wrapper.get('#member-inherit').trigger('click');
      await flushPromises();
      expect(projectPuts).toEqual([]);
      expect(openDialogText()).toContain('テナントのメンバーの継承を切りますか？');
      expect(openDialogText()).toContain('テナントのオーナーと Admin は、切った後も入れます。');

      clickOpenDialogButton('キャンセル');
      await flushPromises();
      expect(projectPuts).toEqual([]);
      expect(openDialogText()).not.toContain('テナントのメンバーの継承を切りますか？');

      await wrapper.get('#member-inherit').trigger('click');
      await flushPromises();
      clickOpenDialogButton('継承を切る');
      await flushPromises();

      expect(projectPuts).toEqual([{ inherit_tenant_members: false }]);
      expect(wrapper.get('[data-testid="members-rule"]').text()).toBe(
        'ここに載っている人だけが、このプロジェクトに入れます。テナントのオーナーと Admin には、載っていなくても引き続き見えます。',
      );
    });

    it('誰も載っていない間は継承を切れず、訳を伝える', async () => {
      const { projectPuts } = stubFetch({ members: [], tenantMembers: [] });
      const wrapper = mountSection();
      await flushPromises();

      const toggle = wrapper.get('#member-inherit');
      expect(toggle.attributes('disabled')).toBeDefined();
      expect(wrapper.get('#member-inherit-description').text()).toContain(
        '誰もメンバーに載っていない間は、継承を切れません。',
      );
      await toggle.trigger('click');
      await flushPromises();
      expect(projectPuts).toEqual([]);
      expect(openDialogText()).not.toContain('テナントのメンバーの継承を切りますか？');
    });

    it('切る要求が 400 なら、誰も載っていないので切れないことを伝える', async () => {
      stubFetch({
        members: [projectMember(ALICE_ID, 'alice', 'Admin')],
        tenantMembers: [],
        projectPutStatus: 400,
      });
      const wrapper = mountSection();
      await flushPromises();

      await wrapper.get('#member-inherit').trigger('click');
      await flushPromises();
      clickOpenDialogButton('継承を切る');
      await flushPromises();

      expect(wrapper.text()).toContain(
        '誰もメンバーに載っていない間は、継承を切れません。先にメンバーを追加してください。',
      );
    });

    it('入れる時は確かめずに PUT を送る', async () => {
      const { projectPuts } = stubFetch({ members: [], tenantMembers: [], inherit: false });
      const wrapper = mountSection();
      await flushPromises();

      await wrapper.get('#member-inherit').trigger('click');
      await flushPromises();

      expect(projectPuts).toEqual([{ inherit_tenant_members: true }]);
      expect(openDialogText()).not.toContain('テナントのメンバーの継承を切りますか？');
    });

    it('切り替えの 403 は、切り替えられる人を伝える', async () => {
      stubFetch({ members: [], tenantMembers: [], inherit: false, projectPutStatus: 403 });
      const wrapper = mountSection();
      await flushPromises();

      await wrapper.get('#member-inherit').trigger('click');
      await flushPromises();

      expect(wrapper.text()).toContain(
        '継承を切り替えられるのは、テナントオーナー・テナント管理者とこのプロジェクトの管理者だけです。',
      );
    });
  });
});
