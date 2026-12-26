import { afterEach, expect, it, vi } from 'vitest';
import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { ref } from 'vue';

import { holdSessionRedirect } from '@/lib/api-vue-query';

const { resolved } = vi.hoisted(() => ({
  resolved: {
    tenantId: null as unknown as import('vue').Ref<string | null>,
    tenantNotFound: null as unknown as import('vue').Ref<boolean>,
  },
}));
vi.mock('vike-vue/usePageContext', () => ({
  usePageContext: () => ({
    routeParams: { tenant: 'koyori', projectKey: 'TASK', fileId: 'file-1' },
  }),
}));
vi.mock('vike-vue/useData', () => ({ useData: () => undefined }));
vi.mock('@/composables/useResolvedTenantId', async () => {
  const { ref } = await import('vue');
  resolved.tenantId = ref<string | null>('tenant-id');
  resolved.tenantNotFound = ref(false);
  return {
    useResolvedTenantId: () => ({
      tenantId: resolved.tenantId,
      isTenantNotFound: resolved.tenantNotFound,
      isResolving: ref(false),
      isError: ref(false),
    }),
  };
});
vi.mock('@/composables/useResolvedProjectId', async () => {
  const { computed, ref } = await import('vue');
  return {
    // 本物と同じく、テナントが解決できないと一覧を引かず、プロジェクトも解決できない
    useResolvedProjectId: () => ({
      projectId: computed(() => (resolved.tenantId.value ? 'project-id' : null)),
      isProjectNotFound: ref(false),
      isResolving: ref(false),
      isError: ref(false),
    }),
  };
});
vi.mock('@/components/documents/DocumentDetail.vue', async () => {
  const { defineComponent, h } = await import('vue');
  return {
    default: defineComponent({
      name: 'DocumentDetail',
      props: ['tenantId', 'projectId'],
      setup: (props) => () => h('div', `detail ${props.tenantId} ${props.projectId}`),
    }),
  };
});

import Page from '../+Page.vue';

enableAutoUnmount(afterEach);

// 別のタブで別のアカウントへ替わり、/v1/tenants の取り直しで今のテナントが見つからなくなった
it('未保存を残して元のアカウントを待つ間は、テナントが見つからなくなっても編集中の画面を外さない', async () => {
  const held = ref(true);
  const release = holdSessionRedirect(() => held.value);
  const wrapper = mount(Page);
  expect(wrapper.text()).toBe('detail tenant-id project-id');

  resolved.tenantId.value = null;
  resolved.tenantNotFound.value = true;
  await flushPromises();
  expect(wrapper.text()).toBe('detail tenant-id project-id');

  // 送り直せなくなった（止める理由が無くなった）ら、見つからないと出す
  held.value = false;
  await flushPromises();
  expect(wrapper.text()).toBe('プロジェクトが見つかりません');
  release();
});
