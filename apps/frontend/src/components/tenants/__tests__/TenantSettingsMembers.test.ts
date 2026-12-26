import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { createPinia } from 'pinia';
import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const {
  membersData,
  invitationsData,
  invitationsHasNextPage,
  fetchNextInvitations,
  meData,
  updateMutateAsync,
  deleteMutateAsync,
  inviteMutateAsync,
  resendMutateAsync,
  revokeMutateAsync,
  getReauthStatus,
} = vi.hoisted(() => ({
  getReauthStatus: vi.fn(),
  membersData: { value: [] as unknown[] },
  invitationsData: { value: undefined as unknown },
  invitationsHasNextPage: { value: false },
  fetchNextInvitations: vi.fn(),
  meData: { value: null as unknown },
  updateMutateAsync: vi.fn(),
  deleteMutateAsync: vi.fn(),
  inviteMutateAsync: vi.fn(),
  resendMutateAsync: vi.fn(),
  revokeMutateAsync: vi.fn(),
}));

vi.mock('@/lib/api-vue-query', () => ({
  ASSIGNABLE_USERS_PATH: '/v1/tenants/{tenant_id}/projects/{project_id}/assignable-users',
  LIST_PROJECTS_PATH: '/v1/tenants/{tenant_id}/projects',
  TENANT_INVITATIONS_PATH: '/v1/tenants/{tenant_id}/invitations',
  fetchClient: { GET: getReauthStatus },
  apiClient: {
    useQuery: () => ({
      data: membersData,
      isPending: { value: false },
      isError: { value: false },
    }),
    useMutation: (method: string, path: string) => ({
      mutateAsync: path.includes('/invitations')
        ? ({ post: path.endsWith('/resend') ? resendMutateAsync : inviteMutateAsync }[method] ??
          revokeMutateAsync)
        : method === 'delete'
          ? deleteMutateAsync
          : updateMutateAsync,
      isPending: { value: false },
    }),
  },
  useMeQuery: () => ({ data: meData }),
  useTenantInvitationsQuery: () => ({
    data: invitationsData,
    isError: { value: false },
    isFetching: { value: false },
    isFetchingNextPage: { value: false },
    isFetchNextPageError: { value: false },
    hasNextPage: invitationsHasNextPage,
    fetchNextPage: fetchNextInvitations,
  }),
}));

import { useReauthGate } from '@/composables/useReauthGate';
import { REAUTH_RESUME_NOTICE } from '@/lib/one-time-notice';
import TenantSettingsMembers from '../TenantSettingsMembers.vue';
import {
  accessibleText,
  pickerOption,
  pickerOptions,
  pickerTrigger,
} from '@/components/__tests__/picker';
import type { components } from '@/generated/api';

type TenantMemberResponse = components['schemas']['TenantMemberResponse'];

const TENANT_ID = '11111111-1111-4111-8111-111111111111';
const OWNER_ID = '22222222-2222-4222-8222-222222222222';
const ADMIN_ID = '33333333-3333-4333-8333-333333333333';
const MEMBER_ID = '44444444-4444-4444-8444-444444444444';

function member(
  userId: string,
  username: string,
  role: 'Owner' | 'Admin' | 'Member',
  accountKind: 'human' | 'bot' = 'human',
  avatarUrl: string | null = null,
): TenantMemberResponse {
  return {
    id: `row-${userId}`,
    tenant_id: TENANT_ID,
    user_id: userId,
    role,
    user: { id: userId, username, account_kind: accountKind, avatar_url: avatarUrl },
    department: null,
    position: null,
    team: null,
  };
}

/** 招待の一覧の 1 ページ目だけを読み込んだ状態にする。 */
function setInvitations(invitations: unknown[], total = invitations.length) {
  invitationsData.value = { pages: [{ invitations, total, next_cursor: null }] };
}

let wrapper: VueWrapper;

/** 操作するのは Admin 本人。オーナーは別人なので、自分の行にも除名ボタンの条件が効く。 */
function mountMembers(
  asUserId = ADMIN_ID,
  rows = [
    member(OWNER_ID, 'owner', 'Owner'),
    member(ADMIN_ID, 'admin', 'Admin'),
    member(MEMBER_ID, 'member', 'Member'),
  ],
) {
  membersData.value = rows;
  meData.value = { id: asUserId, username: 'me', avatar_url: null };
  wrapper = mount(TenantSettingsMembers, {
    props: { tenant: { id: TENANT_ID, display_id: 'alpha', name: 'Alpha', owner_id: OWNER_ID } },
    global: {
      plugins: [
        createPinia(),
        [
          VueQueryPlugin,
          { queryClient: new QueryClient({ defaultOptions: { queries: { retry: false } } }) },
        ],
      ],
      // BOT の欄は己の試験（TenantBotsSection.test.ts）で縛る。ここではメンバーの欄だけを見る
      stubs: { TenantBotsSection: true },
    },
  });
  return wrapper;
}

