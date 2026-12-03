<script setup lang="ts">
import { useQueryClient } from '@tanstack/vue-query';
import { useForm } from '@tanstack/vue-form';
import { type } from 'arktype';
import { onMounted, ref } from 'vue';
import EmailNotVerified from '@/components/auth/EmailNotVerified.vue';
import OAuthButtons from '@/components/auth/OAuthButtons.vue';
import { Button, Field, Input, PasswordInput } from '@koyori-app/ui-vue';
import HydrationSafeForm from '@/components/HydrationSafeForm.vue';
import { meQueryOptions, useLoginMutation } from '@/lib/api-vue-query';
import { arkMessage } from '@/lib/auth-validation';
import { useRedirectAfter, withRedirectAfter } from '@/composables/useRedirectAfter';
import { useSignedInRedirect } from '@/composables/useSignedInRedirect';
import { requiresTwoFactor, twoFactorPath } from '@/lib/two-factor';
import { consumeNotice, PASSWORD_CHANGED_NOTICE } from '@/lib/one-time-notice';

/**
 * パスワード変更はすべてのセッションと PAT を失効させるので、設定画面がこのタブへ印を
 * 置いてからここへ戻す。なぜサインアウトされたのかを伝える。
 */
const passwordChanged = ref(false);

onMounted(() => {
  passwordChanged.value = consumeNotice(PASSWORD_CHANGED_NOTICE) !== null;
});

const schema = type({
  email: 'string.email',
  password: 'string >= 8',
});

const redirectAfter = useRedirectAfter();
const { redirectIfSignedIn } = useSignedInRedirect();
// ログイン中に共有された /signin?redirect_after=… を開いたら、サインインさせずに戻り先へ進める
onMounted(() => {
  void redirectIfSignedIn(redirectAfter);
});
const queryClient = useQueryClient();
const loginMutation = useLoginMutation();
const submitError = ref<string | null>(null);
const unverifiedEmail = ref<string | null>(null);
const submitAttempted = ref(false);

const form = useForm({
  defaultValues: { email: '', password: '' },
  validators: { onSubmit: schema },
  // canSubmit が false だと 1 回目の送信が握り潰される（form-core の _handleSubmit が
  // submissionAttempts <= 1 のとき早期 return する）。パスワードは onBlur 検証で、
  // 直した値を change で検証しても onBlur 由来のエラーは残るため、フィールド内から
  // Enter を押すと無反応になっていた。送信時は全フィールドが submit 起因で再検証され
  // （onChange / onBlur / onSubmit がまとめて走る）古いエラーも消えるので、
  // canSubmit で入口を塞ぐ必要はない
  canSubmitWhenInvalid: true,
  onSubmit: async ({ value }) => {
    submitError.value = null;
    unverifiedEmail.value = null;
    try {
      const result = await loginMutation.mutateAsync({
        body: {
          email: value.email,
          password: value.password,
        },
      });

      // 2FA が要るなら半認証のセッションのまま 2FA 画面へ進む（戻り先はそこで再検証する）
      if (requiresTwoFactor(result)) {
        window.location.assign(twoFactorPath(redirectAfter));
        return;
      }

      await queryClient.invalidateQueries({ queryKey: meQueryOptions().queryKey });
      // 戻り先（共有された URL・招待の承諾・Desktop 承認）は redirect_after で 1 か所に持つ
      window.location.assign(redirectAfter);
    } catch (e) {
      // 403 はメール未認証以外（CSRF 拒否・凍結など）でも返るため、
      // ステータスだけでなくエラーボディの message で判定する
      const err = e as { response?: { status?: number }; error?: { message?: string } };
      if (err.response?.status === 403 && err.error?.message === 'email-not-verified') {
        unverifiedEmail.value = value.email;
      } else if (err.response?.status === 429) {
        submitError.value = '試行回数が上限に達しました。しばらくしてから再度お試しください。';
      } else {
        submitError.value = 'メールアドレスまたはパスワードが正しくありません。';
      }
    }
  },
});

function handleSubmit() {
  submitAttempted.value = true;
  return form.handleSubmit();
}
</script>

