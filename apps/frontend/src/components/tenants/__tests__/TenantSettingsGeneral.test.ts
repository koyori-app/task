import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';
import { flushPromises, shallowMount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { defineComponent } from 'vue';

import type { components } from '@/generated/api';
import DeleteTenantDialog from '../DeleteTenantDialog.vue';
import TenantIconPicker from '../TenantIconPicker.vue';
import TenantSettingsGeneral from '../TenantSettingsGeneral.vue';

const { update, loadTenants, putPublic } = vi.hoisted(() => ({
  update: vi.fn(),
  loadTenants: vi.fn(),
  putPublic: vi.fn(),
}));

vi.mock('@/lib/api-vue-query', () => ({
  apiClient: { useMutation: () => ({ mutateAsync: update }) },
  fetchClient: { PUT: putPublic },
}));
vi.mock('@/stores/tenant', () => ({ useTenantStore: () => ({ loadTenants }) }));
vi.mock('vike/client/router', () => ({ navigate: vi.fn() }));

const tenant = {
  id: 'alpha',
  display_id: 'alpha',
  owner_id: 'owner',
  name: 'Alpha',
  description: 'Description',
  icon_url: 'https://example.test/old.png',
  require_2fa: false,
  membership: 'Owner' as const,
};
const uploaded = { ...tenant, icon_url: 'https://example.test/new.png' };
const file = new File(['image'], 'icon.png', { type: 'image/png' });
const Button = defineComponent({
  props: { label: String, disabled: Boolean },
  template: '<button :disabled="disabled">{{ label }}</button>',
});
const Field = defineComponent({
  props: { error: String },
  template: '<div><slot />{{ error }}</div>',
});
const Input = defineComponent({
  props: { onValueChange: Function },
  template: '<input @input="onValueChange?.($event.target.value)" />',
});

const Textarea = defineComponent({
  props: { onValueChange: Function },
  template: '<textarea @input="onValueChange?.($event.target.value)" />',
});

const upload = vi.fn();
const createPreview = vi.fn(() => 'blob:preview');
const revokePreview = vi.fn();
let wrapper: ReturnType<typeof mountGeneral> | undefined;

function mountGeneral(role: Partial<components['schemas']['TenantListItemResponse']> = {}) {
  return shallowMount(TenantSettingsGeneral, {
    props: { tenant: { ...tenant, ...role } },
    global: {
      plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]],
      stubs: { Button, Field, Input, Textarea },
    },
  });
}

function button(label: string) {
  return wrapper!.findAll('button').find((item) => item.text() === label);
}

function picker() {
  return wrapper!.getComponent(TenantIconPicker);
}

async function save() {
  await button('変更を保存')!.trigger('click');
  await flushPromises();
}

