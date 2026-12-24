import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, type VueWrapper } from '@vue/test-utils';
import { nextTick } from 'vue';

import PdfPreview from '../PdfPreview.vue';

/** viewer の iframe の window の代わり。postMessage の呼ばれ方だけ見る */
function fakeWindow() {
  return { postMessage: vi.fn() } as unknown as Window & { postMessage: ReturnType<typeof vi.fn> };
}

let wrapper: VueWrapper | null = null;

function mountPreview(win: Window | null) {
  const data = new ArrayBuffer(8);
  // 文書に付けぬ（付けると happy-dom が iframe の src を読みに行く）
  wrapper = mount(PdfPreview, { props: { data, name: 'spec.pdf' } });
  const iframe = wrapper.get('iframe').element as HTMLIFrameElement;
  Object.defineProperty(iframe, 'contentWindow', { value: win, configurable: true });
  return { wrapper, iframe, data };
}

/** window に message を届ける。source は送り手の window */
function deliver(source: unknown, data: unknown) {
  window.dispatchEvent(new MessageEvent('message', { data, source: source as MessageEventSource }));
}

afterEach(() => {
  wrapper?.unmount();
  wrapper = null;
  vi.useRealTimers();
});

describe('PdfPreview', () => {
  it('viewer を origin が null の sandbox の iframe に置く（allow-same-origin を付けない）', () => {
    const { iframe } = mountPreview(fakeWindow());
    expect(iframe.getAttribute('sandbox')).toBe('allow-scripts');
    expect(iframe.getAttribute('src')).toBe('/pdf-viewer/viewer.html');
    expect(iframe.getAttribute('referrerpolicy')).toBe('no-referrer');
    expect(iframe.getAttribute('title')).toBe('spec.pdf');
  });

  it('viewer が ready を送ったら、PDF のバイト列を transfer で一度だけ渡す', () => {
    const win = fakeWindow();
    const { data } = mountPreview(win);
    deliver(win, { type: 'ready' });
    deliver(win, { type: 'ready' });
    expect(win.postMessage).toHaveBeenCalledOnce();
    expect(win.postMessage).toHaveBeenCalledWith({ type: 'open', data, name: 'spec.pdf' }, '*', [
      data,
    ]);
  });

  it('この iframe の window 以外から来た message は受けぬ', () => {
    const win = fakeWindow();
    mountPreview(win);
    deliver(fakeWindow(), { type: 'ready' });
    deliver(null, { type: 'ready' });
    deliver(window, { type: 'ready' });
    expect(win.postMessage).not.toHaveBeenCalled();
    deliver(fakeWindow(), { type: 'state', state: 'error' });
    expect(wrapper!.get('[data-pdf-state]').attributes('data-pdf-state')).toBe('loading');
  });

  it('形の違う message は読み捨てる', () => {
    const win = fakeWindow();
    mountPreview(win);
    for (const body of [
      null,
      'ready',
      42,
      [],
      {},
      { type: 'unknown' },
      { type: 'state', state: 'x' },
    ]) {
      deliver(win, body);
    }
    expect(win.postMessage).not.toHaveBeenCalled();
    expect(wrapper!.get('[data-pdf-state]').attributes('data-pdf-state')).toBe('loading');
  });

  it('描いた頁数と取り損ねの数を表に出し、数でない値は 0 にする', async () => {
    const win = fakeWindow();
    mountPreview(win);
    deliver(win, {
      type: 'state',
      state: 'rendering',
      pages: 3,
      rendered: 1,
      truncatedAt: null,
      assets: { requested: 4, failed: -1, cmaps: 2, fonts: 'x', wasm: 1 },
    });
    await nextTick();
    const root = wrapper!.get('[data-pdf-state]');
    expect(root.attributes('data-pdf-state')).toBe('ready');
    expect(root.attributes('data-pdf-pages')).toBe('3');
    expect(root.attributes('data-pdf-rendered')).toBe('1');
    expect(JSON.parse(root.attributes('data-pdf-assets')!)).toEqual({
      requested: 4,
      failed: 0,
      cmaps: 2,
      fonts: 0,
      wasm: 1,
      failedUrls: [],
    });
  });

  it('100 頁を超えた時の文言を出す', async () => {
    const win = fakeWindow();
    mountPreview(win);
    deliver(win, { type: 'state', state: 'done', pages: 130, rendered: 100, truncatedAt: 100 });
    await nextTick();
    expect(wrapper!.text()).toContain(
      '先頭の 100 ページまで表示しています。全体はダウンロードで見られます。',
    );
  });

  it('viewer が失敗を知らせたら、断りを出す', async () => {
    const win = fakeWindow();
    mountPreview(win);
    deliver(win, { type: 'state', state: 'error' });
    await nextTick();
    expect(wrapper!.get('[role="alert"]').text()).toBe('PDF を表示できませんでした');
    expect(wrapper!.get('iframe').classes()).toContain('hidden');
  });

  it('viewer が時間内に現れなければ、断りを出す', async () => {
    vi.useFakeTimers();
    mountPreview(fakeWindow());
    vi.advanceTimersByTime(30_001);
    await nextTick();
    expect(wrapper!.get('[data-pdf-state]').attributes('data-pdf-state')).toBe('error');
  });

  it('外す時に message の受けを外す', () => {
    const win = fakeWindow();
    mountPreview(win);
    wrapper!.unmount();
    wrapper = null;
    deliver(win, { type: 'ready' });
    expect(win.postMessage).not.toHaveBeenCalled();
  });
});
