/**
 * 本文のリンクを新しいタブで開く入口。外部のサイトは、覚えた host でなければ確認を待つ。
 * 確認のダイアログは ExternalLinkGuard.vue が出す。ProseMirror のプラグインからも呼ぶので
 * Pinia ではなくモジュールの状態に持つ
 */
import { shallowRef } from 'vue';

import { classifyLink, isTrustedHost, trustHost } from '@/lib/external-link';
import { driveContentProxyPath } from '@/lib/rehype-kfm-drive-url';

export const pendingExternal = shallowRef<{ url: string; host: string } | null>(null);

const openInNewTab = (url: string) => window.open(url, '_blank', 'noopener,noreferrer');

/** 開けない href（javascript: など）なら何もせず false */
export function openLink(href: string): boolean {
  const target = classifyLink(driveContentProxyPath(href) ?? href, location.href);
  if (!target) return false;
  if (target.kind === 'external' && !isTrustedHost(target.host)) {
    pendingExternal.value = { url: target.url, host: target.host };
  } else {
    openInNewTab(target.url);
  }
  return true;
}

/** ダイアログの「開く」のクリックの中で呼ぶ（ポップアップブロックに当たらない） */
export function confirmPending(remember: boolean): void {
  const pending = pendingExternal.value;
  if (!pending) return;
  if (remember) trustHost(pending.host);
  pendingExternal.value = null;
  openInNewTab(pending.url);
}

export function cancelPending(): void {
  pendingExternal.value = null;
}
