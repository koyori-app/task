import { describe, it, expect, beforeEach, afterEach, vi } from 'vitest';
import { mount, flushPromises, DOMWrapper, enableAutoUnmount } from '@vue/test-utils';
import { VueQueryPlugin, QueryClient, onlineManager } from '@tanstack/vue-query';
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';

// 一覧は queryOptions を差し替えて本物の useQuery に流す（WorkflowStatusesEditor.test.ts と同じ形）。
// useQuery の戻りごと差し替えると、コンポーネントが options を props に追従させているかを
// 検証できなくなる
const { listQueryFn, createMutateAsync, updateMutateAsync, deleteMutateAsync } = vi.hoisted(() => ({
  listQueryFn: vi.fn(),
  createMutateAsync: vi.fn(),
  updateMutateAsync: vi.fn(),
  deleteMutateAsync: vi.fn(),
}));

vi.mock('@/lib/api-vue-query', async (importOriginal) => {
  const actual = await importOriginal<typeof import('@/lib/api-vue-query')>();
  return {
    ...actual,
    apiClient: {
      ...actual.apiClient,
      queryOptions: vi.fn((_method: string, path: string, init: unknown) => ({
        queryKey: ['get', path, init],
        queryFn: () => listQueryFn(init),
      })),
      useMutation: vi.fn((method: string) => ({
        mutateAsync:
          method === 'post'
            ? createMutateAsync
            : method === 'patch'
              ? updateMutateAsync
              : deleteMutateAsync,
        isPending: { value: false },
      })),
    },
  };
});

import CustomFieldsSection from '../CustomFieldsSection.vue';
import type { components } from '@/generated/api';

type CustomFieldResponse = components['schemas']['ProjectCustomFieldResponse'];

enableAutoUnmount(afterEach);
afterEach(() => onlineManager.setOnline(true));

const TENANT_UUID = '11111111-1111-1111-1111-111111111111';
const PROJECT_UUID = '00000000-0000-4000-8000-000000000010';

const sampleFields: CustomFieldResponse[] = [
  {
    id: '00000000-0000-4000-8000-000000000101',
    project_id: PROJECT_UUID,
    name: '見積もり',
    field_type: 'number',
    is_required: false,
    position: 0,
    created_at: '2026-01-01T00:00:00Z',
  },
  {
    id: '00000000-0000-4000-8000-000000000102',
    project_id: PROJECT_UUID,
    name: '優先度',
    field_type: 'select',
    options: [{ label: '高', value: '高' }],
    is_required: false,
    position: 1,
    created_at: '2026-01-01T00:00:00Z',
  },
  // backend は label !== value を許可し、タスク表示には label を使う
  // （API 経由で作られたフィールドはこの形になり得る）
  {
    id: '00000000-0000-4000-8000-000000000103',
    project_id: PROJECT_UUID,
    name: '難易度',
    field_type: 'select',
    options: [
      { label: '優先度：高', value: 'high' },
      { label: '低め', value: 'low' },
    ],
    is_required: false,
    position: 2,
    created_at: '2026-01-01T00:00:00Z',
  },
];

function mountSection() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  return mount(CustomFieldsSection, {
    props: { tenantId: TENANT_UUID, projectId: PROJECT_UUID },
    global: { plugins: [[VueQueryPlugin, { queryClient }]] },
    attachTo: document.body,
  });
}

function bodyButton(label: string) {
  const button = [...document.body.querySelectorAll('button')].find(
    (b) => (b.textContent?.trim() ?? b.getAttribute('aria-label')) === label,
  );
  if (!button) throw new Error(`button "${label}" not found`);
  return button;
}

function ariaButton(label: string) {
  const button = document.body.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  if (!button) throw new Error(`button[aria-label="${label}"] not found`);
  return button;
}

function nameInput() {
  const el = document.body.querySelector<HTMLInputElement>('#name');
  if (!el) throw new Error('input #name not found');
  return new DOMWrapper(el);
}

function optionInputs() {
  return [
    ...document.body.querySelectorAll<HTMLInputElement>(
      'dialog[open] input[aria-label^="選択肢 "]',
    ),
  ];
}

async function setOptionLabel(index: number, label: string) {
  await new DOMWrapper(optionInputs()[index]).setValue(label);
}

