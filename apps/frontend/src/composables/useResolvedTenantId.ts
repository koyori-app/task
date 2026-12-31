import { computed, type MaybeRefOrGetter, toValue } from 'vue';

import { useTenantsQuery } from '@/lib/api-vue-query';
import type { TenantUuid } from '@/lib/api-ids';
import type { components } from '@/generated/api';

type TenantResponse = components['schemas']['TenantListItemResponse'];

/** Route param (display_id) を GET /v1/tenants で UUID に解決する。 */
export function useResolvedTenantId(tenantDisplayId: MaybeRefOrGetter<string>) {
  const displayId = computed(() => String(toValue(tenantDisplayId) ?? ''));

  // store と同じ定義（キー・取得・staleTime）で、取得を 1 本に共有する
  const tenantsQuery = useTenantsQuery({ enabled: computed(() => !!displayId.value) });

  const resolvedTenant = computed<TenantResponse | null>(() => {
    const data: unknown = tenantsQuery.data.value;
    // 一覧でない応答では解決しない（store の tenants と同じ扱い）。find が無く描画ごと落ちるのを防ぐ
    if (!Array.isArray(data) || !displayId.value) return null;
    return (data as TenantResponse[]).find((t) => t.display_id === displayId.value) ?? null;
  });

  const tenantId = computed<TenantUuid | null>(() => {
    const id = resolvedTenant.value?.id;
    return id ? (id as TenantUuid) : null;
  });

  const isTenantNotFound = computed(
    () =>
      !!displayId.value &&
      tenantsQuery.isSuccess.value &&
      !tenantsQuery.isFetching.value &&
      tenantId.value === null,
  );

  const isResolving = computed(() => tenantsQuery.isLoading.value);

  const isError = computed(() => tenantsQuery.isError.value);
  const error = computed(() => tenantsQuery.error.value);

  return {
    tenantDisplayId: displayId,
    tenantId,
    /** 解決したテナントそのもの。設定画面は id 以外（名前・説明・アイコン）も要る。 */
    resolvedTenant,
    isTenantNotFound,
    isResolving,
    isError,
    error,
    tenantsQuery,
  };
}
