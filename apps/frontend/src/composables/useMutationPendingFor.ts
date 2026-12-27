import { useIsMutating } from '@tanstack/vue-query';
import { computed } from 'vue';

/**
 * 今の宛先へ送った変更が進行中か。useMutation の isPending は宛先を見ないので、
 * 同じインスタンスのまま別のタスクへ移ると、移る前の変更の進行中が移った先に出る。
 *
 * @param mutationKey apiClient.useMutation が付けるキー（メソッドとパス）
 * @param target 今の宛先のパスパラメーター。渡した項目がすべて一致する変更だけを数える
 */
export function useMutationPendingFor(
  mutationKey: readonly [method: string, path: string],
  target: () => Record<string, string | null | undefined>,
) {
  const count = useIsMutating(() => {
    const current = Object.entries(target());
    return {
      mutationKey,
      predicate: ({ state }) => {
        const sent = state.variables as { params: { path: Record<string, string> } };
        return current.every(([name, value]) => sent.params.path[name] === value);
      },
    };
  });
  return computed(() => count.value > 0);
}
