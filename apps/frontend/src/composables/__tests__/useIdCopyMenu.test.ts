import { toast } from '@koyori-app/ui-vue';
import { createPinia, setActivePinia } from 'pinia';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { useAuthStore } from '@/stores/auth';
import { copyIdWithToast, idCopyMenu, openIdCopyMenu } from '../useIdCopyMenu';

vi.mock('@koyori-app/ui-vue', async (orig) => ({
  ...(await orig<typeof import('@koyori-app/ui-vue')>()),
  toast: { success: vi.fn(), error: vi.fn(), info: vi.fn(), dismiss: vi.fn() },
}));

const target = { kind: 'user', id: 'user-uuid', name: 'yupix' } as const;

function signIn(developer_mode?: boolean) {
  setActivePinia(createPinia());
  useAuthStore().setUser({
    id: 'me',
    email: 'me@example.com',
    username: 'me',
    email_verified: true,
    is_admin: false,
    is_suspended: false,
    totp_enabled: false,
    ...(developer_mode === undefined ? {} : { developer_mode }),
  });
}

const contextmenu = () =>
  new MouseEvent('contextmenu', { cancelable: true, clientX: 12, clientY: 34 });

afterEach(() => {
  idCopyMenu.value = null;
  vi.unstubAllGlobals();
  vi.clearAllMocks();
});

describe('openIdCopyMenu', () => {
  it('開発者モードが無効なら標準のメニューを残す', () => {
    for (const mode of [false, undefined]) {
      signIn(mode);
      const event = contextmenu();
      openIdCopyMenu(event, target);
      expect(event.defaultPrevented).toBe(false);
      expect(idCopyMenu.value).toBeNull();
    }
  });

  it('利用者が未取得なら何もしない', () => {
    setActivePinia(createPinia());
    const event = contextmenu();
    openIdCopyMenu(event, target);
    expect(event.defaultPrevented).toBe(false);
    expect(idCopyMenu.value).toBeNull();
  });

  it('pinia が無ければ何もしない', () => {
    setActivePinia(undefined);
    const event = contextmenu();
    openIdCopyMenu(event, target);
    expect(event.defaultPrevented).toBe(false);
    expect(idCopyMenu.value).toBeNull();
  });

  it('有効なら標準のメニューを止め、対象と位置を持つ', () => {
    signIn(true);
    const event = contextmenu();
    openIdCopyMenu(event, target);
    expect(event.defaultPrevented).toBe(true);
    expect(idCopyMenu.value).toEqual({ ...target, x: 12, y: 34, container: null });
  });

  it('開いた dialog の中で開いたら、その dialog をメニューの置き場にする', () => {
    signIn(true);
    const dialog = document.createElement('dialog');
    dialog.setAttribute('open', '');
    const avatar = dialog.appendChild(document.createElement('span'));
    document.body.append(dialog);
    const event = contextmenu();
    Object.defineProperty(event, 'target', { value: avatar });

    openIdCopyMenu(event, target);

    expect(idCopyMenu.value?.container).toBe(dialog);
    dialog.remove();
  });

  it('内側の対象が先に取ったイベントは無視する', () => {
    signIn(true);
    const event = contextmenu();
    event.preventDefault();
    openIdCopyMenu(event, target);
    expect(idCopyMenu.value).toBeNull();
  });
});

describe('copyIdWithToast', () => {
  beforeEach(() => vi.clearAllMocks());

  it('成功したら知らせる', async () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    vi.stubGlobal('navigator', { clipboard: { writeText } });
    await copyIdWithToast('abc');
    expect(writeText).toHaveBeenCalledWith('abc');
    expect(toast.success).toHaveBeenCalledWith('コピーしました');
  });

  it('クリップボードが無い・失敗したらエラーを出す', async () => {
    vi.stubGlobal('navigator', {});
    await copyIdWithToast('abc');
    vi.stubGlobal('navigator', {
      clipboard: { writeText: vi.fn().mockRejectedValue(new Error()) },
    });
    await copyIdWithToast('abc');
    expect(toast.error).toHaveBeenCalledTimes(2);
    expect(toast.error).toHaveBeenCalledWith('コピーできませんでした');
    expect(toast.success).not.toHaveBeenCalled();
  });
});
