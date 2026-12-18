/**
 * 開発者モードの ID のコピー（ユーザー・プロジェクトの右クリック）。メニューは IdCopyMenu.vue が
 * 画面に 1 つだけ出す。UserAvatar のように多くの画面に散らばる部品から開くので、モジュールの状態に持つ
 */
import { contextMenuPosition, toast } from '@koyori-app/ui-vue';
import { getActivePinia } from 'pinia';
import { shallowRef } from 'vue';

import { useAuthStore } from '@/stores/auth';

export interface IdCopyTarget {
  kind: 'user' | 'project';
  id: string;
  name: string;
}

export const idCopyMenu = shallowRef<
  (IdCopyTarget & { x: number; y: number; container: Element | null }) | null
>(null);

/** 開発者モードが無効・利用者が未取得なら何もせず、ブラウザの標準のメニューを残す */
export function openIdCopyMenu(event: MouseEvent, target: IdCopyTarget): void {
  if (event.defaultPrevented) return;
  if (!getActivePinia() || useAuthStore().user?.developer_mode !== true) return;
  event.preventDefault();
  // モーダルの Dialog / Drawer を開いている間は外側が inert なので、メニューは開いた dialog の中に出す
  const container = event.target instanceof Element ? event.target.closest('dialog[open]') : null;
  idCopyMenu.value = { ...target, ...contextMenuPosition(event), container };
}

export async function copyIdWithToast(text: string): Promise<void> {
  try {
    if (!navigator.clipboard) throw new Error('clipboard is unavailable');
    await navigator.clipboard.writeText(text);
    toast.success('コピーしました');
  } catch {
    toast.error('コピーできませんでした');
  }
}