async function openEditDialog(name: string) {
  mountSection();
  await flushPromises();
  ariaButton(`${name} を編集`).click();
  await flushPromises();
}

async function submitDialog() {
  await dialogForm().trigger('submit');
  await flushPromises();
}

function dialogForm() {
  const el = document.body.querySelector('dialog[open] form');
  if (!el) throw new Error('dialog form not found');
  return new DOMWrapper(el);
}

describe('CustomFieldsSection', () => {
  beforeEach(() => {
    createMutateAsync.mockReset();
    updateMutateAsync.mockReset();
    deleteMutateAsync.mockReset();
    listQueryFn.mockReset();
    listQueryFn.mockResolvedValue({ fields: sampleFields });
    document.body.innerHTML = '';
  });

  it('一覧: フィールド名と型バッジ（日本語ラベル）を表示する', async () => {
    mountSection();
    await flushPromises();

    const list = document.body.querySelector('ul[aria-label="カスタムフィールド一覧"]');
    expect(list).not.toBeNull();
    expect(list!.textContent).toContain('見積もり');
    expect(list!.textContent).toContain('数値');
    expect(list!.textContent).toContain('優先度');
    expect(list!.textContent).toContain('選択');
  });

  it('空状態: フィールドが無いことを表示する', async () => {
    listQueryFn.mockResolvedValue({ fields: [] });
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドはまだありません');
  });

  it('読み込み失敗: エラーを表示する', async () => {
    listQueryFn.mockRejectedValue(new Error('boom'));
    mountSection();
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドを読み込めませんでした');
  });

  it('追加: 名前と型（既定 text）で POST を送りダイアログを閉じる', async () => {
    createMutateAsync.mockResolvedValue({});
    mountSection();
    await flushPromises();

    bodyButton('フィールドを追加').click();
    await flushPromises();

    await nameInput().setValue('担当チーム');
    await dialogForm().trigger('submit');
    await flushPromises();

    expect(createMutateAsync).toHaveBeenCalledWith({
      params: { path: { tenant_id: TENANT_UUID, project_id: PROJECT_UUID } },
      body: { name: '担当チーム', field_type: 'text' },
    });
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });

  it('追加: 型の一覧はダイアログの枠で切れないようトップレイヤーに出す', async () => {
    mountSection();
    await flushPromises();

    bodyButton('フィールドを追加').click();
    await flushPromises();

    const trigger = document.body.querySelector('dialog[open] button[aria-label^="型"]');
    expect(trigger).not.toBeNull();
    expect(trigger!.closest('[data-menu-top-layer]')).not.toBeNull();
  });

  it('追加失敗: エラーを表示しダイアログを開いたままにする', async () => {
    createMutateAsync.mockRejectedValue(new Error('bad request'));
    mountSection();
    await flushPromises();

    bodyButton('フィールドを追加').click();
    await flushPromises();

    await nameInput().setValue('担当チーム');
    await dialogForm().trigger('submit');
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドを追加できませんでした');
    expect(document.body.querySelector('dialog[open]')).not.toBeNull();
  });

  it('名前 100 文字は送信でき、101 文字は送信せずフィールドエラーになる', async () => {
    createMutateAsync.mockResolvedValue({});
    mountSection();
    await flushPromises();

    bodyButton('フィールドを追加').click();
    await flushPromises();

    // 101 文字は送信されない
    await nameInput().setValue('あ'.repeat(101));
    await dialogForm().trigger('submit');
    await flushPromises();
    expect(createMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('名前は 1〜100 文字で入力してください');

    // 100 文字ちょうどは成功する（絵文字 = UTF-16 では 200 単位でも通す）
    await nameInput().setValue('😀'.repeat(100));
    await dialogForm().trigger('submit');
    await flushPromises();
    expect(createMutateAsync).toHaveBeenCalledTimes(1);
    expect(createMutateAsync.mock.calls[0][0].body.name).toBe('😀'.repeat(100));
  });

  it('編集: 名前をプリフィルし、PATCH は name のみ送る（型セレクトは出さない）', async () => {
    updateMutateAsync.mockResolvedValue({});
    mountSection();
    await flushPromises();

    ariaButton('見積もり を編集').click();
    await flushPromises();

    expect((nameInput().element as HTMLInputElement).value).toBe('見積もり');
    expect(document.body.querySelector('#custom-field-type')).toBeNull();

    await nameInput().setValue('ポイント');
    await dialogForm().trigger('submit');
    await flushPromises();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: {
        path: {
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          field_id: sampleFields[0].id,
        },
      },
      body: { name: 'ポイント' },
    });
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });

  it('編集(select): 既存の選択肢を行に出し、足した行を options の末尾に付けて PATCH する', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('優先度');

    // 型セレクトは出ない（編集で型変更不可）
    expect(document.body.querySelector('#custom-field-type')).toBeNull();
    expect(optionInputs().map((input) => input.value)).toEqual(['高']);

    bodyButton('選択肢を追加').click();
    await flushPromises();
    await setOptionLabel(1, '中');
    await submitDialog();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: {
        path: {
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          field_id: sampleFields[1].id,
        },
      },
      body: {
        name: '優先度',
        options: [
          { label: '高', value: '高' },
          { label: '中', value: '中' },
        ],
      },
    });
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });

  it('編集(select): 全部の行を外すと送信せずエラーを表示する', async () => {
    await openEditDialog('優先度');

    ariaButton('選択肢「高」を外す').click();
    await submitDialog();

    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('選択肢を1行に1つ以上入力してください');
  });

  it('編集(select): 表示名を空にすると送信せずエラーを表示する', async () => {
    await openEditDialog('優先度');

    await setOptionLabel(0, '   ');
    await submitDialog();

    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('選択肢の表示名を入力してください');
  });

  it('編集(select): 名前だけ変えたときは options を送らない', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('難易度');

    // 行は表示名を編集し、表示名と違う value は補足として出す
    expect(optionInputs().map((input) => input.value)).toEqual(['優先度：高', '低め']);
    expect(document.body.querySelector('dialog[open] [title="値: high"]')).not.toBeNull();

    await nameInput().setValue('むずかしさ');
    await submitDialog();

    expect(updateMutateAsync).toHaveBeenCalledWith({
      params: {
        path: {
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          field_id: sampleFields[2].id,
        },
      },
      body: { name: 'むずかしさ' },
    });
  });

  it('編集(select): 表示名を書き換えても value は元のまま PATCH する', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('難易度');

    await setOptionLabel(0, '最優先');
    await submitDialog();

    expect(updateMutateAsync.mock.calls[0][0].body.options).toEqual([
      { label: '最優先', value: 'high' },
      { label: '低め', value: 'low' },
    ]);
  });

  it('編集(select): 行を下へ動かすと順だけ変えて PATCH する', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('難易度');

    expect(ariaButton('選択肢「優先度：高」を上へ').disabled).toBe(true);
    expect(ariaButton('選択肢「低め」を下へ').disabled).toBe(true);

    ariaButton('選択肢「優先度：高」を下へ').click();
    await submitDialog();

    expect(updateMutateAsync.mock.calls[0][0].body.options).toEqual([
      { label: '低め', value: 'low' },
      { label: '優先度：高', value: 'high' },
    ]);
  });

  it('編集(select): 動かして元へ戻したら options を送らない', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('難易度');

    ariaButton('選択肢「優先度：高」を下へ').click();
    await flushPromises();
    ariaButton('選択肢「優先度：高」を上へ').click();
    await submitDialog();

    expect(updateMutateAsync.mock.calls[0][0].body).toEqual({ name: '難易度' });
  });

  it('編集(select): 足した行が既存の value と重なれば送信せず、相手の表示名を出す', async () => {
    await openEditDialog('難易度');

    bodyButton('選択肢を追加').click();
    await flushPromises();
    await setOptionLabel(2, 'high');
    await submitDialog();

    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('「優先度：高」と同じ値の選択肢がすでにあります');
  });

  it('編集(select): 行を外して保存するとその value の無い options を送って閉じる', async () => {
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('難易度');

    ariaButton('選択肢「低め」を外す').click();
    await submitDialog();

    expect(updateMutateAsync.mock.calls[0][0].body.options).toEqual([
      { label: '優先度：高', value: 'high' },
    ]);
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });

  it('編集(select): 使用中の選択肢の 409 はサーバーの文言を出し、行を保って一覧を取り直す', async () => {
    const message = '使用中の選択肢は外せません（低め: 2 件）';
    updateMutateAsync.mockRejectedValue(
      new OpenApiVueQueryError({ message }, new Response(null, { status: 409 })),
    );
    await openEditDialog('難易度');
    expect(listQueryFn).toHaveBeenCalledTimes(1);

    ariaButton('選択肢「低め」を外す').click();
    await submitDialog();

    expect(document.body.querySelector('dialog[open] [role="alert"]')?.textContent).toBe(message);
    expect(optionInputs().map((input) => input.value)).toEqual(['優先度：高']);
    expect(listQueryFn).toHaveBeenCalledTimes(2);
  });

  it('編集(select): 409 の後は一覧の取り直しが済むまで編集を開けず、開くと最新の行が出る', async () => {
    updateMutateAsync.mockRejectedValue(
      new OpenApiVueQueryError(
        { message: '使用中の選択肢は外せません（中: 1 件）' },
        new Response(null, { status: 409 }),
      ),
    );
    await openEditDialog('優先度');
    const { promise, resolve } = Promise.withResolvers<unknown>();
    listQueryFn.mockReturnValue(promise);

    await setOptionLabel(0, '最優先');
    await submitDialog();
    bodyButton('キャンセル').click();
    await flushPromises();
    expect(document.body.querySelector('dialog[open]')).toBeNull();
    expect(ariaButton('優先度 を編集').disabled).toBe(true);

    // 別の人が「中」を足していた
    const options = [
      { label: '高', value: '高' },
      { label: '中', value: '中' },
    ];
    resolve({ fields: [{ ...sampleFields[1], options }] });
    await flushPromises();
    ariaButton('優先度 を編集').click();
    await flushPromises();
    expect(optionInputs().map((input) => input.value)).toEqual(['高', '中']);
  });

  it('編集(select): 409 の後の取り直しが通信断で止まっている間も編集を開けない', async () => {
    updateMutateAsync.mockImplementation(async () => {
      onlineManager.setOnline(false);
      throw new OpenApiVueQueryError(
        { message: '使用中の選択肢は外せません（中: 1 件）' },
        new Response(null, { status: 409 }),
      );
    });
    await openEditDialog('優先度');
    const options = [
      { label: '高', value: '高' },
      { label: '中', value: '中' },
    ];
    listQueryFn.mockResolvedValue({ fields: [{ ...sampleFields[1], options }] });

    await setOptionLabel(0, '最優先');
    await submitDialog();
    bodyButton('キャンセル').click();
    await flushPromises();
    expect(listQueryFn).toHaveBeenCalledTimes(1);
    expect(ariaButton('優先度 を編集').disabled).toBe(true);

    onlineManager.setOnline(true);
    await flushPromises();
    expect(listQueryFn).toHaveBeenCalledTimes(2);
    ariaButton('優先度 を編集').click();
    await flushPromises();
    expect(optionInputs().map((input) => input.value)).toEqual(['高', '中']);
  });

  it('編集(select): 表示名の前後の空白だけを除いたときも options を送る', async () => {
    updateMutateAsync.mockResolvedValue({});
    const options = [
      { label: ' M ', value: 'm' },
      { label: ' L ', value: 'l' },
    ];
    listQueryFn.mockResolvedValue({ fields: [{ ...sampleFields[1], options }] });
    await openEditDialog('優先度');

    await setOptionLabel(0, 'M');
    await submitDialog();

    expect(updateMutateAsync.mock.calls[0][0].body.options).toEqual([
      { label: 'M', value: 'm' },
      { label: ' L ', value: 'l' },
    ]);
  });

  it.each([
    [
      '名前の重複の 409',
      new OpenApiVueQueryError({ message: 'conflict' }, new Response(null, { status: 409 })),
    ],
    ['通信の失敗', new Error('boom')],
  ])('編集失敗: %s は固定の文言を出す', async (_name, error) => {
    updateMutateAsync.mockRejectedValue(error);
    await openEditDialog('難易度');

    await nameInput().setValue('優先度');
    await submitDialog();

    expect(document.body.querySelector('dialog[open] [role="alert"]')?.textContent).toBe(
      'カスタムフィールドを更新できませんでした',
    );
  });

  it('追加(select): 201 件は送信せずエラーを表示し、200 件は送信する', async () => {
    const lines = (count: number) => Array.from({ length: count }, (_, i) => `v${i}`).join('\n');
    createMutateAsync.mockResolvedValue({});
    mountSection();
    await flushPromises();
    bodyButton('フィールドを追加').click();
    await flushPromises();
    await nameInput().setValue('担当');
    document.body
      .querySelector<HTMLButtonElement>('dialog[open] button[aria-label^="型"]')!
      .click();
    await flushPromises();
    [...document.body.querySelectorAll<HTMLElement>('dialog[open] [role="option"]')]
      .find((option) => option.textContent?.trim() === '選択')!
      .click();
    await flushPromises();

    const optionsTextarea = document.body.querySelector<HTMLTextAreaElement>('#optionsText');
    await new DOMWrapper(optionsTextarea!).setValue(lines(201));
    await submitDialog();
    expect(createMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('選択肢は200件までです');

    await new DOMWrapper(optionsTextarea!).setValue(lines(200));
    await submitDialog();
    expect(createMutateAsync.mock.calls[0][0].body.options).toHaveLength(200);
  });

  it('編集(select): 行を足して 201 件にすると送信せずエラーを表示し、1 行外して 200 件なら送信する', async () => {
    const options = Array.from({ length: 200 }, (_, i) => ({ label: `v${i}`, value: `v${i}` }));
    listQueryFn.mockResolvedValue({ fields: [{ ...sampleFields[1], options }] });
    updateMutateAsync.mockResolvedValue({});
    await openEditDialog('優先度');

    bodyButton('選択肢を追加').click();
    await flushPromises();
    await setOptionLabel(200, 'v200');
    await submitDialog();
    expect(updateMutateAsync).not.toHaveBeenCalled();
    expect(document.body.textContent).toContain('選択肢は200件までです');

    ariaButton('選択肢「v0」を外す').click();
    await flushPromises();
    await submitDialog();
    expect(updateMutateAsync.mock.calls[0][0].body.options).toHaveLength(200);
  });

  it('削除: 確認ダイアログを経て DELETE を送る', async () => {
    deleteMutateAsync.mockResolvedValue(undefined);
    mountSection();
    await flushPromises();

    ariaButton('優先度 を削除').click();
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドを削除しますか？');
    expect(document.body.textContent).toContain('「優先度」を削除します');

    bodyButton('削除する').click();
    await flushPromises();

    expect(deleteMutateAsync).toHaveBeenCalledWith({
      params: {
        path: {
          tenant_id: TENANT_UUID,
          project_id: PROJECT_UUID,
          field_id: sampleFields[1].id,
        },
      },
    });
    expect(document.body.querySelector('dialog[open]')).toBeNull();
  });

  it('削除失敗: エラーを表示しダイアログを開いたままにする', async () => {
    deleteMutateAsync.mockRejectedValue(new Error('forbidden'));
    mountSection();
    await flushPromises();

    ariaButton('優先度 を削除').click();
    await flushPromises();
    bodyButton('削除する').click();
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドを削除できませんでした');
    expect(document.body.querySelector('dialog[open]')).not.toBeNull();
  });

  /**
   * projectId が変わったら一覧も取り直す。
   *
   * vike-vue はサイドバーからのプロジェクト切り替えでこのコンポーネントを作り直さない
   * ので、setup 時の props でクエリを組むと一覧だけが前のプロジェクトのまま残る。
   */
  it('projectId が変わったら一覧を取り直す', async () => {
    const OTHER_PROJECT_UUID = '00000000-0000-4000-8000-000000000020';
    listQueryFn.mockImplementation((init: unknown) => {
      const projectId = (init as { params: { path: { project_id: string } } }).params.path
        .project_id;
      return Promise.resolve({
        fields: projectId === PROJECT_UUID ? sampleFields : [],
      });
    });

    const wrapper = mountSection();
    await flushPromises();
    expect(document.body.textContent).toContain('見積もり');

    await wrapper.setProps({ projectId: OTHER_PROJECT_UUID });
    await flushPromises();

    expect(document.body.textContent).toContain('カスタムフィールドはまだありません');
    expect(document.body.textContent).not.toContain('見積もり');
  });
});
