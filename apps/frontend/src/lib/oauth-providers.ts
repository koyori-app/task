/**
 * OAuth プロバイダーの表示名と、認可フローの開始。
 *
 * サインイン画面のボタンと、設定画面の認証方法セクションが同じ入口を通る。
 * 片方だけ直すと同じプロバイダーが画面ごとに違う名前で出たり、戻り先の指定が
 * 食い違ったりするため、ラベルとパラメータの組み立てをここに集める。
 */
import {
  PhDiscordLogo,
  PhGitFork,
  PhGithubLogo,
  PhGitlabLogoSimple,
  PhGoogleLogo,
  PhKey,
  PhShieldCheck,
} from '@phosphor-icons/vue';
import type { Component } from 'vue';

const PROVIDER_LABELS: Record<string, string> = {
  github: 'GitHub',
  gitlab: 'GitLab',
  gitlab_selfhosted: 'GitLab (セルフホスト)',
  forgejo: 'Forgejo',
  google: 'Google',
  oidc: 'OIDC',
  // サインインには使わず、PR をレビュワー本人の名義で Approve するための連携
  github_app: 'GitHub（PR 承認用）',
  // サインインには使わず、アカウントを紐づけるだけの連携
  discord: 'Discord',
};

export function providerLabel(provider: string): string {
  return Object.hasOwn(PROVIDER_LABELS, provider) ? PROVIDER_LABELS[provider] : provider;
}

/** `/oauth/providers` の 1 件の名前。self-hosted の instance は運用者が設定した表示名で出す。 */
export function providerItemLabel(item: {
  provider: string;
  display_name?: string | null;
}): string {
  return item.display_name ?? providerLabel(item.provider);
}

const PROVIDER_ICONS: Record<string, Component> = {
  github: PhGithubLogo,
  gitlab: PhGitlabLogoSimple,
  gitlab_selfhosted: PhGitlabLogoSimple,
  forgejo: PhGitFork,
  google: PhGoogleLogo,
  oidc: PhShieldCheck,
  discord: PhDiscordLogo,
};

export function providerIcon(provider: string): Component {
  return Object.hasOwn(PROVIDER_ICONS, provider) ? PROVIDER_ICONS[provider] : PhKey;
}

/**
 * 知っているプロバイダーか。
 *
 * `providerLabel` は知らない値をそのまま返すので、画面の外から来た文字列を通知文へ
 * 混ぜる前にこれで濾す。今の入力は `lib/one-time-notice.ts` の印（sessionStorage）に
 * 保存された値で、濾さないと書き換えられた印がそのまま正規の通知の文面になる。
 * `/v1/auth/oauth/providers` の応答は画面を開いた直後にはまだ無いので、判定には使えない。
 */
export function isKnownProvider(value: string): boolean {
  return Object.hasOwn(PROVIDER_LABELS, value);
}

/** 連携一覧の識別子を開始用 slug に変換する。 */
export function connectionProviderSlug(connectionProvider: string): string {
  return connectionProvider.startsWith('oidc:') ? 'oidc' : connectionProvider;
}

/**
 * 連携一覧が返す識別子の表示名。
 *
 * backend は連携を `OAuthSettings::db_provider_key` のキーで保存していて、汎用 OIDC だけ
 * `oidc:{issuer}` になる。開始用 slug（`oidc`）と形が違うので、そのまま `providerLabel` に
 * 渡すと issuer 付きの生の値が画面に出る。
 */
export function connectionProviderLabel(connectionProvider: string): string {
  return providerLabel(connectionProviderSlug(connectionProvider));
}

export type OAuthStartOptions = {
  /** 承認後の戻り先（フロントの相対パス）。 */
  redirectAfter: string;
  /** プロバイダーがエラーを返したときの戻り先。backend がここへ `?oauth_error=` を付けて返す。 */
  errorRedirectAfter: string;
  /** プロバイダーの一覧が `instance_url` を返す入口だけ渡す。 */
  instanceUrl?: string;
  /** 既に結んだ連携で本人確認する（連携は足さない）。 */
  reauth?: boolean;
};

function oauthStartUrl(provider: string, options: OAuthStartOptions): string {
  const apiBase = import.meta.env.VITE_API_BASE ?? '/api';
  const params = new URLSearchParams();
  params.set('redirect_after', options.redirectAfter);
  params.set('error_redirect_after', options.errorRedirectAfter);
  if (options.instanceUrl) params.set('instance_url', options.instanceUrl);
  if (options.reauth) params.set('reauth', 'true');
  return `${apiBase}/v1/auth/oauth/${provider}?${params.toString()}`;
}

/** openapi-fetch クライアントは 302 をパースできないため、必ずフルページ遷移させる。 */
export function startOAuth(provider: string, options: OAuthStartOptions): void {
  window.location.assign(oauthStartUrl(provider, options));
}
