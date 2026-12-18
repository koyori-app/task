/**
 * 本文のリンクの行き先の判定と、確認を省くドメイン（host）の記憶。DOM に依らない。
 *
 * - 外部 = http(s) で origin がこのサイトと違うもの。サブドメイン・スキーム・ポートの違いもすべて外部
 * - 覚える単位は `URL.host` の完全一致。端末ごと（localStorage）に持つ
 */

export type LinkTarget =
  | { kind: 'internal' | 'other'; url: string } // other = mailto: / tel:
  | { kind: 'external'; url: string; host: string }
  | null; // 開かない

// 本文はサーバーが中身を見ずに保存するので、開ける scheme はここで絞る
const OPENABLE_PROTOCOLS = new Set(['http:', 'https:', 'mailto:', 'tel:']);

export function classifyLink(href: string, base: string): LinkTarget {
  if (href.trim() === '') return null;
  let url: URL;
  try {
    url = new URL(href, base);
  } catch {
    return null;
  }
  if (!OPENABLE_PROTOCOLS.has(url.protocol)) return null;
  if (url.protocol === 'mailto:' || url.protocol === 'tel:')
    return { kind: 'other', url: url.href };
  if (url.origin === new URL(base).origin) return { kind: 'internal', url: url.href };
  return { kind: 'external', url: url.href, host: url.host };
}

const STORAGE_KEY = 'external-link-trusted-hosts';

/** 確認を省く host。保存が無い・壊れている・読めないときは空 */
export function trustedHosts(): string[] {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? '[]');
    return Array.isArray(parsed)
      ? parsed.filter((host): host is string => typeof host === 'string')
      : [];
  } catch {
    return [];
  }
}

function writeHosts(hosts: string[]): void {
  try {
    if (hosts.length > 0) localStorage.setItem(STORAGE_KEY, JSON.stringify(hosts));
    else localStorage.removeItem(STORAGE_KEY);
  } catch {
    // 書けない（容量・プライベートモード）ときは覚えないだけで、リンクは開ける
  }
}

export function isTrustedHost(host: string): boolean {
  return trustedHosts().includes(host);
}

export function trustHost(host: string): void {
  const hosts = trustedHosts();
  if (!hosts.includes(host)) writeHosts([...hosts, host]);
}

export function clearTrustedHosts(): void {
  writeHosts([]);
}
