import { usePageContext } from 'vike-vue/usePageContext';
import { navigate } from 'vike/client/router';
import { computed, toValue, type ComputedRef, type MaybeRefOrGetter } from 'vue';

import { copyIdWithToast } from '@/composables/useIdCopyMenu';
import { isTenantAdmin } from '@/lib/tenant-permissions';
import { useAuthStore } from '@/stores/auth';
import { useTenantStore, type Tenant } from '@/stores/tenant';

export interface TenantMenuItem {
  value: 'settings' | 'security' | 'audit-logs' | 'members' | 'copy-id' | 'copy-uuid';
  label: string;
}

/**
 * テナントのメニュー（サイドバーの見出しの「…」と、レールのアイコンの右クリック・長押し）。
 * 権限の出し分けをここに集め、どちらの入口でも同じ項目にする。
 */
export function useTenantMenu(tenant: MaybeRefOrGetter<Tenant | null>): {
  items: ComputedRef<TenantMenuItem[]>;
  onSelect: (value: string) => void;
} {
  const pageContext = usePageContext();
  const authStore = useAuthStore();
  const tenantStore = useTenantStore();

  const items = computed<TenantMenuItem[]>(() => {
    const target = toValue(tenant);
    if (!target) return [];
    const result: TenantMenuItem[] = [];
    if (isTenantAdmin(target)) {
      result.push({ value: 'settings', label: 'テナント設定' });
      result.push({ value: 'security', label: 'セキュリティ' });
      result.push({ value: 'audit-logs', label: '監査ログ' });
    }
    // メンバー一覧は project にだけ招かれた Guest には 403 が返るので、導線を出さない
    if (target.membership !== 'Guest') result.push({ value: 'members', label: 'メンバー' });
    result.push({ value: 'copy-id', label: '表示 ID をコピー' });
    if (authStore.user?.developer_mode === true) {
      result.push({ value: 'copy-uuid', label: 'テナント ID をコピー' });
    }
    return result;
  });

  function go(target: Tenant, path: string) {
    const href = `/${target.display_id}${path}`;
    if (target.display_id !== pageContext.routeParams.tenant) {
      tenantStore.selectTenant(target);
    }
    void navigate(href);
  }

  function onSelect(value: string) {
    const target = toValue(tenant);
    if (!target) return;
    if (value === 'settings') go(target, '/settings');
    else if (value === 'security') go(target, '/settings/security');
    else if (value === 'audit-logs') go(target, '/settings/audit-logs');
    else if (value === 'members') go(target, '/settings/members');
    else if (value === 'copy-id') void copyIdWithToast(target.display_id);
    else if (value === 'copy-uuid') void copyIdWithToast(target.id);
  }

  return { items, onSelect };
}
