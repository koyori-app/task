import { flushPromises, mount, type VueWrapper } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent, h } from 'vue';

import { REAUTH_RESUME_NOTICE } from '@/lib/one-time-notice';
import type { ReauthStatus } from '@/lib/reauth';
import { ReauthStatusError, useReauthGate } from '../useReauthGate';
import { useTenantReauth } from '../useTenantReauth';

const { getStatus } = vi.hoisted(() => ({ getStatus: vi.fn() }));
vi.mock('@/lib/api-vue-query', () => ({ fetchClient: { GET: getStatus } }));

const PATH = '/alpha/settings';
const status = (fresh: boolean): { data: ReauthStatus } => ({
  data: {
    fresh,
    expires_at: null,
    remaining_secs: fresh ? 300 : null,
    window_secs: 300,
    methods: { password: true, passkey: false, oauth: [] },
  },
});
/** openapi-react-query 系のクライアントが投げる形。本文は `error` に入る。 */
const apiError = (message: string) => ({ error: { message }, response: { status: 403 } });

const gate = useReauthGate();
const onReturned = vi.fn();
let wrapper: VueWrapper;
let withReauth: ReturnType<typeof useTenantReauth>['withReauth'];

function mountHost() {
  wrapper = mount(
    defineComponent({
      setup() {
        ({ withReauth } = useTenantReauth(
          { kind: 'delete-tenant', tenantId: 'alpha-id' },
          PATH,
          onReturned,
        ));
        return () => h('div');
      },
    }),
  );
}

function returnFromOAuth(marker: object, search = '') {
  window.sessionStorage.setItem(REAUTH_RESUME_NOTICE, JSON.stringify(marker));
  window.history.replaceState({ vike: 'routed' }, '', `${PATH}${search}`);
}

describe('useTenantReauth', () => {
  beforeEach(() => {
    getStatus.mockReset().mockResolvedValue(status(true));
    onReturned.mockReset();
    window.sessionStorage.clear();
    window.history.replaceState({}, '', PATH);
  });

  afterEach(() => {
    wrapper?.unmount();
    gate.finish(false);
  });

  it('印があれば、dialog を出さずに実行する', async () => {
    mountHost();
    const op = vi.fn().mockResolvedValue(undefined);

    await expect(withReauth(op)).resolves.toBe(true);
    expect(op).toHaveBeenCalledOnce();
    expect(gate.state.open).toBe(false);
  });

  it('印が無ければ確かめるまで待ち、確かめたら 1 回実行する', async () => {
    getStatus.mockResolvedValue(status(false));
    mountHost();
    const op = vi.fn().mockResolvedValue(undefined);
    const result = withReauth(op);
    await flushPromises();
    expect(gate.state.open).toBe(true);
    expect(op).not.toHaveBeenCalled();

    gate.finish(true);
    await expect(result).resolves.toBe(true);
    expect(op).toHaveBeenCalledOnce();
  });

  it('取り消したら実行しない', async () => {
    getStatus.mockResolvedValue(status(false));
    mountHost();
    const op = vi.fn();
    const result = withReauth(op);
    await flushPromises();
    gate.finish(false);

    await expect(result).resolves.toBe(false);
    expect(op).not.toHaveBeenCalled();
  });

  it('状態を問えなければ、実行せずに投げる', async () => {
    getStatus.mockRejectedValue(new TypeError('Failed to fetch'));
    mountHost();
    const op = vi.fn();

    await expect(withReauth(op)).rejects.toBeInstanceOf(ReauthStatusError);
    expect(op).not.toHaveBeenCalled();
  });

  it('問うた後に期限が切れたら、もう一度だけ確かめて送り直す', async () => {
    mountHost();
    const op = vi
      .fn()
      .mockRejectedValueOnce(apiError('reauth-required'))
      .mockResolvedValue(undefined);
    getStatus.mockResolvedValueOnce(status(true)).mockResolvedValue(status(false));
    const result = withReauth(op);
    await flushPromises();
    expect(gate.state.open).toBe(true);
    gate.finish(true);

    await expect(result).resolves.toBe(true);
    expect(op).toHaveBeenCalledTimes(2);
  });

  it('2 回目の reauth-required と、ほかの失敗はそのまま投げる', async () => {
    mountHost();
    const expired = apiError('reauth-required');
    const twice = vi.fn().mockRejectedValue(expired);
    await expect(withReauth(twice)).rejects.toBe(expired);
    expect(twice).toHaveBeenCalledTimes(2);

    const forbidden = apiError('forbidden');
    const once = vi.fn().mockRejectedValue(forbidden);
    await expect(withReauth(once)).rejects.toBe(forbidden);
    expect(once).toHaveBeenCalledOnce();
  });

  it('待っている間に画面を離れたら、dialog を閉じて実行しない', async () => {
    getStatus.mockResolvedValue(status(false));
    mountHost();
    const op = vi.fn();
    const result = withReauth(op);
    await flushPromises();
    wrapper.unmount();

    await expect(result).resolves.toBe(false);
    expect(gate.state.open).toBe(false);
    expect(op).not.toHaveBeenCalled();
  });

  it.each([true, false])(
    '状態を問うている間に画面を離れたら、dialog を開かず実行もしない（印あり: %s）',
    async (fresh) => {
      let answer!: (value: unknown) => void;
      getStatus.mockReturnValue(new Promise((resolve) => (answer = resolve)));
      mountHost();
      const op = vi.fn();
      const result = withReauth(op);
      wrapper.unmount();
      answer(status(fresh));

      await expect(result).resolves.toBe(false);
      expect(gate.state.open).toBe(false);
      expect(op).not.toHaveBeenCalled();
    },
  );

  it('連携で確かめて戻ったら、知らせるだけで印は残さない', async () => {
    returnFromOAuth({ kind: 'delete-tenant', tenantId: 'alpha-id', via: 'github' });
    mountHost();
    await flushPromises();

    expect(onReturned).toHaveBeenCalledOnce();
    expect(window.sessionStorage.getItem(REAUTH_RESUME_NOTICE)).toBeNull();
  });

  it.each([
    { kind: 'delete-tenant', tenantId: 'beta-id' },
    { kind: 'grant-tenant-admin', tenantId: 'alpha-id' },
    { kind: 'set-password' },
  ])('別のテナント・別の種類の印 %o は捨てる', async (marker) => {
    returnFromOAuth(marker);
    mountHost();
    await flushPromises();

    expect(onReturned).not.toHaveBeenCalled();
    expect(gate.state.open).toBe(false);
    expect(window.sessionStorage.getItem(REAUTH_RESUME_NOTICE)).toBeNull();
  });

  it('連携で確かめられずに戻ったら、URL から落として本人確認を開き直す', async () => {
    getStatus.mockResolvedValue(status(false));
    returnFromOAuth(
      { kind: 'delete-tenant', tenantId: 'alpha-id', via: 'github' },
      '?oauth_error=1',
    );
    mountHost();
    await flushPromises();

    expect(window.location.search).toBe('');
    expect(window.history.state).toEqual({ vike: 'routed' });
    expect(gate.state.notice).toContain('GitHub で確かめられませんでした。');
    expect(onReturned).not.toHaveBeenCalled();

    gate.finish(true);
    await flushPromises();
    expect(onReturned).toHaveBeenCalledOnce();
  });
});
