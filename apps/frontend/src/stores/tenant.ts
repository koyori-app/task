import { defineStore } from 'pinia';
import { computed, ref, watch } from 'vue';
import { useQueryClient } from '@tanstack/vue-query';
import type { components } from '@/generated/api';
import { apiClient } from '@/lib/api';
import { tenantsQueryOptions, useTenantsQuery } from '@/lib/api-vue-query';

export type Tenant = components['schemas']['TenantListItemResponse'];
export type CreateTenantInput = components['schemas']['CreateTenantRequest'];

/**
 * テナント一覧と選択中のテナント。一覧は `useTenantsQuery`（`GET /v1/tenants`）の
 * キャッシュをそのまま読み、`useResolvedTenantId` と同じ 1 本の取得を共有する（TASK-653）。
 * 永続化するのは選択中の ID だけ。
 */
export const useTenantStore = defineStore(
  'tenant',
  () => {
    const queryClient = useQueryClient();
    const enabled = ref(false);
    const query = useTenantsQuery({ enabled });
    const selectedTenantId = ref<string | null>(null);
    /** 一覧の選択を合わせる URL のテナント（`loadTenants` が最後に受けた値） */
    const routeTenant = ref<string | undefined>();
    /** 削除済みのテナント。キャッシュから落ちる前（取得中の古い一覧を含む）でも出さない */
    const removedIds = ref(new Set<string>());

    const tenants = computed<Tenant[]>(() => {
      const list = query.data.value;
      return Array.isArray(list) ? list.filter((tenant) => !removedIds.value.has(tenant.id)) : [];
    });
    /** 一覧を一度も取れていない失敗。取れた後の再取得の失敗では、前の一覧を出し続ける */
    const failed = computed(() => query.isError.value && query.data.value === undefined);
    const isLoading = computed(() => query.isFetching.value);
    const error = computed(() => (failed.value ? 'テナント一覧を取得できませんでした' : null));
    const selectedTenant = computed(
      () => tenants.value.find((tenant) => tenant.id === selectedTenantId.value) ?? null,
    );

    /** 一覧が届いたとき・URL が変わったときに、選択を最新の URL に合わせる */
    function syncSelection() {
      // 使い始める（loadTenants）まで、保存済みの選択には触れない
      if (!enabled.value) return;
      if (failed.value) {
        selectedTenantId.value = null;
        return;
      }
      if (query.data.value === undefined) return;
      const route = routeTenant.value;
      const next = route
        ? tenants.value.find((tenant) => tenant.display_id === route || tenant.id === route)
        : (tenants.value.find((tenant) => tenant.id === selectedTenantId.value) ??
          tenants.value[0]);
      selectedTenantId.value = next?.id ?? null;
    }
    watch([tenants, routeTenant, failed], syncSelection, { flush: 'sync' });

    function selectTenant(tenant: Tenant) {
      selectedTenantId.value = tenant.id;
    }

    /**
     * 削除したテナントを一覧から外す。キャッシュの一覧は呼び出し側（DeleteTenantDialog）が
     * 移動の後に落とす（先に落とすと、表示中の画面が「見つかりません」に替わる）。
     */
    function removeTenant(id: string) {
      removedIds.value = new Set(removedIds.value).add(id);
      if (selectedTenantId.value === id) selectedTenantId.value = tenants.value[0]?.id ?? null;
    }

    /**
     * 一覧を使い始める。取得は QueryClient が共有し、キャッシュが新しければ取り直さない。
     * 選択は応答の時点で最新の URL に合わせる。
     */
    async function loadTenants(route?: string) {
      routeTenant.value = route;
      enabled.value = true;
      try {
        await queryClient.fetchQuery(tenantsQueryOptions());
      } catch (e) {
        // 失敗は query の状態（error）に残る
        console.error('loadTenants failed:', e);
      }
      syncSelection();
    }

    /** 所属が変わったとき（招待の承諾など）に一覧を取り直す */
    function refreshTenants() {
      return queryClient.invalidateQueries({ queryKey: tenantsQueryOptions().queryKey });
    }

    async function createTenant(input: CreateTenantInput) {
      const response = await apiClient.POST('/v1/tenants', { body: input });
      if (response.error || !response.data) {
        if (response.response.status === 409) {
          throw new Error('この表示IDはすでに使用されています');
        }
        throw new Error('テナントを作成できませんでした');
      }

      return response.data;
    }

    return {
      tenants,
      selectedTenantId,
      selectedTenant,
      isLoading,
      error,
      selectTenant,
      removeTenant,
      loadTenants,
      refreshTenants,
      createTenant,
    };
  },
  { persist: { pick: ['selectedTenantId'] } },
);