describe('TenantSettingsGeneral', () => {
  beforeEach(() => {
    vi.resetAllMocks();
    vi.stubGlobal('fetch', upload);
    vi.spyOn(URL, 'createObjectURL').mockImplementation(createPreview);
    vi.spyOn(URL, 'revokeObjectURL').mockImplementation(revokePreview);
    createPreview.mockReturnValue('blob:preview');
    update.mockResolvedValue(tenant);
    upload.mockResolvedValue(Response.json(uploaded));
    wrapper = mountGeneral();
  });

  afterEach(() => {
    wrapper?.unmount();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  });

  it('keeps a preview through a same-tenant refresh and discards without writing', async () => {
    picker().props('onImageSelect')(file);
    await wrapper!.setProps({ tenant: { ...tenant, name: 'Refetched' } });
    expect(picker().props('imageUrl')).toBe('blob:preview');
    await button('取り消す')!.trigger('click');
    expect(picker().props('imageUrl')).toBe(tenant.icon_url);
    expect(revokePreview).toHaveBeenCalledWith('blob:preview');
    expect(update).not.toHaveBeenCalled();
    expect(upload).not.toHaveBeenCalled();
  });

  it('uploads multipart only on save and releases the preview on success', async () => {
    picker().props('onImageSelect')(file);
    await flushPromises();
    expect(upload).not.toHaveBeenCalled();
    await save();
    const [url, request] = upload.mock.calls[0]!;
    expect(url).toMatch(/\/v1\/tenants\/alpha\/icon$/);
    expect(request.method).toBe('POST');
    expect(request.body.get('file')).toBe(file);
    expect(update).not.toHaveBeenCalled();
    expect(revokePreview).toHaveBeenCalledWith('blob:preview');
    expect(picker().props('imageUrl')).toBe(uploaded.icon_url);
  });

  it('clears an existing image via PUT', async () => {
    picker().props('onImageRemove')();
    update.mockResolvedValue({ ...tenant, icon_url: '' });
    await flushPromises();
    await save();
    expect(update).toHaveBeenCalledWith({
      params: { path: { id: tenant.id } },
      body: { icon_url: '' },
    });
  });

  it('retries only the upload when the name was already saved', async () => {
    await wrapper!.get('input').setValue('New name');
    picker().props('onImageSelect')(file);
    update.mockResolvedValue({ ...tenant, name: 'New name' });
    upload.mockResolvedValueOnce(new Response(null, { status: 500 }));
    await flushPromises();
    await save();
    expect(update).toHaveBeenCalledWith({
      params: { path: { id: tenant.id } },
      body: { name: 'New name' },
    });
    expect(picker().props('imageUrl')).toBe('blob:preview');
    // 画像だけ失敗しても、保存済みの名前は一覧へ反映する
    expect(loadTenants).toHaveBeenCalledTimes(1);
    await save();
    expect(update).toHaveBeenCalledTimes(1);
    expect(upload).toHaveBeenCalledTimes(2);
  });

  it('ignores a late upload response after switching tenants', async () => {
    let finish!: (response: Response) => void;
    upload.mockReturnValueOnce(new Promise<Response>((resolve) => (finish = resolve)));
    picker().props('onImageSelect')(file);
    await flushPromises();
    await save();
    expect(button('変更を保存')!.attributes()).toHaveProperty('disabled');
    await wrapper!.setProps({ tenant: { ...tenant, id: 'beta', icon_url: '' } });
    finish(Response.json(uploaded));
    await flushPromises();
    expect(revokePreview).toHaveBeenCalledWith('blob:preview');
    expect(picker().props('imageUrl')).toBe('');
    expect(loadTenants).not.toHaveBeenCalled();
  });

  it('releases an unsent image when the settings unmount during PUT', async () => {
    let finish!: (response: typeof tenant) => void;
    update.mockReturnValueOnce(new Promise<typeof tenant>((resolve) => (finish = resolve)));
    await wrapper!.get('input').setValue('New name');
    picker().props('onImageSelect')(file);
    await flushPromises();
    await save();
    wrapper!.unmount();
    wrapper = undefined;
    finish({ ...tenant, name: 'New name' });
    await flushPromises();
    expect(revokePreview).toHaveBeenCalledWith('blob:preview');
    expect(upload).not.toHaveBeenCalled();
  });

  it('offers the owner both editing and the dangerous operations', () => {
    expect(picker().props('disabled')).toBe(false);
    expect(wrapper!.text()).toContain('危険な操作');
    expect(wrapper!.findComponent(DeleteTenantDialog).exists()).toBe(true);
  });

  it('lets an Admin edit and save without the dangerous operations', async () => {
    wrapper!.unmount();
    wrapper = mountGeneral({ membership: 'Member', member_role: 'Admin' });
    expect(picker().props('disabled')).toBe(false);
    expect(wrapper.find('[role="status"]').exists()).toBe(false);
    expect(wrapper.text()).not.toContain('危険な操作');
    expect(wrapper.findComponent(DeleteTenantDialog).exists()).toBe(false);

    await wrapper.get('input').setValue('New name');
    await save();
    expect(update).toHaveBeenCalledWith({
      params: { path: { id: tenant.id } },
      body: { name: 'New name' },
    });
  });

  it.each([
    { id: 'name', selector: 'input', max: 255, message: 'テナント名は 255 文字以内で' },
    { id: 'description', selector: 'textarea', max: 10_000, message: '説明は 10,000 文字以内で' },
  ])('accepts $id up to $max characters', async ({ id, selector, max, message }) => {
    await wrapper!.get(selector).setValue('😀'.repeat(max + 1));
    expect(wrapper!.text()).toContain(message);
    expect(button('変更を保存')!.attributes('disabled')).toBeDefined();

    await wrapper!.get(selector).setValue('😀'.repeat(max));
    expect(wrapper!.text()).not.toContain(message);
    await save();
    expect(update).toHaveBeenCalledWith({
      params: { path: { id: tenant.id } },
      body: { [id]: '😀'.repeat(max) },
    });
  });

  it('counts the description as sent, without trimming it', async () => {
    await wrapper!.get('textarea').setValue(`${'a'.repeat(10_000)} `);
    expect(button('変更を保存')!.attributes('disabled')).toBeDefined();
  });

  it('saves other fields while the stored description is over the limit', async () => {
    wrapper!.unmount();
    wrapper = mountGeneral({ description: 'あ'.repeat(10_001) });
    picker().props('onImageRemove')();
    await flushPromises();
    await save();
    expect(update).toHaveBeenCalledWith({
      params: { path: { id: tenant.id } },
      body: { icon_url: '' },
    });
  });

  it('prevents members from changing the image', async () => {
    wrapper!.unmount();
    wrapper = mountGeneral({ membership: 'Member', member_role: 'Member' });
    expect(wrapper.get('[role="status"]').text()).toBe(
      '基本情報を変更できるのは、テナントのオーナーと Admin だけです。',
    );
    expect(wrapper.text()).not.toContain('危険な操作');
    expect(picker().props('disabled')).toBe(true);
    picker().props('onImageSelect')(file);
    await flushPromises();
    expect(createPreview).not.toHaveBeenCalled();
    expect(button('変更を保存')).toBeUndefined();
  });

  describe('インターネットへの公開を許可', () => {
    const PUBLIC_SWITCH = '[role="switch"][aria-label="インターネットへの公開を許可"]';

    it('オーナーだけが切り替えられ、成功すると状態が変わる', async () => {
      putPublic.mockResolvedValue({ data: { allow_public_projects: true } });
      const toggle = wrapper!.get(PUBLIC_SWITCH);
      expect(toggle.attributes('aria-checked')).toBe('false');
      await toggle.trigger('click');
      await flushPromises();
      expect(putPublic).toHaveBeenCalledWith('/v1/tenants/{id}/public-projects', {
        params: { path: { id: 'alpha' } },
        body: { allow_public_projects: true },
      });
      expect(toggle.attributes('aria-checked')).toBe('true');
      expect(loadTenants).toHaveBeenCalled();
    });

    it('保存に失敗したら元の値に戻してエラーを出す', async () => {
      putPublic.mockResolvedValue({ error: { message: 'failed' } });
      const toggle = wrapper!.get(PUBLIC_SWITCH);
      await toggle.trigger('click');
      await flushPromises();
      expect(toggle.attributes('aria-checked')).toBe('false');
      expect(wrapper!.text()).toContain('保存できませんでした。');
      expect(loadTenants).not.toHaveBeenCalled();
    });

    it('オーナー以外には表示しない', () => {
      wrapper!.unmount();
      wrapper = mountGeneral({ membership: 'Member', member_role: 'Admin' });
      expect(wrapper.find(PUBLIC_SWITCH).exists()).toBe(false);
      expect(wrapper.text()).not.toContain('インターネットへの公開を許可');
    });
  });
});
