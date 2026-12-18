import { PhGitFork, PhGithubLogo, PhGitlabLogo } from '@phosphor-icons/vue';
import type { Component } from 'vue';

import { httpUrl } from '@/lib/task-activity';

type ForgeHostKind = 'github' | 'gitlab' | 'forgejo';
type ForgeHost = { kind: ForgeHostKind; label: string; icon: Component; baseUrl: string };

/** リンクを組む材料。PR の一覧の行（`ReviewedPullRequest`）がそのまま当てはまる。 */
export type ForgeTarget = {
  /** PR 行のホスト（`github` など） */
  host: string | null;
  /** ホスト上の PR の URL。webhook を受けるまでは無い */
  html_url: string | null;
  /** `owner/name` */
  repository: string | null;
  /** 連携先のホストの URL（Forgejo は `https://example.org/git` のようにパスを持てる） */
  host_url?: string | null;
};

const HOSTS: Record<ForgeHostKind, ForgeHost> = {
  github: { kind: 'github', label: 'GitHub', icon: PhGithubLogo, baseUrl: 'https://github.com' },
  gitlab: { kind: 'gitlab', label: 'GitLab', icon: PhGitlabLogo, baseUrl: 'https://gitlab.com' },
  // セルフホストだけなので既定の基底は無い（`host_url` か PR の URL から決める）
  forgejo: { kind: 'forgejo', label: 'Forgejo', icon: PhGitFork, baseUrl: '' },
};

/** ホストの表示（名前とロゴ）。知らない値と null は null。 */
export function forgeHost(host: string | null | undefined): ForgeHost | null {
  return host && Object.hasOwn(HOSTS, host) ? HOSTS[host as ForgeHostKind] : null;
}

/** リポジトリのページの URL（`{base}/{owner}/{name}`）。組めなければ null。 */
function repositoryUrl(target: ForgeTarget): { kind: ForgeHostKind; url: string } | null {
  const host = forgeHost(target.host);
  if (!host || !target.repository || !/^[\w.-]+(\/[\w.-]+)+$/.test(target.repository)) return null;
  const known = target.html_url ? httpUrl(target.html_url) : null;
  if (host.kind === 'forgejo') {
    const base = forgejoBase(target, known);
    return base ? { kind: host.kind, url: `${base}/${target.repository}` } : null;
  }
  // セルフホストのホストは、PR の URL の origin から分かる
  const origin = known && URL.canParse(known) ? new URL(known).origin : host.baseUrl;
  return { kind: host.kind, url: `${origin}/${target.repository}` };
}

/**
 * Forgejo の基底の URL。サブパス配置（`https://example.org/git`）があるので origin に切らない。
 * `host_url` の全体 → PR の URL のうち `/{repository}/` より前 → 無ければ null の順。
 */
function forgejoBase(target: ForgeTarget, known: string | null): string | null {
  const hostUrl = target.host_url ? httpUrl(target.host_url) : null;
  if (hostUrl) return hostUrl.replace(/\/+$/, '');
  const at = known?.indexOf(`/${target.repository}/`) ?? -1;
  return known && at > 0 ? known.slice(0, at) : null;
}

/** ホスト上の PR の URL。`html_url` が http(s) ならそれ、無ければホストとリポジトリから組む。 */
export function pullRequestHref(target: ForgeTarget, prNumber: number): string | null {
  const known = target.html_url ? httpUrl(target.html_url) : null;
  if (known) return known;
  const repo = repositoryUrl(target);
  if (!repo) return null;
  if (repo.kind === 'gitlab') return `${repo.url}/-/merge_requests/${prNumber}`;
  return repo.kind === 'forgejo' ? `${repo.url}/pulls/${prNumber}` : `${repo.url}/pull/${prNumber}`;
}

/**
 * ホスト上のコミットの URL。組めなければ null。
 *
 * 7 桁から 64 桁（SHA-256 の repo の完全な SHA）までの 16 進を受ける。短縮 SHA も
 * ホストが解決するので、リンクには使える。
 */
export function commitHref(target: ForgeTarget, sha: string): string | null {
  const repo = repositoryUrl(target);
  if (!repo || !/^[0-9a-f]{7,64}$/i.test(sha)) return null;
  return repo.kind === 'gitlab' ? `${repo.url}/-/commit/${sha}` : `${repo.url}/commit/${sha}`;
}