<template>
  <EmailNotVerified
    v-if="unverifiedEmail"
    :email="unverifiedEmail"
    :back-href="withRedirectAfter('/signin', redirectAfter)"
    reset-href="/auth/reset-password"
  />
  <div v-else class="flex flex-col gap-6">
    <div class="koyori-card overflow-hidden [--koyori-card-padding:0px]">
      <HydrationSafeForm v-slot="{ isHydrated }" class="p-6 md:p-8" @submit="handleSubmit">
        <div class="flex flex-col gap-6">
          <div class="flex flex-col items-center gap-2 text-center">
            <h1 class="text-2xl font-bold">おかえりなさい</h1>
            <p class="text-muted-foreground text-sm text-balance">
              メールアドレスを入力してサインインしてください
            </p>
          </div>
          <p v-if="passwordChanged" class="rounded-md border bg-secondary p-3 text-sm">
            パスワードを変更しました。すべてのセッションとパーソナルアクセストークンが失効したため、再度サインインしてください。
          </p>
          <!--
            onBlur だと、一度エラーを出した後に入力を直しても次にフォーカスを外すまで
            エラーが残る（onBlur 由来のエラーが errorMap に残るため）。onChange で
            毎回検証し、表示は isBlurred で抑えて入力途中のエラー表示は避ける
            （isTouched は change でも true になるので使えない）。
            一度もフォーカスを外さずに送信した場合は理由が見えなくなるため、
            送信を試みた後は isBlurred に関係なく表示する
          -->
          <form.Field name="email" :validators="{ onChange: type('string.email') }">
            <template #default="{ field }">
              <Field
                :id="field.name"
                label="メールアドレス"
                :error="
                  field.state.meta.errors.length && (field.state.meta.isBlurred || submitAttempted)
                    ? arkMessage(String(field.state.meta.errors[0]))
                    : ''
                "
              >
                <Input
                  :name="field.name"
                  type="email"
                  placeholder="m@example.com"
                  autocomplete="email"
                  :value="field.state.value"
                  :on-value-change="field.handleChange"
                  :on-blur="field.handleBlur"
                />
              </Field>
            </template>
          </form.Field>
          <form.Field name="password" :validators="{ onBlur: type('string >= 8') }">
            <template #default="{ field }">
              <Field
                :id="field.name"
                label="パスワード"
                :error="
                  field.state.meta.errors.length
                    ? arkMessage(String(field.state.meta.errors[0]))
                    : ''
                "
              >
                <template #aside>
                  <a
                    href="/auth/reset-password"
                    class="text-muted-foreground text-xs underline underline-offset-4"
                  >
                    パスワードをお忘れですか?
                  </a>
                </template>
                <!-- koyori の PasswordInput は onBlur を持たず root が span なので、root の捕捉フェーズで blur を拾う -->
                <PasswordInput
                  :name="field.name"
                  autocomplete="current-password"
                  :value="field.state.value"
                  :on-value-change="field.handleChange"
                  @blur.capture="field.handleBlur"
                />
              </Field>
            </template>
          </form.Field>
          <p v-if="submitError" class="text-destructive text-center text-sm">
            {{ submitError }}
          </p>
          <!--
            canSubmit で無効化すると、入力途中の不正値でボタンだけが押せなくなり
            理由が画面に出ない。送信は submit 起因の検証に任せ、押せる状態を保つ
          -->
          <form.Subscribe>
            <template #default="{ isSubmitting }">
              <Button
                type="submit"
                class="w-full"
                :disabled="isSubmitting || !isHydrated"
                :label="isSubmitting ? 'サインイン中…' : 'サインイン'"
              />
            </template>
          </form.Subscribe>
          <OAuthButtons
            :redirect-after="redirectAfter"
            :error-redirect-after="withRedirectAfter('/signin', redirectAfter)"
          />
          <p class="text-muted-foreground text-center text-sm">
            アカウントをお持ちでない方は
            <a
              :href="withRedirectAfter('/signup', redirectAfter)"
              class="underline underline-offset-4"
              >新規登録</a
            >
          </p>
        </div>
      </HydrationSafeForm>
    </div>
  </div>
</template>
