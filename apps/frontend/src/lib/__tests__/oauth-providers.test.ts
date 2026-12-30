import { PhGitFork, PhKey } from '@phosphor-icons/vue';
import { describe, expect, it } from 'vitest';

import {
  connectionProviderLabel,
  connectionProviderSlug,
  isKnownProvider,
  providerIcon,
  providerItemLabel,
  providerLabel,
} from '@/lib/oauth-providers';

describe('oauth-providers', () => {
  it('知っているプロバイダーは表示名を返す', () => {
    expect(providerLabel('gitlab_selfhosted')).toBe('GitLab (セルフホスト)');
    expect(isKnownProvider('gitlab_selfhosted')).toBe(true);
    expect(providerLabel('forgejo')).toBe('Forgejo');
    expect(isKnownProvider('forgejo')).toBe(true);
  });

  it('入口の名前は、表示名があればそれを、無ければ固定の名前を使う', () => {
    expect(providerItemLabel({ provider: 'forgejo', display_name: 'Koyori Forgejo' })).toBe(
      'Koyori Forgejo',
    );
    expect(providerItemLabel({ provider: 'github', display_name: null })).toBe('GitHub');
  });

  it('アイコンは種別で決め、知らないプロバイダーには既定のものを使う', () => {
    expect(providerIcon('forgejo')).toBe(PhGitFork);
    expect(providerIcon('unknown_provider')).toBe(PhKey);
    expect(providerIcon('constructor')).toBe(PhKey);
  });

  it('知らないプロバイダーはそのままの文字列を返す', () => {
    expect(providerLabel('unknown_provider')).toBe('unknown_provider');
    expect(isKnownProvider('unknown_provider')).toBe(false);
  });

  it('Object.prototype のキーを prototype 側の値として拾わない', () => {
    for (const key of ['constructor', 'toString', 'hasOwnProperty', '__proto__']) {
      expect(providerLabel(key)).toBe(key);
      expect(isKnownProvider(key)).toBe(false);
    }
  });

  it('OIDC の連携識別子は開始用 slug と表示名に変換する', () => {
    expect(connectionProviderSlug('oidc:https://idp.example.com')).toBe('oidc');
    expect(connectionProviderLabel('oidc:https://idp.example.com')).toBe('OIDC');
  });

  it('OIDC 以外の連携識別子は変えない', () => {
    expect(connectionProviderSlug('github')).toBe('github');
    expect(connectionProviderSlug('oidcish:https://idp.example.com')).toBe(
      'oidcish:https://idp.example.com',
    );
  });
});
