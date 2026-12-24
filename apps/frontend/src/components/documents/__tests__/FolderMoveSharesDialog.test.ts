import { mount } from '@vue/test-utils';
import { afterEach, describe, expect, it } from 'vitest';
import FolderMoveSharesDialog from '../FolderMoveSharesDialog.vue';

const shares = {
  user_count: 2,
  public_link_count: 1,
  folders: [
    { id: 'a', name: 'alpha', user_count: 1, public_link_count: 1 },
    { id: 'b', name: 'beta', user_count: 1, public_link_count: 0 },
  ],
};

let wrapper: ReturnType<typeof mount> | undefined;
afterEach(() => {
  wrapper?.unmount();
  wrapper = undefined;
});

function open(props: typeof shares) {
  wrapper = mount(FolderMoveSharesDialog, { props: { shares: props }, attachTo: document.body });
  return document.body;
}

function button(label: string): HTMLButtonElement {
  const found = [...document.body.querySelectorAll('button')].find((b) =>
    b.textContent?.includes(label),
  );
  if (!found) throw new Error(`button not found: ${label}`);
  return found;
}

describe('FolderMoveSharesDialog', () => {
  it('消える共有の数と種類と置き場を出す', () => {
    const body = open(shares);
    const summary = body.querySelector('[data-testid="folder-move-shares-summary"]');
    expect(summary?.textContent).toContain('利用者を指定した共有 2 件');
    expect(summary?.textContent).toContain('公開リンク 1 件');
    const folders = body.querySelector('[data-testid="folder-move-shares-folders"]');
    expect(folders?.textContent).toContain('alpha');
    expect(folders?.textContent).toContain('beta');
    expect(body.textContent).toContain('URL を知っている人も開けなくなります');
  });

  it('公開リンクが無ければ、公開リンクの注意は出さない', () => {
    const body = open({
      user_count: 1,
      public_link_count: 0,
      folders: [{ id: 'b', name: 'beta', user_count: 1, public_link_count: 0 }],
    });
    expect(body.textContent).not.toContain('URL を知っている人も開けなくなります');
  });

  it('同意で confirm、取り消しで cancel を出す', async () => {
    open(shares);
    button('共有を取り消して移す').click();
    button('キャンセル').click();
    expect(wrapper?.emitted('confirm')).toHaveLength(1);
    expect(wrapper?.emitted('cancel')).toHaveLength(1);
  });
});
