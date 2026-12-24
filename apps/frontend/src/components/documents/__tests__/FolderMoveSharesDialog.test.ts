import { mount } from '@vue/test-utils';
import { afterEach, describe, expect, it } from 'vitest';
import FolderMoveSharesDialog from '../FolderMoveSharesDialog.vue';
import type { FolderMoveConsent } from '@/lib/drive-folder-move';

const sourceShares = {
  user_count: 2,
  public_link_count: 1,
  folders: [
    { id: 'a', name: 'alpha', user_count: 1, public_link_count: 1 },
    { id: 'b', name: 'beta', user_count: 1, public_link_count: 0 },
  ],
};
const destinationShares = {
  user_count: 1,
  public_link_count: 1,
  folders: [{ id: 'g', name: 'gamma', user_count: 1, public_link_count: 1 }],
};

let wrapper: ReturnType<typeof mount> | undefined;
afterEach(() => {
  wrapper?.unmount();
  wrapper = undefined;
});

function open(consent: FolderMoveConsent) {
  wrapper = mount(FolderMoveSharesDialog, { props: { consent }, attachTo: document.body });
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
  it('動かす側の共有だけなら、取り消される数と置き場を出す', () => {
    const body = open({ sourceShares });
    const section = body.querySelector('[data-testid="folder-move-source-shares"]');
    expect(section?.textContent).toContain('利用者を指定した共有 2 件');
    expect(section?.textContent).toContain('公開リンク 1 件');
    expect(section?.textContent).toContain('alpha');
    expect(section?.textContent).toContain('URL を知っている人も開けなくなります');
    expect(body.querySelector('[data-testid="folder-move-destination-shares"]')).toBeNull();
    expect(body.textContent).toContain('共有を取り消して移しますか？');
  });

  it('移し先の共有だけなら、取り消されず見えるようになることを出す', () => {
    const body = open({ destinationShares });
    const section = body.querySelector('[data-testid="folder-move-destination-shares"]');
    expect(section?.textContent).toContain('共有は取り消されず');
    expect(section?.textContent).toContain('その共有から見えるようになります');
    expect(section?.textContent).toContain('gamma');
    expect(section?.textContent).toContain('URL を知っている人にも、移した中身が見えます');
    expect(body.querySelector('[data-testid="folder-move-source-shares"]')).toBeNull();
    expect(body.textContent).toContain('共有されたフォルダの下へ移しますか？');
    expect(button('共有されたフォルダへ移す')).toBeTruthy();
  });

  it('公開リンクが無ければ、公開リンクの注意は出さない', () => {
    const body = open({
      sourceShares: { user_count: 1, public_link_count: 0, folders: sourceShares.folders },
      destinationShares: { user_count: 1, public_link_count: 0, folders: [] },
    });
    expect(body.textContent).not.toContain('URL を知っている人');
  });

  it('両方なら両方の節を出し、同意で confirm、取り消しで cancel を出す', () => {
    const body = open({ sourceShares, destinationShares });
    expect(body.querySelector('[data-testid="folder-move-source-shares"]')).not.toBeNull();
    expect(body.querySelector('[data-testid="folder-move-destination-shares"]')).not.toBeNull();
    button('共有を取り消して移す').click();
    button('キャンセル').click();
    expect(wrapper?.emitted('confirm')).toHaveLength(1);
    expect(wrapper?.emitted('cancel')).toHaveLength(1);
  });
});