function actionButton(label: string) {
  const button = wrapper
    .get('dialog[open]')
    .findAll('button')
    .find((b) => b.text().trim() === label);
  if (!button) throw new Error(`button "${label}" not found`);
  return button;
}

describe('TenantSettingsMembers', () => {
  beforeEach(() => {
    setInvitations([]);
    invitationsHasNextPage.value = false;
    fetchNextInvitations.mockReset();
    updateMutateAsync.mockReset().mockResolvedValue(undefined);
    deleteMutateAsync.mockReset().mockResolvedValue(undefined);
    inviteMutateAsync.mockReset().mockResolvedValue(undefined);
    resendMutateAsync.mockReset().mockResolvedValue(undefined);
    revokeMutateAsync.mockReset().mockResolvedValue(undefined);
    getReauthStatus.mockReset();
  });

  afterEach(() => {
    wrapper?.unmount();
    vi.restoreAllMocks();
  });

  it('BOT の行の役の選び手には Admin を出さず、人の行には出す', () => {
    const BOT_ID = '55555555-5555-4555-8555-555555555555';
    const wrapper = mountMembers(OWNER_ID, [
      member(OWNER_ID, 'owner', 'Owner'),
      member(ADMIN_ID, 'admin', 'Admin'),
      member(MEMBER_ID, 'member', 'Member'),
      member(BOT_ID, 'release-bot', 'Member', 'bot'),
    ]);
    const roleNames = (label: string) =>
      pickerOptions(pickerTrigger(wrapper.element, label)).map((option) => accessibleText(option));

    expect(roleNames('release-botのロール').some((name) => name.startsWith('Admin'))).toBe(false);
    expect(roleNames('release-botのロール').some((name) => name.startsWith('Member'))).toBe(true);
    expect(roleNames('memberのロール').some((name) => name.startsWith('Admin'))).toBe(true);
  });

  describe('Admin の付け外しはオーナーだけ', () => {
    const OTHER_ADMIN_ID = '66666666-6666-4666-8666-666666666666';
    const rows = [
      member(OWNER_ID, 'owner', 'Owner'),
      member(ADMIN_ID, 'admin', 'Admin'),
      member(OTHER_ADMIN_ID, 'other', 'Admin'),
      member(MEMBER_ID, 'member', 'Member'),
    ];
    const offersAdmin = (label: string) =>
      pickerOptions(pickerTrigger(wrapper.element, label)).some((option) =>
        accessibleText(option).startsWith('Admin'),
      );
    const rowOf = (username: string) =>
      wrapper
        .findAll('li')
        .find((li) => li.find('a').exists() && li.find('a').text() === username)!;

    it('Admin から見た他の Admin の行は、ロールの選択と外すボタンの代わりに文字を出す', () => {
      mountMembers(ADMIN_ID, rows);
      const other = rowOf('other');
      expect(other.find('[aria-label^="otherのロール"]').exists()).toBe(false);
      expect(other.find('button[aria-label="otherを外す"]').exists()).toBe(false);
      expect(other.findAll('span').some((span) => span.text() === 'Admin')).toBe(true);
      expect(other.find('button[aria-label="otherの所属を編集"]').exists()).toBe(true);
      // 自分の行は降格できるよう選択を残し、今の値を表示する
      expect(pickerTrigger(wrapper.element, 'adminのロール').getAttribute('aria-label')).toBe(
        'adminのロール: Admin',
      );
    });

    it('Admin には、行と招待のロールの選択肢に Admin を出さない', () => {
      mountMembers(ADMIN_ID, rows);
      expect(offersAdmin('memberのロール')).toBe(false);
      expect(offersAdmin('招待するロール')).toBe(false);
    });

    it('オーナーは Admin の行を操作でき、行と招待で Admin を選べる', () => {
      mountMembers(OWNER_ID, rows);
      expect(offersAdmin('otherのロール')).toBe(true);
      expect(
        wrapper.get('button[aria-label="otherを外す"]').attributes('disabled'),
      ).toBeUndefined();
      expect(offersAdmin('memberのロール')).toBe(true);
      expect(offersAdmin('招待するロール')).toBe(true);
    });

    it('Admin の招待の再送はオーナーにだけ出し、取り消しはどちらにも出す', () => {
      setInvitations(
        (['Admin', 'Member'] as const).map((role) => ({
          id: `invitation-${role}`,
          tenant_id: TENANT_ID,
          email: `${role}@example.com`,
          role,
          expires_at: '2999-01-08T00:00:00Z',
          created_at: '2999-01-01T00:00:00Z',
        })),
      );
      for (const [userId, resendable] of [
        [ADMIN_ID, false],
        [OWNER_ID, true],
      ] as const) {
        mountMembers(userId, rows);
        expect(
          wrapper.find('button[aria-label="Admin@example.comへ招待を送り直す"]').exists(),
        ).toBe(resendable);
        expect(
          wrapper.find('button[aria-label="Member@example.comへ招待を送り直す"]').exists(),
        ).toBe(true);
        expect(
          wrapper.find('button[aria-label="Admin@example.comへの招待を取り消す"]').exists(),
        ).toBe(true);
        wrapper.unmount();
      }
    });
  });

  describe('Admin を付ける前の本人確認', () => {
    const gate = useReauthGate();

    beforeEach(() => {
      getReauthStatus.mockResolvedValue({
        data: {
          fresh: false,
          expires_at: null,
          remaining_secs: null,
          window_secs: 300,
          methods: { password: true, passkey: false, oauth: [] },
        },
      });
      setInvitations(
        (['Admin', 'Member'] as const).map((role) => ({
          id: `invitation-${role}`,
          tenant_id: TENANT_ID,
          email: `${role}@example.com`,
          role,
          expires_at: '2999-01-08T00:00:00Z',
          created_at: '2999-01-01T00:00:00Z',
        })),
      );
      mountMembers(OWNER_ID);
    });

    async function pickRole(label: string, role: string) {
      pickerOption(pickerTrigger(wrapper.element, label), role).click();
      await flushPromises();
    }
    async function invite() {
      await wrapper.get('input[type="email"]').setValue('new@example.com');
      await wrapper.get('form').trigger('submit');
      await flushPromises();
    }
    async function resend(role: string) {
      await wrapper
        .get(`button[aria-label="${role}@example.comへ招待を送り直す"]`)
        .trigger('click');
      await flushPromises();
    }
    async function answer(ok: boolean) {
      expect(gate.state.resume).toEqual({ kind: 'grant-tenant-admin', tenantId: TENANT_ID });
      expect(gate.state.open).toBe(true);
      gate.finish(ok);
      await flushPromises();
    }

    it('Admin への変更は、確かめてから送る。取り消したら送らず、ロールの表示も変えない', async () => {
      await pickRole('memberのロール', 'Admin');
      await answer(false);
      expect(updateMutateAsync).not.toHaveBeenCalled();
      expect(accessibleText(pickerTrigger(wrapper.element, 'memberのロール'))).toContain('Member');
      expect(wrapper.find('p[role="alert"]').exists()).toBe(false);

      await pickRole('memberのロール', 'Admin');
      await answer(true);
      expect(updateMutateAsync).toHaveBeenCalledExactlyOnceWith({
        params: { path: { tenant_id: TENANT_ID, user_id: MEMBER_ID } },
        body: { role: 'Admin' },
      });
    });

    it('Admin の招待を取り消したら、送らずにアドレスを残す', async () => {
      await pickRole('招待するロール', 'Admin');
      await invite();
      await answer(false);
      expect(inviteMutateAsync).not.toHaveBeenCalled();
      expect((wrapper.get('input[type="email"]').element as HTMLInputElement).value).toBe(
        'new@example.com',
      );
      expect(wrapper.find('p[role="status"]').exists()).toBe(false);

      await wrapper.get('form').trigger('submit');
      await flushPromises();
      await answer(true);
      expect(inviteMutateAsync).toHaveBeenCalledExactlyOnceWith({
        params: { path: { tenant_id: TENANT_ID } },
        body: { email: 'new@example.com', role: 'Admin' },
      });
    });

    it('Admin の招待の再送も確かめてから送る', async () => {
      await resend('Admin');
      await answer(false);
      expect(resendMutateAsync).not.toHaveBeenCalled();
      await resend('Admin');
      await answer(true);
      expect(resendMutateAsync).toHaveBeenCalledOnce();
    });

    it('Admin を付けない操作は確かめずに送る', async () => {
      await pickRole('memberのロール', 'Viewer');
      await pickRole('adminのロール', 'Member');
      await invite();
      await resend('Member');

      expect(getReauthStatus).not.toHaveBeenCalled();
      expect(updateMutateAsync).toHaveBeenCalledTimes(2);
      expect(inviteMutateAsync).toHaveBeenCalledOnce();
      expect(resendMutateAsync).toHaveBeenCalledOnce();
    });

    it('本人確認の状態を問えなければ、送らずに知らせる', async () => {
      getReauthStatus.mockRejectedValue(new TypeError('Failed to fetch'));
      await pickRole('memberのロール', 'Admin');
      expect(updateMutateAsync).not.toHaveBeenCalled();
      expect(wrapper.get('p[role="alert"]').text()).toContain(
        '本人確認の状態を確かめられませんでした。',
      );
    });

    it('連携で確かめて戻ったら、案内だけを出す', async () => {
      wrapper.unmount();
      window.sessionStorage.setItem(
        REAUTH_RESUME_NOTICE,
        JSON.stringify({ kind: 'grant-tenant-admin', tenantId: TENANT_ID, via: 'github' }),
      );
      mountMembers(OWNER_ID);
      await flushPromises();

      expect(wrapper.get('p[role="status"]').text()).toBe(
        '本人確認ができました。もう一度操作してください。',
      );
      expect(updateMutateAsync).not.toHaveBeenCalled();
      expect(inviteMutateAsync).not.toHaveBeenCalled();
    });
  });

  it('アバターの画像があるメンバーは画像を、無いメンバーは頭文字を出す', () => {
    const wrapper = mountMembers(ADMIN_ID, [
      member(OWNER_ID, 'owner', 'Owner', 'human', 'https://example.test/owner.png'),
      member(MEMBER_ID, 'member', 'Member'),
    ]);
    const rowOf = (username: string) => {
      const row = wrapper.findAll('li').find((li) => li.find(`a`).text() === username);
      if (!row) throw new Error(`row "${username}" not found`);
      return row;
    };

    expect(rowOf('owner').get('img').attributes('src')).toBe('https://example.test/owner.png');
    expect(rowOf('member').find('img').exists()).toBe(false);
    expect(rowOf('member').get('[role=img]').text()).toBe('m');
  });

  it('Admin 本人の除名は塞ぐが、他のメンバーは外せる', async () => {
    const wrapper = mountMembers();

    const self = wrapper.get('button[aria-label="adminを外す"]');
    expect(self.attributes('disabled')).toBeDefined();
    await self.trigger('click');
    await flushPromises();
    expect(deleteMutateAsync).not.toHaveBeenCalled();

    const other = wrapper.get('button[aria-label="memberを外す"]');
    expect(other.attributes('disabled')).toBeUndefined();
    await other.trigger('click');
    await flushPromises();
    expect(deleteMutateAsync).not.toHaveBeenCalled();
    await actionButton('外す').trigger('click');
    await flushPromises();
    expect(deleteMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, user_id: MEMBER_ID } },
    });
  });

  it('処理中の連打で同じ要求を二重に送らない', async () => {
    let finish!: () => void;
    deleteMutateAsync.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          finish = () => resolve();
        }),
    );
    const wrapper = mountMembers();

    const other = wrapper.get('button[aria-label="memberを外す"]');
    await other.trigger('click');
    await actionButton('外す').trigger('click');
    await actionButton('外しています…').trigger('click');
    expect(wrapper.find('dialog[open]').exists()).toBe(true);
    expect(deleteMutateAsync).toHaveBeenCalledTimes(1);

    finish();
    await flushPromises();
    expect(wrapper.find('dialog[open]').exists()).toBe(false);
    expect(deleteMutateAsync).toHaveBeenCalledTimes(1);
  });

  it('除外は確認を経てから DELETE を送り、キャンセルすれば送らない', async () => {
    mountMembers();
    const remove = wrapper.get('button[aria-label="memberを外す"]');
    await remove.trigger('click');
    expect(deleteMutateAsync).not.toHaveBeenCalled();
    expect(wrapper.get('dialog[open]').text()).toContain('「member」をこのテナントから外します');
    await actionButton('キャンセル').trigger('click');
    expect(deleteMutateAsync).not.toHaveBeenCalled();
    expect(wrapper.find('dialog[open]').exists()).toBe(false);
    await remove.trigger('click');
    await actionButton('外す').trigger('click');
    await flushPromises();
    expect(deleteMutateAsync).toHaveBeenCalledTimes(1);
    expect(wrapper.find('dialog[open]').exists()).toBe(false);
  });

  it('除外に失敗したら理由をダイアログに出し、閉じない', async () => {
    deleteMutateAsync.mockRejectedValue(new Error('failed'));
    mountMembers();
    await wrapper.get('button[aria-label="memberを外す"]').trigger('click');
    await actionButton('外す').trigger('click');
    await flushPromises();
    expect(wrapper.get('dialog[open] [role="alert"]').text()).toContain(
      'メンバーを外せませんでした',
    );
  });

  it('自分を Admin から降格するときは失う操作を説明して確認する', async () => {
    mountMembers();
    const select = async () => {
      pickerOption(pickerTrigger(wrapper.element, 'adminのロール'), 'Member').click();
      await flushPromises();
    };
    await select();
    expect(updateMutateAsync).not.toHaveBeenCalled();
    const text = wrapper.get('dialog[open]').text();
    for (const lost of [
      '招待・ロール変更・所属の編集・除外',
      'BOT の管理',
      '共有プロジェクトの作成・設定変更・削除とメンバー・Webhook の管理',
      'テナントの設定の変更',
      '2FA 強制の切り替えと PAT の一括失効',
      '他人のコメントや添付などの整理',
      '自分がメンバーに載っていないものには入れなくなります',
      'メンバーと Webhook の管理だけは続けられます',
      'Admin に戻せるのはテナントオーナーだけです',
      '自分が Admin に戻るか、テナントオーナーか他の Admin が再送するまで承諾できなくなります',
    ]) {
      expect(text).toContain(lost);
    }
    // PAT の発行は Member と Viewer にもできるので、降格で失うものに挙げない
    expect(text).not.toContain('PAT の発行');
    await actionButton('キャンセル').trigger('click');
    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(pickerTrigger(wrapper.element, 'adminのロール').getAttribute('aria-label')).toBe(
      'adminのロール: Admin',
    );
    const invalidate = vi.spyOn(QueryClient.prototype, 'invalidateQueries');
    await select();
    await actionButton('変更する').trigger('click');
    await flushPromises();
    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, user_id: ADMIN_ID } },
      body: { role: 'Member' },
    });
    // 入れなくなったプロジェクトをサイドバーに残さない
    expect(invalidate).toHaveBeenCalledWith({
      queryKey: ['get', '/v1/tenants/{tenant_id}/projects'],
    });
    invalidate.mockRestore();
    expect(wrapper.find('dialog[open]').exists()).toBe(false);
  });

  it('他人のロール変更は確認なしで送る', async () => {
    mountMembers();
    pickerOption(pickerTrigger(wrapper.element, 'memberのロール'), 'Viewer').click();
    await flushPromises();
    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, user_id: MEMBER_ID } },
      body: { role: 'Viewer' },
    });
    expect(wrapper.find('dialog[open]').exists()).toBe(false);
  });

  it('他人のロール変更の失敗は一覧に 1 回だけ出し、閉じたダイアログには描かない', async () => {
    updateMutateAsync.mockRejectedValue(new Error('failed'));
    mountMembers();
    pickerOption(pickerTrigger(wrapper.element, 'memberのロール'), 'Viewer').click();
    await flushPromises();
    const alerts = wrapper
      .findAll('[role="alert"]')
      .filter((alert) => alert.text().includes('ロールを変更できませんでした'));
    expect(alerts).toHaveLength(1);
    expect(alerts[0]!.element.closest('dialog')).toBeNull();
  });

  it('メールアドレスとロールで招待を送り、入力を空にする', async () => {
    const wrapper = mountMembers();

    const submit = wrapper.get('form button[type="submit"]');
    expect(submit.attributes('disabled'), '形の崩れたアドレスでは送れない').toBeDefined();

    await wrapper.get('input[type="email"]').setValue(' new@example.com ');
    expect(submit.attributes('disabled')).toBeUndefined();
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(inviteMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID } },
      body: { email: 'new@example.com', role: 'Member' },
    });
    // Picker も読み上げ用の role=status を持つので、知らせの段落に絞る
    expect(wrapper.get('p[role="status"]').text()).toContain('new@example.com に招待を送りました');
    expect((wrapper.get('input[type="email"]').element as HTMLInputElement).value).toBe('');
  });

  it('既にメンバーのアドレスは理由を出し、入力を残す', async () => {
    inviteMutateAsync.mockRejectedValue({ response: { status: 409 } });
    const wrapper = mountMembers();

    await wrapper.get('input[type="email"]').setValue('member@example.com');
    await wrapper.get('form').trigger('submit');
    await flushPromises();

    expect(wrapper.get('[role="alert"]').text()).toContain('既にメンバーです');
    expect((wrapper.get('input[type="email"]').element as HTMLInputElement).value).toBe(
      'member@example.com',
    );
  });

  it('保留中の招待を期限つきで並べ、再送と取り消しを対応する口へ送る', async () => {
    setInvitations([
      {
        id: 'inv-live',
        tenant_id: TENANT_ID,
        email: 'live@example.com',
        role: 'Member',
        expires_at: '2999-01-01T00:00:00Z',
        created_at: '2026-01-01T00:00:00Z',
      },
      {
        id: 'inv-expired',
        tenant_id: TENANT_ID,
        email: 'expired@example.com',
        role: 'Viewer',
        expires_at: '2000-01-01T00:00:00Z',
        created_at: '2000-01-01T00:00:00Z',
      },
    ]);
    const wrapper = mountMembers();

    const rows = wrapper.findAll('li').filter((li) => li.text().includes('@example.com'));
    expect(rows).toHaveLength(2);
    expect(rows[0]!.text()).not.toContain('期限切れ');
    expect(rows[1]!.text()).toContain('期限切れ');

    await wrapper.get('button[aria-label="expired@example.comへ招待を送り直す"]').trigger('click');
    await flushPromises();
    expect(resendMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, invitation_id: 'inv-expired' } },
    });

    await wrapper.get('button[aria-label="live@example.comへの招待を取り消す"]').trigger('click');
    await flushPromises();
    expect(revokeMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, invitation_id: 'inv-live' } },
    });
  });

  it('続きのある招待の一覧は、総数と「もっと見る」を出して続きを読む', async () => {
    const invitation = {
      id: 'inv-1',
      tenant_id: TENANT_ID,
      email: 'first@example.com',
      role: 'Member',
      expires_at: '2999-01-01T00:00:00Z',
      created_at: '2026-01-01T00:00:00Z',
    };
    const loadMore = () => wrapper.findAll('button').find((b) => b.text().trim() === 'もっと見る');
    const section = () =>
      wrapper.findAll('section').find((s) => s.find('h2').text() === '保留中の招待')!;

    setInvitations([invitation], 21);
    invitationsHasNextPage.value = true;
    mountMembers();
    expect(section().get('h2 + span').text()).toBe('21');
    await loadMore()!.trigger('click');
    expect(fetchNextInvitations).toHaveBeenCalledOnce();
    wrapper.unmount();

    // 対照: 続きが無ければボタンを出さない
    setInvitations([invitation]);
    invitationsHasNextPage.value = false;
    mountMembers();
    expect(section().get('h2 + span').text()).toBe('1');
    expect(loadMore()).toBeUndefined();
  });

  it('管理者でなければ招待の欄を出さない', () => {
    const wrapper = mountMembers(MEMBER_ID);
    expect(wrapper.find('input[type="email"]').exists()).toBe(false);
  });

  it('所属をダイアログから保存すると、部署・役職・チームだけを送る（role は送らない）', async () => {
    const wrapper = mountMembers(ADMIN_ID, [
      member(OWNER_ID, 'owner', 'Owner'),
      member(ADMIN_ID, 'admin', 'Admin'),
      { ...member(MEMBER_ID, 'member', 'Member'), department: '開発部', team: '基盤' },
    ]);
    expect(wrapper.text()).toContain('開発部 · 基盤');

    await wrapper.get('button[aria-label="memberの所属を編集"]').trigger('click');
    expect(wrapper.get('dialog').attributes('open')).toBeDefined();
    expect((wrapper.get('#org-profile-department').element as HTMLInputElement).value).toBe(
      '開発部',
    );
    expect(wrapper.get('#org-profile-department').attributes('maxlength')).toBe('100');
    await wrapper.get('#org-profile-position').setValue('課長');
    await wrapper.get('#org-profile-team').setValue('');
    await wrapper.findAll('form').at(-1)!.trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledTimes(1);
    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, user_id: MEMBER_ID } },
      body: { department: '開発部', position: '課長', team: '' },
    });
    expect(wrapper.get('dialog').attributes('open'), '保存後は閉じる').toBeUndefined();
  });

  it('オーナー本人は自分の所属を保存でき、再読み込み後も表示される', async () => {
    const wrapper = mountMembers(OWNER_ID);
    await wrapper.get('button[aria-label="ownerの所属を編集"]').trigger('click');
    expect(wrapper.get('dialog').attributes('open')).toBeDefined();
    await wrapper.get('#org-profile-department').setValue('経営企画');
    await wrapper.get('#org-profile-position').setValue('代表');
    await wrapper.get('#org-profile-team').setValue('役員');
    await wrapper.findAll('form').at(-1)!.trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledTimes(1);
    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_ID, user_id: OWNER_ID } },
      body: { department: '経営企画', position: '代表', team: '役員' },
    });
    expect(wrapper.get('dialog').attributes('open'), '保存後は閉じる').toBeUndefined();

    // 再読み込み: 保存した値が行に出て、編集欄にも戻る
    wrapper.unmount();
    const reloaded = mountMembers(OWNER_ID, [
      {
        ...member(OWNER_ID, 'owner', 'Owner'),
        department: '経営企画',
        position: '代表',
        team: '役員',
      },
    ]);
    expect(reloaded.text()).toContain('経営企画 · 代表 · 役員');
    await reloaded.get('button[aria-label="ownerの所属を編集"]').trigger('click');
    expect((reloaded.get('#org-profile-position').element as HTMLInputElement).value).toBe('代表');
  });

  it('オーナー本人でも自分のロール変更と除外の操作は出さない', () => {
    const wrapper = mountMembers(OWNER_ID);
    expect(wrapper.find('button[aria-label="ownerを外す"]').exists()).toBe(false);
    expect(wrapper.find('[aria-label="ownerのロール"]').exists()).toBe(false);
    // 対照: 他のメンバーの操作は残っている
    expect(wrapper.find('button[aria-label="memberを外す"]').exists()).toBe(true);
    expect(wrapper.find('button[aria-label="memberの所属を編集"]').exists()).toBe(true);
  });

  it('Owner の行は Admin から見てもロールの選択と外すボタンを出さず、説明を出す', () => {
    const wrapper = mountMembers(ADMIN_ID);
    expect(wrapper.find('[aria-label="ownerのロール"]').exists()).toBe(false);
    expect(wrapper.find('button[aria-label="ownerを外す"]').exists()).toBe(false);
    expect(wrapper.text()).toContain('テナントの設定と削除を含む、すべての操作ができる');
    // 対照: Member の行には選び手が出て、そこに Owner と Admin は並ばない
    const options = pickerOptions(pickerTrigger(wrapper.element, 'memberのロール')).map((option) =>
      accessibleText(option),
    );
    expect(options.some((name) => name.startsWith('Viewer'))).toBe(true);
    expect(options.some((name) => name.startsWith('Admin'))).toBe(false);
    expect(options.some((name) => name.startsWith('Owner'))).toBe(false);
  });

  it('一覧に本人の行を補わない（オーナーも API の行だけを出す）', () => {
    const wrapper = mountMembers(OWNER_ID, [member(MEMBER_ID, 'member', 'Member')]);
    expect(wrapper.findAll('li').some((li) => li.text().includes('(あなた)'))).toBe(false);
    // 自分の行が無ければ管理者として扱わない
    expect(wrapper.find('input[type="email"]').exists()).toBe(false);
    expect(wrapper.find('button[aria-label="memberの所属を編集"]').exists()).toBe(false);
  });

  it('所属の編集ボタンは管理者にだけ出し、他人のオーナー行には出さない', () => {
    const asAdmin = mountMembers();
    expect(asAdmin.find('button[aria-label="memberの所属を編集"]').exists()).toBe(true);
    expect(asAdmin.find('button[aria-label="ownerの所属を編集"]').exists()).toBe(false);
    asAdmin.unmount();

    const asMember = mountMembers(MEMBER_ID);
    expect(asMember.find('button[aria-label="memberの所属を編集"]').exists()).toBe(false);
    expect(asMember.find('button[aria-label="adminの所属を編集"]').exists()).toBe(false);
  });
});
