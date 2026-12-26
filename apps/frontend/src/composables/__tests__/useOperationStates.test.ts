import { describe, expect, it, vi } from 'vitest';
import { mount } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { nextTick, ref } from 'vue';

import { useDiscardOperationsOnTenantSwitch, useOperationStates } from '../useOperationStates';

function use(queryClient = new QueryClient()) {
  let states!: ReturnType<typeof useOperationStates>;
  mount(
    {
      setup() {
        states = useOperationStates();
        return () => null;
      },
    },
    { global: { plugins: [[VueQueryPlugin, { queryClient }]] } },
  );
  return states;
}
const never = () => new Promise<void>(() => {});

describe('useOperationStates', () => {
  it('処理中の宛先へは送らず、別の宛先へは送る', () => {
    const states = use();
    const work = vi.fn(never);
    void states.run('a/', work);
    void states.run('a/', work);
    expect(work).toHaveBeenCalledTimes(1);
    void states.run('b/', work);
    expect(work).toHaveBeenCalledTimes(2);
  });

  it('失敗は次の送信まで残り、成功で消える', async () => {
    const states = use();
    const error = new Error('失敗');
    await states.run('a/', () => Promise.reject(error));
    expect(states.state('a/')).toEqual({ status: 'failed', error });

    let finish!: () => void;
    const running = states.run('a/', () => new Promise<void>((resolve) => (finish = resolve)));
    expect(states.state('a/')).toEqual({ status: 'pending' });
    finish();
    await running;
    expect(states.state('a/')).toBeUndefined();
  });

  it('failures は前方が一致する失敗だけを入った順で返し、処理中と別の宛先を含めない', async () => {
    const states = use();
    const first = new Error('1 つ目');
    const second = new Error('2 つ目');
    await states.run('task-1/save/title/2/', () => Promise.reject(first));
    await states.run('task-1/save/priority/1/', () => Promise.reject(second));
    await states.run('task-10/save/title/3/', () => Promise.reject(new Error('別の宛先')));
    void states.run('task-1/save/labels/4/', never);

    expect(states.failures('task-1/save/')).toEqual([
      { key: 'task-1/save/title/2/', error: first },
      { key: 'task-1/save/priority/1/', error: second },
    ]);
    expect(states.failures('task-2/')).toEqual([]);
  });

  it('dismiss は前方が一致する失敗だけを消し、処理中は消さない', async () => {
    const states = use();
    const fail = () => Promise.reject(new Error('失敗'));
    await states.run('task-1/role/', fail);
    await states.run('task-10/role/', fail);
    void states.run('task-1/unlink/', never);

    states.dismiss('task-1/');
    expect(states.state('task-1/role/')).toBeUndefined();
    expect(states.state('task-10/role/')?.status).toBe('failed');
    expect(states.state('task-1/unlink/')?.status).toBe('pending');
  });

  it('discard は前方が一致する処理中と失敗を捨て、後から届いた結果も載せない', async () => {
    const states = use();
    const fail = () => Promise.reject(new Error('失敗'));
    await states.run('tenant-1/a/', fail);
    await states.run('tenant-2/a/', fail);
    let reject!: (error: Error) => void;
    const hold = () => new Promise<void>((_, r) => (reject = r));
    const left = states.run('tenant-1/b/', hold);
    const rejectLeft = reject;
    const restarted = states.run('tenant-1/c/', hold);
    const rejectRestarted = reject;

    states.discard('tenant-1/');
    expect(states.state('tenant-1/a/')).toBeUndefined();
    expect(states.state('tenant-1/b/')).toBeUndefined();
    expect(states.state('tenant-2/a/')?.status).toBe('failed');

    // 捨てた後に送り直したものは、捨てた方の結果で上書きしない
    void states.run('tenant-1/c/', never);
    rejectLeft(new Error('遅れた失敗'));
    rejectRestarted(new Error('遅れた失敗'));
    await Promise.all([left, restarted]);
    expect(states.state('tenant-1/b/')).toBeUndefined();
    expect(states.state('tenant-1/c/')?.status).toBe('pending');
  });

  it('同じ QueryClient の利用者は同じ状態を読み、別の QueryClient は読まない', () => {
    const queryClient = new QueryClient();
    void use(queryClient).run('a/', never);
    expect(use(queryClient).state('a/')?.status).toBe('pending');
    expect(use().state('a/')).toBeUndefined();
  });

  it('テナントを切り替えると前のテナントの分だけを捨て、後から届いた失敗も載せない', async () => {
    const tenant = ref<string | null>(null);
    let states!: ReturnType<typeof useOperationStates>;
    mount(
      {
        setup() {
          states = useOperationStates();
          useDiscardOperationsOnTenantSwitch(tenant);
          return () => null;
        },
      },
      { global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] } },
    );
    const fail = () => Promise.reject(new Error('失敗'));
    await states.run('a/failed/', fail);
    await states.run('b/failed/', fail);
    let reject!: (error: Error) => void;
    const running = states.run('a/pending/', () => new Promise<void>((_, r) => (reject = r)));

    // 選択が決まっただけでは消さない
    tenant.value = 'a';
    await nextTick();
    expect(states.state('a/failed/')?.status).toBe('failed');

    tenant.value = 'b';
    await nextTick();
    reject(new Error('遅れた失敗'));
    await running;
    expect(states.state('a/failed/')).toBeUndefined();
    expect(states.state('a/pending/')).toBeUndefined();
    expect(states.state('b/failed/')?.status).toBe('failed');

    // 未選択になったときも、前のテナントの分を捨てる
    tenant.value = null;
    await nextTick();
    expect(states.state('b/failed/')).toBeUndefined();
  });
});
