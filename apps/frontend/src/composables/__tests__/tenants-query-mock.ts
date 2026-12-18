import { useQuery } from '@tanstack/vue-query';
import type { MaybeRefOrGetter } from 'vue';

type Get = (
  path: string,
  init?: { signal?: AbortSignal },
) => Promise<{ data?: unknown; error?: unknown }>;

/**
 * `@/lib/api-vue-query` を `fetchClient` だけで差し替える試験向け。本物と同じキーで
 * テナント一覧を取る `useTenantsQuery` / `tenantsQueryOptions` を、渡した GET の上に作る。
 */
export function tenantsQueryMock(GET: Get) {
  const tenantsQueryOptions = () => ({
    queryKey: ['get', '/v1/tenants'],
    queryFn: async ({ signal }: { signal?: AbortSignal }) => {
      const { data, error } = await GET('/v1/tenants', { signal });
      if (error) throw error;
      return data;
    },
  });
  return {
    tenantsQueryOptions,
    useTenantsQuery: (options?: { enabled?: MaybeRefOrGetter<boolean> }) =>
      useQuery({ ...tenantsQueryOptions(), enabled: options?.enabled ?? true }),
  };
}
