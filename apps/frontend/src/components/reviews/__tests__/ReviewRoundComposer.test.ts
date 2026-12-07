import { describe, it, expect, afterEach, vi } from 'vitest';
import { mount, flushPromises, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient } from '@tanstack/vue-query';
import ReviewRoundComposer from '../ReviewRoundComposer.vue';

const TENANT_ID = '11111111-1111-1111-1111-111111111111';
const PROJECT_ID = '00000000-0000-4000-8000-000000000010';
/** API は 40 桁か 64 桁の小文字 16 進しか受け付けない（`COMMIT_SHA_REGEX`）。 */
const HEAD_SHA = '60cdd7795f94fa4e4148ce996c2efb4c363e3f5e';

function stubFetch(status = 201) {
  const posted: unknown[] = [];
  const fetchMock = vi.fn(async (req: Request) => {
    if (req.method === 'POST' && req.url.includes('/reviews')) {
      posted.push(await req.clone().json());
      return new Response(JSON.stringify({ id: 'r-2', round: 2 }), {
        status,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    return new Response(JSON.stringify({ message: 'not-found' }), { status: 404 });
  });
  vi.stubGlobal('fetch', fetchMock);
  return posted;
}

function mountComposer() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return mount(ReviewRoundComposer, {
    props: {
      tenantId: TENANT_ID,
      projectId: PROJECT_ID,
      prNumber: 618,
      nextRound: 2,
    },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
}

function bodyButton(label: string) {
  return [...document.body.querySelectorAll('button')].find((b) =>
    b.textContent?.trim().startsWith(label),
  );
}

enableAutoUnmount(afterEach);

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('ReviewRoundComposer', () => {
  it('head SHA の説明文は入力欄の下に出し、必須の印は `*` にする', () => {
    stubFetch();
    const wrapper = mountComposer();
    const input = wrapper.get('#composer-head').element;
    const description = wrapper.get('#composer-head-description').element;
    expect(description.textContent).toContain('40 桁か 64 桁の commit SHA');
    expect(
      input.compareDocumentPosition(description) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
    expect(wrapper.get('label[for="composer-head"]').find('[aria-hidden="true"]').text()).toBe('*');
    expect(wrapper.get('label[for="draft-title"]').find('[aria-hidden="true"]').text()).toBe('*');
  });

  it('head SHA が未入力なら確定できない', async () => {
    stubFetch();
    mountComposer();
    await flushPromises();

    expect(bodyButton('確定')?.disabled).toBe(true);
  });

  // 短縮 SHA で確定すると、そのラウンドは鮮度の照合（厳密一致）が永久に合わなくなる。
  // サーバーの 400 は「どの項目が何桁必要か」を伝えられないので、送る前に止める
  it('短縮 SHA では確定できず、理由を出す', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue('60cdd77');
    await flushPromises();

    expect(wrapper.get('#composer-head-error').text()).toContain('40 桁か 64 桁');
    expect(bodyButton('確定')?.disabled).toBe(true);

    // 40 桁を入れれば通る
    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    await flushPromises();

    expect(wrapper.get('#composer-head-error').text()).toBe('');
    expect(bodyButton('確定')?.disabled).toBe(false);

    bodyButton('確定')!.click();
    await flushPromises();
    expect(posted).toHaveLength(1);
  });

  // SHA-256 の repo（Forgejo・GitLab）の commit は 64 桁。その前後の桁数は弾く
  it('64 桁の SHA で確定でき、39・41・63・65 桁では確定できない', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    const sha256 = HEAD_SHA.repeat(2).slice(0, 64);
    for (const len of [39, 41, 63, 65]) {
      await wrapper.find('#composer-head').setValue(HEAD_SHA.repeat(2).slice(0, len));
      await flushPromises();
      expect(wrapper.get('#composer-head-error').text(), `${len} 桁`).toContain('40 桁か 64 桁');
      expect(bodyButton('確定')?.disabled, `${len} 桁`).toBe(true);
    }

    await wrapper.find('#composer-head').setValue(sha256);
    await flushPromises();
    expect(wrapper.get('#composer-head-error').text()).toBe('');
    expect(bodyButton('確定')?.disabled).toBe(false);

    bodyButton('確定')!.click();
    await flushPromises();
    expect(posted).toHaveLength(1);
    expect((posted[0] as { head_sha: string }).head_sha).toBe(sha256);
  });
  it('下書きに積んでから確定すると 1 リクエストで一括作成する', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    await wrapper.find('#composer-summary').setValue('総評');

    // 1 件目
    await wrapper.find('#draft-title').setValue('認可漏れ');
    await wrapper.find('#draft-body').setValue('本文 1');
    await wrapper.find('#draft-file').setValue('src/App.vue');
    await wrapper.find('#draft-line').setValue('42');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    // 2 件目（位置情報なし）
    await wrapper.find('#draft-title').setValue('命名');
    await wrapper.find('#draft-body').setValue('本文 2');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    // 積んだだけではサーバーに何も作られない
    expect(posted).toHaveLength(0);
    expect(wrapper.get('[data-testid="staged-list"]').text()).toContain('認可漏れ');
    expect(wrapper.text()).toContain('下書きの指摘 2 件');

    bodyButton('確定')!.click();
    await flushPromises();

    expect(posted).toHaveLength(1);
    expect(posted[0]).toEqual({
      pr_number: 618,
      head_sha: HEAD_SHA,
      summary: '総評',
      findings: [
        {
          severity: 'medium',
          title: '認可漏れ',
          body: '本文 1',
          file: 'src/App.vue',
          line: 42,
        },
        { severity: 'medium', title: '命名', body: '本文 2', file: null, line: null },
      ],
    });
    expect(wrapper.emitted('created')).toHaveLength(1);
  });

  it('指摘 0 件でも確定できる（総評だけのラウンド）', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    await wrapper.find('#composer-summary').setValue('具体的な不具合は見つからなかった');
    expect(wrapper.text()).toContain('指摘 0 件でも確定できます');

    bodyButton('確定')!.click();
    await flushPromises();

    expect(posted).toHaveLength(1);
    expect((posted[0] as { findings: unknown[] }).findings).toEqual([]);
  });

  it('タイトルと本文が空の指摘は下書きに積まない', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#draft-title').setValue('タイトルだけ');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    expect(wrapper.text()).toContain('タイトルと本文を入力してください。');
    expect(wrapper.find('[data-testid="staged-list"]').exists()).toBe(false);
  });

  it('行番号が数値でなければ積まない', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#draft-title').setValue('t');
    await wrapper.find('#draft-body').setValue('b');
    await wrapper.find('#draft-line').setValue('42行目');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    expect(wrapper.text()).toContain('行番号は数値で入力してください。');
    expect(wrapper.find('[data-testid="staged-list"]').exists()).toBe(false);
  });

  it('下書きから 1 件外せる', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#draft-title').setValue('外す指摘');
    await wrapper.find('#draft-body').setValue('本文');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    document.body
      .querySelector<HTMLButtonElement>('button[aria-label="下書きから「外す指摘」を外す"]')!
      .click();
    await flushPromises();

    expect(wrapper.find('[data-testid="staged-list"]').exists()).toBe(false);
  });

  it('確定に失敗したら理由を表示し、created を出さない', async () => {
    stubFetch(403);
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    bodyButton('確定')!.click();
    await flushPromises();

    expect(wrapper.text()).toContain('レビューを起票する権限がありません。');
    expect(wrapper.emitted('created')).toBeUndefined();
  });

  // 入力欄に書いただけで「下書きに追加」を押さずに確定すると、その指摘は黙って捨てられる
  it('入力欄に未追加の内容があると確定できず、理由を出す', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    await wrapper.find('#draft-title').setValue('認可漏れ');
    await wrapper.find('#draft-body').setValue('本文');
    await flushPromises();

    expect(bodyButton('確定')?.disabled).toBe(true);
    expect(wrapper.text()).toContain('下書きに追加');
    expect(wrapper.get('[role="alert"]').text()).toContain('まだ下書きに追加されていません');

    // 下書きに追加すれば確定できる
    bodyButton('下書きに追加')!.click();
    await flushPromises();
    expect(bodyButton('確定')?.disabled).toBe(false);
    bodyButton('確定')!.click();
    await flushPromises();
    expect(posted).toHaveLength(1);
  });

  it('入力欄が空なら指摘 0 件でも確定できる（承認として使える）', async () => {
    const posted = stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-head').setValue(HEAD_SHA);
    await flushPromises();
    expect(bodyButton('確定')?.disabled).toBe(false);
    bodyButton('確定')!.click();
    await flushPromises();
    expect(posted).toHaveLength(1);
  });

  it('下書きがあるときのキャンセルは確認し、やめると下書きが残る', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#draft-title').setValue('認可漏れ');
    await wrapper.find('#draft-body').setValue('本文');
    bodyButton('下書きに追加')!.click();
    await flushPromises();

    bodyButton('キャンセル')!.click();
    await flushPromises();
    expect(wrapper.emitted('cancel')).toBeUndefined();
    expect(document.body.querySelector('dialog[open]')?.textContent).toContain(
      '下書きを破棄しますか？',
    );

    // 確認でやめると、下書きは残る
    const dismiss = [
      ...document.body.querySelectorAll<HTMLButtonElement>('dialog[open] button'),
    ].find((b) => b.textContent?.includes('キャンセル'));
    dismiss!.click();
    await flushPromises();
    expect(wrapper.emitted('cancel')).toBeUndefined();
    expect(wrapper.get('[data-testid="staged-list"]').text()).toContain('認可漏れ');

    // 破棄すると閉じる
    bodyButton('キャンセル')!.click();
    await flushPromises();
    bodyButton('破棄する')!.click();
    await flushPromises();
    expect(wrapper.emitted('cancel')).toHaveLength(1);
  });

  it('総評だけ書いた場合のキャンセルも確認する', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    await wrapper.find('#composer-summary').setValue('総評だけ');
    bodyButton('キャンセル')!.click();
    await flushPromises();
    expect(wrapper.emitted('cancel')).toBeUndefined();
    expect(document.body.querySelector('dialog[open]')?.textContent).toContain(
      '下書きを破棄しますか？',
    );
  });

  it('下書きが無いときのキャンセルは確認なしで閉じる', async () => {
    stubFetch();
    const wrapper = mountComposer();
    await flushPromises();

    bodyButton('キャンセル')!.click();
    await flushPromises();
    expect(wrapper.emitted('cancel')).toHaveLength(1);
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });
});
