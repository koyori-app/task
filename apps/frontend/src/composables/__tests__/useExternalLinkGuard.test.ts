import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { cancelPending, confirmPending, openLink, pendingExternal } from '../useExternalLinkGuard';

const FILE = '/v1/drive/files/0b6f3d4e-1c2a-4f5b-8d9e-0a1b2c3d4e5f/content';
let open: ReturnType<typeof vi.spyOn>;

beforeEach(() => {
  localStorage.clear();
  pendingExternal.value = null;
  open = vi.spyOn(window, 'open').mockReturnValue(null);
});
afterEach(() => vi.restoreAllMocks());

describe('openLink', () => {
  it('このサイトの中のリンクは確認せずに新しいタブで開く', () => {
    expect(openLink('/acme/projects')).toBe(true);
    expect(open).toHaveBeenCalledWith(
      new URL('/acme/projects', location.href).href,
      '_blank',
      'noopener,noreferrer',
    );
    expect(pendingExternal.value).toBeNull();
  });

  it('Drive のファイルは /api を付けたパスで開く', () => {
    openLink(FILE);
    expect(open).toHaveBeenCalledWith(
      new URL(`/api${FILE}`, location.href).href,
      '_blank',
      'noopener,noreferrer',
    );
  });

  it('外部のサイトは開かずに確認を待つ', () => {
    expect(openLink('https://evil.example/x')).toBe(true);
    expect(open).not.toHaveBeenCalled();
    expect(pendingExternal.value).toEqual({ url: 'https://evil.example/x', host: 'evil.example' });
  });

  it('覚えずに開いたら次も確認し、覚えて開いたら次から確認しない', () => {
    openLink('https://evil.example/x');
    confirmPending(false);
    expect(open).toHaveBeenCalledWith('https://evil.example/x', '_blank', 'noopener,noreferrer');
    expect(pendingExternal.value).toBeNull();
    openLink('https://evil.example/y');
    expect(open).toHaveBeenCalledTimes(1);

    confirmPending(true);
    expect(open).toHaveBeenCalledTimes(2);
    openLink('https://evil.example/z');
    expect(open).toHaveBeenLastCalledWith(
      'https://evil.example/z',
      '_blank',
      'noopener,noreferrer',
    );
    expect(pendingExternal.value).toBeNull();
  });

  it('取り消すと開かない', () => {
    openLink('https://evil.example/x');
    cancelPending();
    expect(pendingExternal.value).toBeNull();
    expect(open).not.toHaveBeenCalled();
  });

  it('javascript: は何もせず false', () => {
    expect(openLink('javascript:alert(1)')).toBe(false);
    expect(open).not.toHaveBeenCalled();
    expect(pendingExternal.value).toBeNull();
  });
});
