import { useQueryClient, type QueryClient } from '@tanstack/vue-query';
import { shallowReactive, toValue, watch, type MaybeRefOrGetter } from 'vue';

type OperationState = { status: 'pending' } | { status: 'failed'; error: unknown };

// QueryClient ごとに分け、テストと SSR の要求の間で混ざらないようにする
const tables = new WeakMap<QueryClient, Map<string, OperationState>>();

/**
 * 書き込みの処理中と失敗を、宛先のキーごとに 1 か所で持つ。どのインスタンスからも同じ値が読めるので、
 * 送信した画面が閉じたり作り直されたりしても、同じ宛先を見ている画面に結果が出る。
 */
export function useOperationStates() {
  const queryClient = useQueryClient();
  let table = tables.get(queryClient);
  if (!table) {
    table = shallowReactive(new Map<string, OperationState>());
    tables.set(queryClient, table);
  }
  const states = table;

  return {
    /** 宛先の今の状態。何もしていないか、成功した後は undefined */
    state(key: string): OperationState | undefined {
      return states.get(key);
    },
    /**
     * 宛先が処理中なら何もしない。成否は返さない（送信した側だけが結果を扱う道を作らない）ので、
     * 結果は `state` で読む。
     */
    async run(key: string, work: () => Promise<void>): Promise<void> {
      if (states.get(key)?.status === 'pending') return;
      const pending: OperationState = { status: 'pending' };
      states.set(key, pending);
      try {
        await work();
        if (states.get(key) === pending) states.delete(key);
      } catch (error) {
        // discard で捨てた後の結果と、その後に始まった別の送信には触らない
        if (states.get(key) === pending) states.set(key, { status: 'failed', error });
      }
    },
    /** キーが keyPrefix で始まる宛先の失敗を、表に入った順で返す */
    failures(keyPrefix: string): { key: string; error: unknown }[] {
      const found: { key: string; error: unknown }[] = [];
      for (const [key, state] of states) {
        if (state.status === 'failed' && key.startsWith(keyPrefix)) {
          found.push({ key, error: state.error });
        }
      }
      return found;
    },
    /** キーが keyPrefix で始まる宛先の失敗を消す。処理中は消さない */
    dismiss(keyPrefix: string): void {
      for (const [key, { status }] of [...states]) {
        if (status === 'failed' && key.startsWith(keyPrefix)) states.delete(key);
      }
    },
    /**
     * キーが keyPrefix で始まる宛先の処理中と失敗を全部捨てる（テナントの切り替えとログアウト用）。
     * 応答待ちだったものが後から失敗しても載せない。
     */
    discard(keyPrefix: string): void {
      for (const key of [...states.keys()]) {
        if (key.startsWith(keyPrefix)) states.delete(key);
      }
    },
  };
}

/**
 * 選んでいるテナントが替わったら（未選択になったときも）、前のテナントの処理中と失敗を捨てる。
 * キーはテナントの UUID で始まる。
 */
export function useDiscardOperationsOnTenantSwitch(
  tenantId: MaybeRefOrGetter<string | null>,
): void {
  const operations = useOperationStates();
  watch(
    () => toValue(tenantId),
    (_, left) => {
      if (left !== null) operations.discard(`${left}/`);
    },
  );
}
