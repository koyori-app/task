import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { mount, flushPromises } from '@vue/test-utils';
import ReviewFindingBody from '../ReviewFindingBody.vue';
import { resetRenderedComments } from '@/composables/useRenderedComment';

/*
 * 描画の完了順を入れ替えるため、描画の口（render-description）の応答を手で返す。
 * 同じ本文のままテナントだけが変わり、古いテナントの描画が後から終わっても、
 * 新しいテナントの描画結果を上書きしないことを固定する。
 */
type Pending = { tenant: string; resolve: (html: string) => void; reject: (e: Error) => void };
const pending: Pending[] = [];

async function mountAndSwitchTenant() {
  const wrapper = mount(ReviewFindingBody, {
    props: { body: 'TASK-58', findingId: 'f-1', tenant: 'old' },
  });
  await flushPromises();
  await wrapper.setProps({ tenant: 'new' });
  await flushPromises();
  expect(pending.map((p) => p.tenant)).toEqual(['old', 'new']);
  const [oldRender, newRender] = pending;
  newRender.resolve('<p>new</p>');
  await flushPromises();
  return { wrapper, oldRender };
}

describe('ReviewFindingBody の描画の競り合い', () => {
  beforeEach(() => {
    pending.length = 0;
    resetRenderedComments();
    vi.stubGlobal(
      'fetch',
      (_url: string, init: RequestInit) =>
        new Promise<Response>((resolve, reject) => {
          const { items } = JSON.parse(init.body as string) as { items: { tenant: string }[] };
          pending.push({
            tenant: items[0].tenant,
            resolve: (html) => resolve(Response.json({ items: [{ html }] })),
            reject,
          });
        }),
    );
  });
  afterEach(() => vi.unstubAllGlobals());

  it('古いテナントの描画が後から成功しても、新しいテナントの結果を上書きしない', async () => {
    const { wrapper, oldRender } = await mountAndSwitchTenant();
    oldRender.resolve('<p>old</p>');
    await flushPromises();

    expect(wrapper.find('div[data-review-finding-body]').html()).toContain('new');
  });

  it('古いテナントの描画が後から失敗しても、新しいテナントの結果を消さない', async () => {
    const { wrapper, oldRender } = await mountAndSwitchTenant();
    oldRender.reject(new Error('boom'));
    await flushPromises();

    expect(wrapper.find('div[data-review-finding-body]').html()).toContain('new');
  });

  it('unmount した後に届いた描画は捨てる', async () => {
    const wrapper = mount(ReviewFindingBody, {
      props: { body: 'TASK-58', findingId: 'f-1', tenant: 'old' },
    });
    await flushPromises();
    const vm = wrapper.vm as unknown as { $: { setupState: { html: string | null } } };
    wrapper.unmount();
    pending[0].resolve('<p>late</p>');
    await flushPromises();

    expect(vm.$.setupState.html).toBeNull();
  });
});
