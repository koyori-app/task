// YouTube・X などの URL だけの段落を埋め込みにする（URL の解釈、remark 層の emit、custom element）
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { renderDescription } from '../markup-renderer';
import { KFM_EMBED_TAG, parseEmbed } from '../remark-kfm-embed';
import { createKfmEmbedElement, tweetHeight } from '../remark-kfm-embed/element';

describe('parseEmbed', () => {
  it.each([
    [
      'https://www.youtube.com/watch?v=dQw4w9WgXcQ',
      'https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ',
    ],
    [
      'https://youtu.be/dQw4w9WgXcQ?t=1m30s',
      'https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ?start=90',
    ],
    [
      'https://m.youtube.com/shorts/dQw4w9WgXcQ',
      'https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ',
    ],
    ['https://vimeo.com/76979871', 'https://player.vimeo.com/video/76979871'],
    ['https://vimeo.com/76979871/abc123', 'https://player.vimeo.com/video/76979871?h=abc123'],
    [
      'https://x.com/jack/status/20',
      'https://platform.twitter.com/embed/Tweet.html?id=20&dnt=true',
    ],
    [
      'https://twitter.com/jack/status/20?s=20',
      'https://platform.twitter.com/embed/Tweet.html?id=20&dnt=true',
    ],
    [
      'https://www.figma.com/design/AbC123/Name?node-id=1-2',
      'https://www.figma.com/embed?embed_host=koyori&url=https%3A%2F%2Fwww.figma.com%2Fdesign%2FAbC123%2FName%3Fnode-id%3D1-2',
    ],
    [
      'https://www.google.com/maps/place/Tokyo+Tower/@35.6585805,139.7454329,17z',
      'https://maps.google.com/maps?q=Tokyo%20Tower&z=17&output=embed',
    ],
    [
      'https://www.google.co.jp/maps/@35.6585805,139.7454329,15z',
      'https://maps.google.com/maps?q=35.6585805%2C139.7454329&z=15&output=embed',
    ],
    [
      'https://open.spotify.com/intl-ja/track/4uLU6hMCjMI75M1A2tKUQC',
      'https://open.spotify.com/embed/track/4uLU6hMCjMI75M1A2tKUQC',
    ],
    [
      'https://codepen.io/team/pen/abcXYZ',
      'https://codepen.io/team/embed/abcXYZ?default-tab=result',
    ],
  ])('%s を埋め込む', (href, src) => {
    expect(parseEmbed(href)?.src).toBe(src);
  });

  it.each([
    'https://www.youtube.com/watch?v=short',
    'https://www.youtube.com/channel/UC123',
    'https://evil.example/watch?v=dQw4w9WgXcQ',
    'https://youtube.com.evil.example/watch?v=dQw4w9WgXcQ',
    'https://x.com/jack',
    'https://x.com/jack/status/abc',
    'https://vimeo.com/channels/staff',
    'https://www.google.com/search?q=maps',
    'https://open.spotify.com/track/short',
    'javascript:alert(1)',
    'https://user:pass@youtube.com/watch?v=dQw4w9WgXcQ',
    'not a url',
  ])('%s は埋め込まない', (href) => {
    expect(parseEmbed(href)).toBeNull();
  });
});

describe('remarkKfmEmbed', () => {
  const html = (markdown: string) => renderDescription(markdown);
  const URL = 'https://youtu.be/dQw4w9WgXcQ';

  it.each([URL, `<${URL}>`])(
    'URL だけの段落（%s）を kfm-embed で包み、リンクは残す',
    async (md) => {
      expect(await html(md)).toContain(`<${KFM_EMBED_TAG}><a href="${URL}"`);
    },
  );

  it.each([
    ['[URL](URL) の形', `[${URL}](${URL})`],
    ['文字つきのリンク', `[動画](${URL})`],
    ['文中の URL', `見て ${URL}`],
    ['リストの項目の先頭', `- ${URL}`],
    ['埋め込めない URL', 'https://example.com/'],
  ])('%s は包まない', async (_name, md) => {
    expect(await html(md)).not.toContain(KFM_EMBED_TAG);
  });

  it('iframe は sanitize を通らない（サーバの HTML に出さない）', async () => {
    expect(await html(`${URL}\n\n<iframe src="https://evil.example"></iframe>`)).not.toContain(
      '<iframe',
    );
  });
});

describe('kfm-embed element', () => {
  beforeAll(() => {
    if (!customElements.get(KFM_EMBED_TAG)) {
      customElements.define(KFM_EMBED_TAG, createKfmEmbedElement());
    }
  });
  afterEach(() => {
    document.body.innerHTML = '';
  });

  const mount = (href: string) => {
    const element = document.createElement(KFM_EMBED_TAG);
    const link = document.createElement('a');
    link.href = href;
    link.textContent = href;
    element.append(link);
    document.body.append(element);
    return element;
  };

  it('iframe を sandbox つきで前に足し、リンクは下に残す', () => {
    const element = mount('https://www.youtube.com/watch?v=dQw4w9WgXcQ');
    const frame = element.querySelector('iframe')!;
    expect(element.dataset.kfmEmbed).toBe('rendered');
    expect(frame.getAttribute('src')).toBe('https://www.youtube-nocookie.com/embed/dQw4w9WgXcQ');
    expect(frame.getAttribute('sandbox')).toContain('allow-scripts');
    expect(frame.title).toBe('YouTube の埋め込み');
    expect(element.lastElementChild?.tagName).toBe('A');
    // 再接続で二重に組まない
    document.body.append(element);
    expect(element.querySelectorAll('iframe')).toHaveLength(1);
  });

  it('埋め込めない URL はリンクのまま', () => {
    const element = mount('https://example.com/');
    expect(element.dataset.kfmEmbed).toBe('unavailable');
    expect(element.querySelector('iframe')).toBeNull();
  });

  it('X の高さは、その iframe からの通知だけで合わせる', () => {
    const element = mount('https://x.com/jack/status/20');
    const frame = element.querySelector('iframe')!;
    const message = (origin: string, source: MessageEventSource | null, height: number) =>
      window.dispatchEvent(
        new MessageEvent('message', {
          origin,
          source,
          data: JSON.stringify({
            'twttr.embed': { method: 'twttr.private.resize', params: [{ height }] },
          }),
        }),
      );
    message('https://evil.example', frame.contentWindow, 900);
    expect(frame.style.height).toBe('400px');
    message('https://platform.twitter.com', frame.contentWindow, 612.4);
    expect(frame.style.height).toBe('613px');
  });

  it('tweetHeight は壊れた通知を捨て、上限で抑える', () => {
    expect(tweetHeight('not json')).toBeNull();
    expect(
      tweetHeight({ 'twttr.embed': { method: 'other', params: [{ height: 10 }] } }),
    ).toBeNull();
    expect(
      tweetHeight({ 'twttr.embed': { method: 'twttr.private.resize', params: [{ height: 1e9 }] } }),
    ).toBe(2000);
  });
});
