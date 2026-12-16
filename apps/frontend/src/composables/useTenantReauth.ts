import { onBeforeUnmount, onMounted } from 'vue';
import { ReauthStatusError, requireRecentAuth, useReauthGate } from '@/composables/useReauthGate';
import { providerLabel } from '@/lib/oauth-providers';
import { consumeNotice, REAUTH_RESUME_NOTICE } from '@/lib/one-time-notice';
import { parseReauthMarker, type ReauthResume } from '@/lib/reauth';

export type TenantReauthResume = Extract<ReauthResume, { tenantId: string }>;

/** `ReauthStatusError` のときに出す文言。操作は送っていない。 */
export const REAUTH_STATUS_FAILURE =
  '本人確認の状態を確かめられませんでした。時間をおいて再度お試しください。';

function isReauthRequired(e: unknown): boolean {
  return (e as { error?: { message?: string } } | null)?.error?.message === 'reauth-required';
}

/**
 * 直近の本人確認が要るテナントの操作を、確かめてから実行する。画面には `ReauthDialog` を 1 つ置く。
 *
 * 連携で確かめると全画面で移るので、戻った画面では `onReturned` を呼ぶだけで、操作は実行しない。
 * 移る前に置いた印は、途中でやめたタブに残る。自動で続けると、後でその画面を開いただけで
 * Admin の付与や削除が走る。
 */
export function useTenantReauth(
  resume: TenantReauthResume,
  returnPath: string,
  onReturned: () => void,
) {
  const { state, finish } = useReauthGate();
  let asking = false;
  let left = false;

  async function ask(notice?: string): Promise<boolean> {
    asking = true;
    try {
      const ok = await requireRecentAuth(resume, { notice, isCancelled: () => left });
      return ok && !left;
    } finally {
      asking = false;
    }
  }

  /** 実行できたら true。本人確認を取り消すか、画面を離れたら、送らずに false。 */
  async function withReauth(op: () => Promise<unknown>): Promise<boolean> {
    if (!(await ask())) return false;
    try {
      await op();
    } catch (e) {
      // 問うた後に期限が切れた。もう一度だけ確かめて送り直す
      if (!isReauthRequired(e)) throw e;
      if (!(await ask())) return false;
      await op();
    }
    return true;
  }

  async function reopenAfterFailure(via: string | null) {
    const label = via ? providerLabel(via) : '連携';
    try {
      const ok = await ask(
        `${label} で確かめられませんでした。連携しているアカウントで確かめるか、ほかの方法を選んでください。`,
      );
      if (ok) onReturned();
    } catch (e) {
      // 操作を待たせていないので何も出さない。次に操作したときに、同じ失敗を知らせる
      if (!(e instanceof ReauthStatusError)) throw e;
    }
  }

  onMounted(() => {
    const failed = new URLSearchParams(window.location.search).has('oauth_error');
    // 再読み込みで同じ知らせが出ないよう落とす。state は vike のルーターのものを引き継ぐ
    if (failed) window.history.replaceState(window.history.state, '', returnPath);
    const marker = parseReauthMarker(consumeNotice(REAUTH_RESUME_NOTICE));
    if (
      !marker ||
      marker.resume.kind !== resume.kind ||
      marker.resume.tenantId !== resume.tenantId
    ) {
      return;
    }
    if (failed) void reopenAfterFailure(marker.via);
    else onReturned();
  });

  // 問いの状態は画面をまたいで 1 つなので、閉じないと、離れた先の画面で dialog が開いたままになる
  onBeforeUnmount(() => {
    left = true;
    if (asking && state.open) finish(false);
  });

  return { withReauth };
}
