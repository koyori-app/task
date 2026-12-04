/**
 * element.ts — `<kfm-embed>` custom element（client 専用・軽量シェル）。
 *
 * SSR HTML は `<kfm-embed><a href="URL">URL</a></kfm-embed>`（remark-kfm-embed）。
 * 中のリンクの href を parseEmbed で読み、iframe を前に足す。リンクは下に残す（元の URL を開ける）。
 * 埋め込めない URL ならリンクのまま。iframe は sandbox で、referrer は origin だけを渡す。
 * X は中から高さを postMessage で知らせてくるので、その iframe からの通知だけで高さを合わせる。
 *
 * 完了シグナル: 組めたら `data-kfm-embed="rendered"`、組めなければ `"unavailable"`。
 * constructor は factory で遅延（_client-registry 契約）。静的 import は _tag と _parse だけ。
 */
import { parseEmbed } from './_parse';

const X_ORIGIN = 'https://platform.twitter.com';
/** 中から届く高さの上限。壊れた通知でページを伸ばさない */
const MAX_HEIGHT = 2000;

/** X の埋め込みが送る `{"twttr.embed":{"method":"twttr.private.resize","params":[{"height":n}]}}` */
export function tweetHeight(data: unknown): number | null {
  let value = data;
  if (typeof value === 'string') {
    try {
      value = JSON.parse(value);
    } catch {
      return null;
    }
  }
  const embed = (value as { 'twttr.embed'?: { method?: unknown; params?: unknown } } | null)?.[
    'twttr.embed'
  ];
  if (embed?.method !== 'twttr.private.resize' || !Array.isArray(embed.params)) return null;
  const height = (embed.params[0] as { height?: unknown } | undefined)?.height;
  return typeof height === 'number' && height > 0 ? Math.min(Math.ceil(height), MAX_HEIGHT) : null;
}

export function createKfmEmbedElement(): CustomElementConstructor {
  return class KfmEmbedElement extends HTMLElement {
    #frame: HTMLIFrameElement | null = null;
    #onMessage = (event: MessageEvent) => {
      const frame = this.#frame;
      if (!frame || event.origin !== X_ORIGIN || event.source !== frame.contentWindow) return;
      const height = tweetHeight(event.data);
      if (height !== null) frame.style.height = `${height}px`;
    };

    connectedCallback(): void {
      // 移動・再接続でも呼ばれる。組むのは初回だけ
      if (!this.dataset.kfmEmbed) this.#render();
      if (this.#frame && parseEmbed(this.#href())?.resizable) {
        window.addEventListener('message', this.#onMessage);
      }
    }

    disconnectedCallback(): void {
      window.removeEventListener('message', this.#onMessage);
    }

    #href(): string {
      return this.querySelector('a[href]')?.getAttribute('href') ?? '';
    }

    #render(): void {
      const embed = parseEmbed(this.#href());
      if (!embed) {
        this.dataset.kfmEmbed = 'unavailable';
        return;
      }
      const frame = document.createElement('iframe');
      frame.className = 'kfm-embed__frame';
      frame.src = embed.src;
      frame.title = `${embed.label} の埋め込み`;
      frame.loading = 'lazy';
      frame.referrerPolicy = 'strict-origin-when-cross-origin';
      frame.allow = 'encrypted-media; picture-in-picture; fullscreen; clipboard-write';
      frame.allowFullscreen = true;
      frame.setAttribute(
        'sandbox',
        'allow-scripts allow-same-origin allow-popups allow-popups-to-escape-sandbox allow-presentation allow-forms',
      );
      if (embed.aspectRatio) frame.style.aspectRatio = String(embed.aspectRatio);
      else frame.style.height = `${embed.height ?? 400}px`;
      this.dataset.provider = embed.provider;
      this.#frame = frame;
      this.prepend(frame);
      this.dataset.kfmEmbed = 'rendered';
    }
  };
}
