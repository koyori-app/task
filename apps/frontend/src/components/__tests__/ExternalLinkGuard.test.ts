import { enableAutoUnmount, flushPromises, mount } from '@vue/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { pendingExternal } from '@/composables/useExternalLinkGuard';
import ExternalLinkGuard from '../ExternalLinkGuard.vue';

enableAutoUnmount(afterEach);

let open: ReturnType<typeof vi.spyOn>;
let host: HTMLElement;

beforeEach(() => {
  localStorage.clear();
  pendingExternal.value = null;
  open = vi.spyOn(window, 'open').mockReturnValue(null);
  host = document.createElement('div');
  document.body.append(host);
});
afterEach(() => {
  host.remove();
  vi.restoreAllMocks();
});

function mountGuard() {
  return mount(ExternalLinkGuard, { attachTo: document.body });
}

/** body に描いた本文の a を返す */
function linkIn(html: string, selector = 'a') {
  host.innerHTML = html;
  return host.querySelector<HTMLElement>(selector)!;
}

/** ガードが止めたかを返す。止めなかったリンクも happy-dom に移動させない（location が変わる） */
function click(target: Element, init: MouseEventInit = {}, type = 'click') {
  const event = new MouseEvent(type, {
    bubbles: true,
    cancelable: true,
    composed: true,
    button: 0,
    ...init,
  });
  let prevented = false;
  window.addEventListener(
    type,
    (seen) => {
      prevented = seen.defaultPrevented;
      seen.preventDefault();
    },
    { once: true },
  );
  target.dispatchEvent(event);
  return { defaultPrevented: prevented };
}

const dialog = () => document.body.querySelector('dialog');

describe('ExternalLinkGuard', () => {
  it('本文の外部リンクの左クリックは止めて、確認のダイアログを出す', async () => {
    mountGuard();
    const a = linkIn('<div class="kfm-content"><a href="https://evil.example/x">x</a></div>');
    expect(click(a).defaultPrevented).toBe(true);
    await flushPromises();
    expect(open).not.toHaveBeenCalled();
    expect(dialog()?.textContent).toContain('外部のサイトを開きますか？');
    expect(dialog()?.textContent).toContain('このサイトの外（evil.example）へ移動します。');
    expect(dialog()?.querySelector('[data-external-link-url]')?.textContent).toBe(
      'https://evil.example/x',
    );
  });

  it('Ctrl+クリックと中クリックも確認する', async () => {
    mountGuard();
    const a = linkIn('<div class="kfm-content"><a href="https://evil.example/x">x</a></div>');
    expect(click(a, { ctrlKey: true }).defaultPrevented).toBe(true);
    pendingExternal.value = null;
    expect(click(a, { button: 1 }, 'auxclick').defaultPrevented).toBe(true);
    expect(pendingExternal.value).toEqual({ url: 'https://evil.example/x', host: 'evil.example' });
    // 右クリック（auxclick の button 2）は扱わない
    pendingExternal.value = null;
    expect(click(a, { button: 2 }, 'auxclick').defaultPrevented).toBe(false);
  });

  it('このサイトの中のリンク・mailto・本文の外・編集中の本文は素通りする', () => {
    mountGuard();
    for (const html of [
      '<div class="kfm-content"><a href="/acme/projects">x</a></div>',
      '<div class="kfm-content"><a href="mailto:a@example.com">x</a></div>',
      '<nav><a href="https://evil.example/x">x</a></nav>',
      '<div class="kfm-content" contenteditable="true"><a href="https://evil.example/x">x</a></div>',
    ]) {
      expect(click(linkIn(html)).defaultPrevented).toBe(false);
    }
    expect(pendingExternal.value).toBeNull();
  });

  it('shadow DOM の中の図のリンク（xlink:href）も拾う', () => {
    mountGuard();
    const shadowHost = linkIn('<div class="kfm-content"><div></div></div>', 'div > div');
    const root = shadowHost.attachShadow({ mode: 'open' });
    root.innerHTML =
      '<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink"><a xlink:href="https://evil.example/svg"><text>x</text></a></svg>';
    expect(click(root.querySelector('text')!).defaultPrevented).toBe(true);
    expect(pendingExternal.value?.host).toBe('evil.example');
  });

  it('「今後確認しない」を選んで開くと覚え、次は確認せずに開く', async () => {
    const wrapper = mountGuard();
    const a = linkIn('<div class="kfm-content"><a href="https://evil.example/x">x</a></div>');
    click(a);
    await flushPromises();
    const checkbox = wrapper.get<HTMLInputElement>('input[type="checkbox"]');
    expect(checkbox.element.checked).toBe(false);
    await checkbox.setValue(true);
    await wrapper
      .get('dialog')
      .findAll('button')
      .find((b) => b.text() === '開く')!
      .trigger('click');
    expect(open).toHaveBeenCalledWith('https://evil.example/x', '_blank', 'noopener,noreferrer');
    expect(localStorage.getItem('external-link-trusted-hosts')).toBe('["evil.example"]');
    await flushPromises();
    expect(dialog()?.open ?? false).toBe(false);

    click(a);
    expect(open).toHaveBeenCalledTimes(2);
    expect(pendingExternal.value).toBeNull();
  });

  it('閉じる（Esc）では開かず、覚えない', async () => {
    const wrapper = mountGuard();
    click(linkIn('<div class="kfm-content"><a href="https://evil.example/x">x</a></div>'));
    await flushPromises();
    await wrapper.get('dialog').trigger('cancel');
    await flushPromises();
    expect(dialog()?.open ?? false).toBe(false);
    expect(open).not.toHaveBeenCalled();
    expect(localStorage.getItem('external-link-trusted-hosts')).toBeNull();
  });
});
