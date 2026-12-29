<script setup lang="ts">
import { onMounted, ref } from 'vue';

/**
 * 連携の callback が URL のクエリに付けた失敗の理由。
 *
 * 設定ページの直下に置く。連携セクションやカードの中に置くと、権限を失ってページを読み込めない
 * ときや、機能が無効になってカードを隠すときに理由が出ない。
 */
const CALLBACK_ERRORS: Record<string, Record<string, string>> = {
  github_error: {
    no_repositories:
      'インストールにリポジトリが 1 件も含まれていません。GitHub 側でリポジトリを追加してから、もう一度お試しください。',
    installation_rejected:
      'このインストールでは連携できませんでした。GitHub の設定から一度アンインストールしてから、もう一度お試しください。',
    // 消えている相手にアンインストールは促せないので、installation_rejected とは分ける
    installation_gone:
      'このインストールは GitHub 側で削除されています。「別の GitHub アカウント・組織を追加」から、もう一度連携してください。',
    installation_forbidden:
      'このインストールはあなたのアカウントからは操作できません。ご自身がアクセスできるアカウントまたは Organization に、もう一度インストールしてください。',
    installation_authorization_required:
      'GitHub App の設定でユーザー認可が有効になっていないため、連携できませんでした。管理者に設定の確認を依頼してください。',
    github_unavailable: 'GitHub と通信できませんでした。時間をおいて、もう一度お試しください。',
    authorization_denied: 'GitHub での確認を完了できませんでした。もう一度お試しください。',
    no_installations:
      'あなたの GitHub アカウントから使えるインストールがありません。「別の GitHub アカウント・組織を追加」からインストールしてください。',
    integration_already_connected:
      'このプロジェクトはすでに連携しています。別のホストと連携している場合は、先にその連携を解除してください。',
    installation_missing:
      'GitHub からインストールの情報が届きませんでした。「別の GitHub アカウント・組織を追加」から、もう一度インストールしてください。',
    internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
  },
  forgejo_error: {
    authorization_denied: 'Forgejo での確認を完了できませんでした。もう一度お試しください。',
    forgejo_unavailable: 'Forgejo と通信できませんでした。時間をおいて、もう一度お試しください。',
    internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
  },
  gitlab_error: {
    authorization_denied: 'GitLab での確認を完了できませんでした。もう一度お試しください。',
    gitlab_unavailable: 'GitLab と通信できませんでした。時間をおいて、もう一度お試しください。',
    webhook_not_removed:
      'GitLab の Webhook を消せませんでした。別の GitLab のアカウントでログインしていないか、そのプロジェクトで Maintainer 以上かを確かめるか、GitLab のプロジェクトの設定から消してください。',
    forbidden: 'この操作を行う権限がありません。プロジェクトの管理者に確認してください。',
    internal_error: '連携の処理中にエラーが発生しました。時間をおいて、もう一度お試しください。',
  },
};

const messages = ref<string[]>([]);

onMounted(() => {
  const url = new URL(window.location.href);
  const keys = Object.keys(CALLBACK_ERRORS).filter((key) => url.searchParams.has(key));
  if (!keys.length) return;
  messages.value = keys.flatMap((key) => {
    const table = CALLBACK_ERRORS[key]!;
    const reason = url.searchParams.get(key) ?? '';
    // `toString` などの prototype の上の名前を表の理由として拾わない
    return Object.hasOwn(table, reason) ? [table[reason]!] : [];
  });
  // リロードで蘇らないよう、読んだらすぐ URL から落とす
  for (const key of keys) url.searchParams.delete(key);
  window.history.replaceState(window.history.state, '', url);
});
</script>

<template>
  <p v-for="message in messages" :key="message" role="alert" class="text-sm text-destructive">
    {{ message }}
  </p>
</template>
