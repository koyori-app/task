import { defineStore } from 'pinia';
import { computed, ref } from 'vue';
import type { components } from '@/generated/api';
import { apiClient } from '@/lib/api';

export type Tenant = components['schemas']['TenantListItemResponse'];
export type CreateTenantInput = components['schemas']['CreateTenantRequest'];
export const useTenantStore = defineStore(
  'tenant',
  () => {
    const tenants = ref<Tenant[]>([]);
    const selectedTenantId = ref<string | null>(null);
    const isLoading = ref(false);
    const error = ref<string | null>(null);
    let latestRouteTenant: string | undefined;
    let listGeneration = 0;

    const selectedTenant = computed(
      () => tenants.value.find((tenant) => tenant.id === selectedTenantId.value) ?? null,
    );

    function selectTenant(tenant: Tenant) {
      selectedTenantId.value = tenant.id;
    }

    /** 削除したテナントを一覧から外す。取得中の古い一覧で復活しないよう、その応答は捨てさせる。 */
    function removeTenant(id: string) {
      listGeneration++;
      tenants.value = tenants.value.filter((tenant) => tenant.id !== id);
      if (selectedTenantId.value === id) selectedTenantId.value = tenants.value[0]?.id ?? null;
    }

    async function loadTenants(routeTenant?: string) {
      // 一覧取得は共有し、応答時の選択だけ最新の URL に合わせる。
      latestRouteTenant = routeTenant;
      if (isLoading.value) return;

      const generation = listGeneration;
      isLoading.value = true;
      error.value = null;
      try {
        const response = await apiClient.GET('/v1/tenants');
        if (generation !== listGeneration) return;
        if (response.error) throw response.error;
        tenants.value = Array.isArray(response.data) ? response.data : [];

        const nextTenant = latestRouteTenant
          ? tenants.value.find(
              (tenant) =>
                tenant.display_id === latestRouteTenant || tenant.id === latestRouteTenant,
            )
          : (tenants.value.find((tenant) => tenant.id === selectedTenantId.value) ??
            tenants.value[0]);
        selectedTenantId.value = nextTenant?.id ?? null;
      } catch (e) {
        if (generation !== listGeneration) return;
        console.error('loadTenants failed:', e);
        tenants.value = [];
        selectedTenantId.value = null;
        error.value = 'テナント一覧を取得できませんでした';
      } finally {
        isLoading.value = false;
        // 捨てた応答の代わりに、最新の URL で取り直す
        if (generation !== listGeneration) await loadTenants(latestRouteTenant);
      }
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
      createTenant,
    };
  },
  { persist: { pick: ['selectedTenantId'] } },
);
